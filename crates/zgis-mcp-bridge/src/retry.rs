//! Retry-safety classification and exponential backoff parameters.
//!
//! Iron rule: mutations without an explicit `idempotencyKey` are NEVER automatically replayed.

use serde_json::Value;
use std::time::Duration;

pub const ENV_RECONNECT_TIMEOUT_SECONDS: &str = "ZGIS_MCP_RECONNECT_TIMEOUT_SECONDS";
pub const DEFAULT_RECONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub const DEFAULT_INITIAL_BACKOFF: Duration = Duration::from_millis(100);
pub const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(2);

/// Explicitly read-only MCP tool names safe to replay on disconnect / 503.
const READ_ONLY_TOOLS: &[&str] = &[
    "zgis_context",
    "zgis_discover_tools",
    "zgis_read",
    "zgis_visual_review",
    "list_layers",
    "describe_layer",
    "read_features",
    "read_result",
    "list_results",
    "audit_workspace",
    "inspect_gdb_layers",
    "inspect_excel_sheets",
];

/// Determine whether a JSON-RPC request is safe to reconnect and replay after
/// a connection refusal, HTTP 503, or mid-flight disconnect.
pub fn is_retry_safe(req: &Value) -> bool {
    let Some(method) = req.get("method").and_then(Value::as_str) else {
        return false;
    };

    match method {
        "initialize" | "ping" | "tools/list" => true,
        "tools/call" => {
            let Some(params) = req.get("params") else {
                return false;
            };
            let Some(tool_name) = params.get("name").and_then(Value::as_str) else {
                return false;
            };
            let args = params.get("arguments");

            if READ_ONLY_TOOLS.contains(&tool_name) {
                return true;
            }
            if tool_name == "zgis_jobs" {
                let is_status = args
                    .and_then(|a| a.get("action"))
                    .and_then(Value::as_str)
                    == Some("status");
                if is_status {
                    return true;
                }
            }
            if tool_name == "zgis_call" {
                return has_idempotency_key(args) || has_nested_idempotency_key(args);
            }
            has_idempotency_key(args)
        }
        _ => false,
    }
}

fn has_idempotency_key(args: Option<&Value>) -> bool {
    args.and_then(|a| a.get("idempotencyKey"))
        .and_then(Value::as_str)
        .is_some_and(|key| !key.trim().is_empty())
}

fn has_nested_idempotency_key(args: Option<&Value>) -> bool {
    args.and_then(|a| a.get("arguments"))
        .and_then(|nested| nested.get("idempotencyKey"))
        .and_then(Value::as_str)
        .is_some_and(|key| !key.trim().is_empty())
}

/// Read reconnect timeout window from `ZGIS_MCP_RECONNECT_TIMEOUT_SECONDS` (default 15s).
pub fn reconnect_timeout_from_env() -> Duration {
    let Ok(raw) = std::env::var(ENV_RECONNECT_TIMEOUT_SECONDS) else {
        return DEFAULT_RECONNECT_TIMEOUT;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return DEFAULT_RECONNECT_TIMEOUT;
    }
    match trimmed.parse::<f64>() {
        Ok(secs) if secs.is_finite() && secs >= 0.0 => {
            let clamped = secs.min(300.0);
            Duration::from_secs_f64(clamped)
        }
        _ => DEFAULT_RECONNECT_TIMEOUT,
    }
}
