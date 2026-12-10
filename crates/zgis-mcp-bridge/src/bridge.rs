//! Core stdio JSON-RPC 2.0 bridge loop, reconnect engine, and `--self-test`.

use crate::connection::{resolve_connection_path, ConnectionInfo};
use crate::credentials::load_token;
use crate::error::BridgeError;
use crate::http::{post_loopback_mcp, HttpTimeouts, HttpTransportError};
use crate::retry::{
    is_retry_safe, reconnect_timeout_from_env, DEFAULT_INITIAL_BACKOFF, DEFAULT_MAX_BACKOFF,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

pub const ENV_SESSION_ID: &str = "ZGIS_MCP_SESSION_ID";
pub const ENV_MODE: &str = "ZGIS_MCP_MODE";
const MAX_CONCURRENT_REQUESTS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BridgeMode {
    Adaptive,
    Full,
}

impl BridgeMode {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "adaptive" => Ok(Self::Adaptive),
            "full" => Ok(Self::Full),
            other => Err(format!(
                "无效的 --mode 参数值 \"{other}\"，仅支持 adaptive 或 full"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Adaptive => "adaptive",
            Self::Full => "full",
        }
    }
}

#[derive(Clone, Debug)]
pub struct CliOptions {
    pub mode: Option<BridgeMode>,
    pub connection_file: Option<PathBuf>,
    pub self_test: bool,
    pub show_help: bool,
    pub show_version: bool,
}

impl CliOptions {
    pub fn parse_from<I, S>(args: I) -> Result<Self, String>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut iter = args.into_iter().map(Into::into);
        let _bin = iter.next();

        let mut mode: Option<BridgeMode> = None;
        let mut connection_file: Option<PathBuf> = None;
        let mut self_test = false;
        let mut show_help = false;
        let mut show_version = false;

        while let Some(arg) = iter.next() {
            if arg == "--self-test" {
                self_test = true;
            } else if arg == "--help" || arg == "-h" {
                show_help = true;
            } else if arg == "--version" || arg == "-V" {
                show_version = true;
            } else if arg == "--mode" {
                let value = iter
                    .next()
                    .ok_or_else(|| "--mode 缺少参数值（需要 adaptive 或 full）".to_string())?;
                mode = Some(BridgeMode::parse(&value)?);
            } else if let Some(value) = arg.strip_prefix("--mode=") {
                mode = Some(BridgeMode::parse(value)?);
            } else if arg == "--connection-file" {
                let value = iter
                    .next()
                    .ok_or_else(|| "--connection-file 缺少路径参数".to_string())?;
                if value.trim().is_empty() {
                    return Err("--connection-file 路径不能为空".to_string());
                }
                connection_file = Some(PathBuf::from(value));
            } else if let Some(value) = arg.strip_prefix("--connection-file=") {
                if value.trim().is_empty() {
                    return Err("--connection-file 路径不能为空".to_string());
                }
                connection_file = Some(PathBuf::from(value));
            } else {
                return Err(format!("未知参数：{arg}（使用 --help 查看帮助）"));
            }
        }

        if mode.is_none() {
            if let Ok(env_mode) = std::env::var(ENV_MODE) {
                if !env_mode.trim().is_empty() {
                    mode = Some(BridgeMode::parse(&env_mode)?);
                }
            }
        }

        Ok(Self {
            mode,
            connection_file,
            self_test,
            show_help,
            show_version,
        })
    }
}

#[derive(Clone, Debug)]
pub struct BridgeConfig {
    pub connection_file: PathBuf,
    pub mode: Option<BridgeMode>,
    pub session_id: String,
    pub reconnect_timeout: Duration,
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
    pub http_timeouts: HttpTimeouts,
    pub token_override: Option<String>,
}

impl BridgeConfig {
    pub fn from_cli(opts: &CliOptions) -> Result<Self, BridgeError> {
        let connection_file = resolve_connection_path(opts.connection_file.as_deref())?;
        let session_id = resolve_session_id();
        Ok(Self {
            connection_file,
            mode: opts.mode,
            session_id,
            reconnect_timeout: reconnect_timeout_from_env(),
            initial_backoff: DEFAULT_INITIAL_BACKOFF,
            max_backoff: DEFAULT_MAX_BACKOFF,
            http_timeouts: HttpTimeouts::default(),
            token_override: None,
        })
    }
}

