use crate::error::BridgeError;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub const ENV_CONNECTION_FILE: &str = "ZGIS_MCP_CONNECTION_FILE";
const EXPECTED_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionInfo {
    pub version: u32,
    pub pid: u32,
    pub instance_id: String,
    pub endpoint: String,
    pub port: u16,
    pub generation: u64,
    pub protocol_version: String,
}

impl ConnectionInfo {
    /// Load and strictly validate the connection registration file.
    pub fn load(path: &Path) -> Result<Self, BridgeError> {
        let content = fs::read_to_string(path).map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                BridgeError::RegistrationMissing {
                    path: path.to_path_buf(),
                }
            } else {
                BridgeError::RegistrationInvalid {
                    path: path.to_path_buf(),
                    detail: format!("无法读取连接文件：{err}"),
                }
            }
        })?;

        Self::parse_and_validate(&content, path)
    }

    pub fn parse_and_validate(content: &str, path: &Path) -> Result<Self, BridgeError> {
        let info: Self = serde_json::from_str(content).map_err(|err| {
            BridgeError::RegistrationInvalid {
                path: path.to_path_buf(),
                detail: format!("JSON 解析失败：{err}"),
            }
        })?;
        info.validate(path)?;
        Ok(info)
    }

    pub fn validate(&self, path: &Path) -> Result<(), BridgeError> {
        if self.version != EXPECTED_VERSION {
            return Err(BridgeError::RegistrationInvalid {
                path: path.to_path_buf(),
                detail: format!("不支持的连接文件版本：{}（期望 {}）", self.version, EXPECTED_VERSION),
            });
        }
        if self.port == 0 {
            return Err(BridgeError::RegistrationInvalid {
                path: path.to_path_buf(),
                detail: "端口无效（不能为 0）".into(),
            });
        }
        if self.instance_id.trim().is_empty() {
            return Err(BridgeError::RegistrationInvalid {
                path: path.to_path_buf(),
                detail: "instanceId 不能为空".into(),
            });
        }
        if self.protocol_version.trim().is_empty() {
            return Err(BridgeError::RegistrationInvalid {
                path: path.to_path_buf(),
                detail: "protocolVersion 不能为空".into(),
            });
        }
        let expected_endpoint = format!("http://127.0.0.1:{}/mcp", self.port);
        if self.endpoint != expected_endpoint {
            return Err(BridgeError::RegistrationInvalid {
                path: path.to_path_buf(),
                detail: format!(
                    "endpoint 仅允许回环地址 {}，实际为 {}",
                    expected_endpoint, self.endpoint
                ),
            });
        }
        Ok(())
    }
}

/// Resolve the connection file path using priority:
/// 1. CLI `--connection-file`
/// 2. `ZGIS_MCP_CONNECTION_FILE` env var
/// 3. `~/.zgis-mcp/connection.json`
pub fn resolve_connection_path(cli_override: Option<&Path>) -> Result<PathBuf, BridgeError> {
    if let Some(path) = cli_override {
        return Ok(path.to_path_buf());
    }
    if let Ok(env_path) = std::env::var(ENV_CONNECTION_FILE) {
        let trimmed = env_path.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    default_connection_path()
}

pub fn default_connection_path() -> Result<PathBuf, BridgeError> {
    let home = home_dir().ok_or_else(|| BridgeError::RegistrationInvalid {
        path: PathBuf::from("~/.zgis-mcp/connection.json"),
        detail: "无法确定当前用户主目录".into(),
    })?;
    Ok(home.join(".zgis-mcp").join("connection.json"))
}

fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(profile));
        }
        if let (Some(drive), Some(path)) = (
            std::env::var_os("HOMEDRIVE").filter(|v| !v.is_empty()),
            std::env::var_os("HOMEPATH").filter(|v| !v.is_empty()),
        ) {
            let mut combined = drive;
            combined.push(path);
            return Some(PathBuf::from(combined));
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }
}
