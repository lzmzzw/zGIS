use serde_json::{json, Value};
use std::fmt;
use std::path::PathBuf;

/// Canonical diagnostic error codes for the bridge.
pub const ERR_REGISTRATION_MISSING: &str = "registration_missing";
pub const ERR_REGISTRATION_INVALID: &str = "registration_invalid";
pub const ERR_REGISTERED_BRIDGE_UNREACHABLE: &str = "registered_bridge_unreachable";
pub const ERR_AUTH_FAILED: &str = "auth_failed";
pub const ERR_PROTOCOL: &str = "protocol_error";

#[derive(Debug, Clone)]
pub enum BridgeError {
    RegistrationMissing {
        path: PathBuf,
    },
    RegistrationInvalid {
        path: PathBuf,
        detail: String,
    },
    RegisteredBridgeUnreachable {
        path: PathBuf,
        pid: Option<u32>,
        port: Option<u16>,
        detail: String,
        non_idempotent_blocked: bool,
    },
    AuthFailed {
        detail: String,
    },
    ProtocolError {
        status: Option<u16>,
        detail: String,
    },
}

impl BridgeError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::RegistrationMissing { .. } => ERR_REGISTRATION_MISSING,
            Self::RegistrationInvalid { .. } => ERR_REGISTRATION_INVALID,
            Self::RegisteredBridgeUnreachable { .. } => ERR_REGISTERED_BRIDGE_UNREACHABLE,
            Self::AuthFailed { .. } => ERR_AUTH_FAILED,
            Self::ProtocolError { .. } => ERR_PROTOCOL,
        }
    }

    pub fn jsonrpc_code(&self) -> i64 {
        match self {
            Self::RegistrationMissing { .. } => -32001,
            Self::RegistrationInvalid { .. } => -32002,
            Self::RegisteredBridgeUnreachable { .. } => -32003,
            Self::AuthFailed { .. } => -32004,
            Self::ProtocolError { .. } => -32005,
        }
    }

    pub fn pid(&self) -> Option<u32> {
        match self {
            Self::RegisteredBridgeUnreachable { pid, .. } => *pid,
            _ => None,
        }
    }

    pub fn port(&self) -> Option<u16> {
        match self {
            Self::RegisteredBridgeUnreachable { port, .. } => *port,
            _ => None,
        }
    }

    pub fn to_jsonrpc_response(&self, id: Value) -> Value {
        let mut data = serde_json::Map::new();
        data.insert("reason".into(), json!(self.code()));
        match self {
            Self::RegistrationMissing { path } | Self::RegistrationInvalid { path, .. } => {
                data.insert(
                    "connectionFile".into(),
                    json!(path.to_string_lossy().as_ref()),
                );
            }
            Self::RegisteredBridgeUnreachable {
                path,
                pid,
                port,
                non_idempotent_blocked,
                ..
            } => {
                data.insert(
                    "connectionFile".into(),
                    json!(path.to_string_lossy().as_ref()),
                );
                if let Some(pid) = pid {
                    data.insert("pid".into(), json!(pid));
                }
                if let Some(port) = port {
                    data.insert("port".into(), json!(port));
                }
                data.insert("nonIdempotentBlocked".into(), json!(non_idempotent_blocked));
            }
            Self::AuthFailed { .. } => {}
            Self::ProtocolError { status, .. } => {
                if let Some(status) = status {
                    data.insert("httpStatus".into(), json!(status));
                }
            }
        }
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": self.jsonrpc_code(),
                "message": self.to_string(),
                "data": Value::Object(data),
            }
        })
    }
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RegistrationMissing { path } => write!(
                f,
                "zGIS MCP 连接注册文件不存在（{}）；请先启动 zGIS 桌面端并启用 MCP 服务",
                path.display()
            ),
            Self::RegistrationInvalid { path, detail } => write!(
                f,
                "zGIS MCP 连接注册文件无效（{}）：{}",
                path.display(),
                detail
            ),
            Self::RegisteredBridgeUnreachable {
                pid,
                port,
                detail,
                non_idempotent_blocked,
                ..
            } => {
                let target = match (pid, port) {
                    (Some(pid), Some(port)) => format!("pid={pid}, port={port}"),
                    (None, Some(port)) => format!("port={port}"),
                    (Some(pid), None) => format!("pid={pid}"),
                    (None, None) => "unknown target".to_string(),
                };
                if *non_idempotent_blocked {
                    write!(
                        f,
                        "无法连接已注册的 zGIS MCP 实例（{target}），且未携带 idempotencyKey 的写操作禁止自动重放：{detail}"
                    )
                } else {
                    write!(
                        f,
                        "无法连接已注册的 zGIS MCP 实例（{target}），zGIS 可能已退出或正在重启：{detail}"
                    )
                }
            }
            Self::AuthFailed { detail } => write!(f, "zGIS MCP 鉴权失败：{detail}"),
            Self::ProtocolError { status, detail } => match status {
                Some(code) => write!(f, "zGIS MCP HTTP 协议错误（HTTP {code}）：{detail}"),
                None => write!(f, "zGIS MCP 协议错误：{detail}"),
            },
        }
    }
}

impl std::error::Error for BridgeError {}