pub fn resolve_session_id() -> String {
    if let Ok(custom) = std::env::var(ENV_SESSION_ID) {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    format!("bridge-{}", uuid::Uuid::new_v4())
}

pub struct BridgeClient {
    config: BridgeConfig,
}

enum AttemptOutcome {
    Success(ConnectionInfo, Value),
    Retryable {
        pid: Option<u32>,
        port: Option<u16>,
        detail: String,
    },
    Fatal(BridgeError),
}

impl BridgeClient {
    pub fn new(config: BridgeConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &BridgeConfig {
        &self.config
    }

    /// Forward a JSON-RPC request to the registered zGIS loopback server.
    /// Reconnects with exponential backoff ONLY when `is_retry_safe(req)` is true.
    pub fn send_request(&self, req: &Value) -> Result<(ConnectionInfo, Value), BridgeError> {
        let retry_safe = is_retry_safe(req);
        let body = serde_json::to_vec(req).map_err(|err| BridgeError::ProtocolError {
            status: None,
            detail: format!("序列化 JSON-RPC 请求失败：{err}"),
        })?;

        let (mut last_pid, mut last_port, mut last_detail) = match self.single_attempt(&body, true) {
            AttemptOutcome::Success(conn, val) => return Ok((conn, val)),
            AttemptOutcome::Fatal(err) => return Err(err),
            AttemptOutcome::Retryable { pid, port, detail } => {
                if !retry_safe {
                    return Err(BridgeError::RegisteredBridgeUnreachable {
                        path: self.config.connection_file.clone(),
                        pid,
                        port,
                        detail,
                        non_idempotent_blocked: true,
                    });
                }
                (pid, port, detail)
            }
        };

        if self.config.reconnect_timeout.is_zero() {
            return Err(BridgeError::RegisteredBridgeUnreachable {
                path: self.config.connection_file.clone(),
                pid: last_pid,
                port: last_port,
                detail: last_detail,
                non_idempotent_blocked: false,
            });
        }

        let deadline = Instant::now() + self.config.reconnect_timeout;
        let mut backoff = self.config.initial_backoff;

        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(BridgeError::RegisteredBridgeUnreachable {
                    path: self.config.connection_file.clone(),
                    pid: last_pid,
                    port: last_port,
                    detail: last_detail,
                    non_idempotent_blocked: false,
                });
            }

            let remaining = deadline.saturating_duration_since(now);
            std::thread::sleep(backoff.min(remaining));
            backoff = backoff
                .checked_mul(2)
                .unwrap_or(self.config.max_backoff)
                .min(self.config.max_backoff);

            match self.single_attempt(&body, false) {
                AttemptOutcome::Success(conn, val) => return Ok((conn, val)),
                AttemptOutcome::Fatal(err) => return Err(err),
                AttemptOutcome::Retryable { pid, port, detail } => {
                    if pid.is_some() {
                        last_pid = pid;
                    }
                    if port.is_some() {
                        last_port = port;
                    }
                    last_detail = detail;
                }
            }
        }
    }

    /// Forward a JSON-RPC notification (such as `notifications/cancelled` or
    /// `notifications/initialized`). Returns Ok on HTTP 2xx (including 202 Accepted).
    pub fn send_notification(&self, req: &Value) -> Result<(), BridgeError> {
        let conn = ConnectionInfo::load(&self.config.connection_file)?;
        let token = load_token(self.config.token_override.as_deref())?;
        let body = serde_json::to_vec(req).map_err(|err| BridgeError::ProtocolError {
            status: None,
            detail: format!("序列化通知失败：{err}"),
        })?;

        let mut timeouts = self.config.http_timeouts;
        timeouts.read = timeouts.read.min(Duration::from_secs(5));

        let resp = post_loopback_mcp(
            conn.port,
            &body,
            &token,
            &self.config.session_id,
            self.config.mode.map(BridgeMode::as_str),
            timeouts,
        )
        .map_err(|err| match err {
            HttpTransportError::ConnectFailed(e) | HttpTransportError::IoAfterConnect(e) => {
                BridgeError::RegisteredBridgeUnreachable {
                    path: self.config.connection_file.clone(),
                    pid: Some(conn.pid),
                    port: Some(conn.port),
                    detail: e.to_string(),
                    non_idempotent_blocked: false,
                }
            }
            other => BridgeError::ProtocolError {
                status: None,
                detail: other.to_string(),
            },
        })?;

        match resp.status {
            200..=299 => Ok(()),
            401 | 403 => Err(BridgeError::AuthFailed {
                detail: format!("服务端拒绝通知请求（HTTP {}）", resp.status),
            }),
            503 => Err(BridgeError::RegisteredBridgeUnreachable {
                path: self.config.connection_file.clone(),
                pid: Some(conn.pid),
                port: Some(conn.port),
                detail: "服务端返回 HTTP 503（正在重启或代次已失效）".into(),
                non_idempotent_blocked: false,
            }),
            other => Err(BridgeError::ProtocolError {
                status: Some(other),
                detail: "通知转发失败".into(),
            }),
        }
    }

    fn single_attempt(&self, body: &[u8], initial: bool) -> AttemptOutcome {
        let conn = match ConnectionInfo::load(&self.config.connection_file) {
            Ok(info) => info,
            Err(err) => {
                if initial {
                    return AttemptOutcome::Fatal(err);
                }
                // During an active reconnect loop, tolerate transient missing/partial
                // connection.json while zGIS is restarting and replacing the file.
                return AttemptOutcome::Retryable {
                    pid: None,
                    port: None,
                    detail: err.to_string(),
                };
            }
        };

        let token = match load_token(self.config.token_override.as_deref()) {
            Ok(tok) => tok,
            Err(err) => return AttemptOutcome::Fatal(err),
        };

        let resp = match post_loopback_mcp(
            conn.port,
            body,
            &token,
            &self.config.session_id,
            self.config.mode.map(BridgeMode::as_str),
            self.config.http_timeouts,
        ) {
            Ok(resp) => resp,
            Err(HttpTransportError::ConnectFailed(err))
            | Err(HttpTransportError::IoAfterConnect(err)) => {
                return AttemptOutcome::Retryable {
                    pid: Some(conn.pid),
                    port: Some(conn.port),
                    detail: err.to_string(),
                };
            }
            Err(other) => {
                return AttemptOutcome::Fatal(BridgeError::ProtocolError {
                    status: None,
                    detail: other.to_string(),
                });
            }
        };

        match resp.status {
            200..=299 => {
                if resp.body.is_empty() {
                    return AttemptOutcome::Success(conn, Value::Null);
                }
                match serde_json::from_slice::<Value>(&resp.body) {
                    Ok(value) => AttemptOutcome::Success(conn, value),
                    Err(err) => AttemptOutcome::Fatal(BridgeError::ProtocolError {
                        status: Some(resp.status),
                        detail: format!("服务端返回非合法 JSON：{err}"),
                    }),
                }
            }
            401 | 403 => AttemptOutcome::Fatal(BridgeError::AuthFailed {
                detail: format!(
                    "服务端拒绝鉴权或 Host 校验（HTTP {}），请确认 zGIS MCP 令牌有效",
                    resp.status
                ),
            }),
            503 => AttemptOutcome::Retryable {
                pid: Some(conn.pid),
                port: Some(conn.port),
                detail: "服务端返回 HTTP 503（服务不可用或会话代次已切换）".into(),
            },
            other => AttemptOutcome::Fatal(BridgeError::ProtocolError {
                status: Some(other),
                detail: format!("服务端返回异常状态码 HTTP {other}"),
            }),
        }
    }

    /// Run the line-delimited stdio JSON-RPC 2.0 proxy loop until EOF on `reader`.
    /// Uses scoped worker threads so `notifications/cancelled` can be forwarded immediately
    /// while a long-running `tools/call` is still executing.
    pub fn run_stdio<R: BufRead, W: Write + Send>(&self, mut reader: R, writer: W) -> io::Result<()> {
        let writer_lock = Mutex::new(writer);
        let in_flight = (Mutex::new(0usize), Condvar::new());

        std::thread::scope(|scope| -> io::Result<()> {
            let mut line = String::new();
            loop {
                line.clear();
                let n = reader.read_line(&mut line)?;
                if n == 0 {
                    break;
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }

                let req: Value = match serde_json::from_str(trimmed) {
                    Ok(val) => val,
                    Err(err) => {
                        let resp = json!({
                            "jsonrpc": "2.0",
                            "id": Value::Null,
                            "error": {
                                "code": -32700,
                                "message": format!("JSON 解析失败：{err}")
                            }
                        });
                        write_json_line(&writer_lock, &resp)?;
                        continue;
                    }
                };

                let method = req
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();

                // JSON-RPC 2.0 notification: no `id` field -> forward without writing a response.
                if req.get("id").is_none() {
                    if method == "notifications/cancelled" {
                        let req_clone = req;
                        scope.spawn(move || {
                            if let Err(err) = self.send_notification(&req_clone) {
                                eprintln!("zgis-mcp: 转发取消通知失败（{}）：{err}", err.code());
                            }
                        });
                    } else if let Err(err) = self.send_notification(&req) {
                        eprintln!("zgis-mcp: 转发通知 {method} 失败（{}）：{err}", err.code());
                    }
                    continue;
                }

                // Keep `initialize` synchronous so an immediately following
                // `notifications/initialized` always preserves ordering.
                if method == "initialize" {
                    let id = req.get("id").cloned().unwrap_or(Value::Null);
                    let resp = match self.send_request(&req) {
                        Ok((_, val)) => val,
                        Err(err) => err.to_jsonrpc_response(id),
                    };
                    write_json_line(&writer_lock, &resp)?;
                    continue;
                }

                // Acquire a bounded concurrency slot and dispatch on a scoped worker thread.
                {
                    let (lock, cvar) = &in_flight;
                    let mut count = lock.lock().unwrap_or_else(|e| e.into_inner());
                    while *count >= MAX_CONCURRENT_REQUESTS {
                        count = cvar.wait(count).unwrap_or_else(|e| e.into_inner());
                    }
                    *count += 1;
                }

                let writer_ref = &writer_lock;
                let in_flight_ref = &in_flight;
                scope.spawn(move || {
                    let id = req.get("id").cloned().unwrap_or(Value::Null);
                    let resp = match self.send_request(&req) {
                        Ok((_, val)) => val,
                        Err(err) => err.to_jsonrpc_response(id),
                    };
                    if let Err(io_err) = write_json_line(writer_ref, &resp) {
                        eprintln!("zgis-mcp: 写入 stdout 响应失败：{io_err}");
                    }
                    let (lock, cvar) = in_flight_ref;
                    let mut count = lock.lock().unwrap_or_else(|e| e.into_inner());
                    *count = count.saturating_sub(1);
                    cvar.notify_one();
                });
            }
            Ok(())
        })
    }

    /// Execute `--self-test`:
    /// `initialize` -> `notifications/initialized` -> `tools/call(zgis_context)` (fallback `ping`).
    pub fn self_test(&self) -> SelfTestReport {
        let start = Instant::now();
        let conn_path = self.config.connection_file.to_string_lossy().to_string();

        let init_req = json!({
            "jsonrpc": "2.0",
            "id": "self-test-init",
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {
                    "name": "zgis-mcp-self-test",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        });

        let (conn, init_resp) = match self.send_request(&init_req) {
            Ok(res) => res,
            Err(err) => {
                return SelfTestReport::failure(
                    start.elapsed().as_millis() as u64,
                    conn_path,
                    self.config.mode.map(|m| m.as_str().to_string()),
                    self.config.session_id.clone(),
                    &err,
                );
            }
        };

        if let Some(rpc_err) = init_resp.get("error") {
            let err = BridgeError::ProtocolError {
                status: Some(200),
                detail: format!("initialize 返回 JSON-RPC 错误：{rpc_err}"),
            };
            return SelfTestReport::failure(
                start.elapsed().as_millis() as u64,
                conn_path,
                self.config.mode.map(|m| m.as_str().to_string()),
                self.config.session_id.clone(),
                &err,
            );
        }

        let protocol_version = init_resp
            .pointer("/result/protocolVersion")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .or_else(|| Some(conn.protocol_version.clone()));

        let initialized_note = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        });
        if let Err(err) = self.send_notification(&initialized_note) {
            return SelfTestReport::failure(
                start.elapsed().as_millis() as u64,
                conn_path,
                self.config.mode.map(|m| m.as_str().to_string()),
                self.config.session_id.clone(),
                &err,
            );
        }

        let context_req = json!({
            "jsonrpc": "2.0",
            "id": "self-test-context",
            "method": "tools/call",
            "params": {
                "name": "zgis_context",
                "arguments": {}
            }
        });

        let mut probe_used = "zgis_context".to_string();
        let (mut final_conn, context_ok) = match self.send_request(&context_req) {
            Ok((c, resp)) => {
                let has_rpc_err = resp.get("error").is_some();
                let is_tool_err = resp
                    .pointer("/result/isError")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                (c, !has_rpc_err && !is_tool_err)
            }
            Err(err) => {
                return SelfTestReport::failure(
                    start.elapsed().as_millis() as u64,
                    conn_path,
                    self.config.mode.map(|m| m.as_str().to_string()),
                    self.config.session_id.clone(),
                    &err,
                );
            }
        };

        if !context_ok {
            let ping_req = json!({
                "jsonrpc": "2.0",
                "id": "self-test-ping",
                "method": "ping"
            });
            match self.send_request(&ping_req) {
                Ok((c, resp)) => {
                    final_conn = c;
                    if let Some(rpc_err) = resp.get("error") {
                        let err = BridgeError::ProtocolError {
                            status: Some(200),
                            detail: format!("ping 返回 JSON-RPC 错误：{rpc_err}"),
                        };
                        return SelfTestReport::failure(
                            start.elapsed().as_millis() as u64,
                            conn_path,
                            self.config.mode.map(|m| m.as_str().to_string()),
                            self.config.session_id.clone(),
                            &err,
                        );
                    }
                    probe_used = "ping".to_string();
                }
                Err(err) => {
                    return SelfTestReport::failure(
                        start.elapsed().as_millis() as u64,
                        conn_path,
                        self.config.mode.map(|m| m.as_str().to_string()),
                        self.config.session_id.clone(),
                        &err,
                    );
                }
            }
        }

        SelfTestReport {
            ok: true,
            latency_ms: start.elapsed().as_millis() as u64,
            connection_file: conn_path,
            endpoint: Some(final_conn.endpoint),
            pid: Some(final_conn.pid),
            port: Some(final_conn.port),
            generation: Some(final_conn.generation),
            protocol_version,
            mode: self.config.mode.map(|m| m.as_str().to_string()),
            session_id: self.config.session_id.clone(),
            probe: Some(probe_used),
            error_code: None,
            message: "zGIS MCP 桥接自检通过".into(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelfTestReport {
    pub ok: bool,
    pub latency_ms: u64,
    pub connection_file: String,
    pub endpoint: Option<String>,
    pub pid: Option<u32>,
    pub port: Option<u16>,
    pub generation: Option<u64>,
    pub protocol_version: Option<String>,
    pub mode: Option<String>,
    pub session_id: String,
    pub probe: Option<String>,
    pub error_code: Option<String>,
    pub message: String,
}

impl SelfTestReport {
    fn failure(
        latency_ms: u64,
        connection_file: String,
        mode: Option<String>,
        session_id: String,
        err: &BridgeError,
    ) -> Self {
        Self {
            ok: false,
            latency_ms,
            connection_file,
            endpoint: None,
            pid: err.pid(),
            port: err.port(),
            generation: None,
            protocol_version: None,
            mode,
            session_id,
            probe: None,
            error_code: Some(err.code().to_string()),
            message: err.to_string(),
        }
    }
}

fn write_json_line<W: Write>(writer_lock: &Mutex<W>, value: &Value) -> io::Result<()> {
    let serialized =
        serde_json::to_string(value).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    let mut writer = writer_lock.lock().unwrap_or_else(|e| e.into_inner());
    writer.write_all(serialized.as_bytes())?;
    writer.write_all(b"\n")?;
    writer.flush()
}
