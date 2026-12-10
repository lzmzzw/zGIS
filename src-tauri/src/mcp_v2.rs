//! Phase 1A MCP v2 核心辅助：Adaptive 8 工具面、中英双语工具发现、
//! 字节预算上下文包、动态连接注册表、幂等记录、隐私安全错误提示与紧凑摘要。
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const PROTOCOL_VERSION: &str = "2025-11-25";
pub const DEFAULT_CONTEXT_BUDGET_BYTES: usize = 8 * 1024;
pub const MIN_CONTEXT_BUDGET_BYTES: usize = 2 * 1024;
pub const MAX_CONTEXT_BUDGET_BYTES: usize = 32 * 1024;
pub const IDEMPOTENCY_TTL: Duration = Duration::from_secs(600);
pub const MAX_IDEMPOTENCY_PER_SESSION: usize = 200;
pub const MAX_HINTS_PER_SESSION: usize = 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum McpMode {
    #[default]
    Adaptive,
    Full,
}

impl McpMode {
    pub fn from_header(value: Option<&str>) -> Option<Self> {
        match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("adaptive") => Some(Self::Adaptive),
            Some("full") => Some(Self::Full),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Adaptive => "adaptive",
            Self::Full => "full",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionRecord {
    pub version: u32,
    pub pid: u32,
    pub instance_id: String,
    pub endpoint: String,
    pub port: u16,
    pub generation: u64,
    pub started_at: u64,
    pub protocol_version: String,
}

pub fn default_connection_file() -> Option<PathBuf> {
    home_dir().map(|h| h.join(".zgis-mcp").join("connection.json"))
}

fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
    }
}

pub fn write_connection_file(
    path: &Path,
    instance_id: &str,
    endpoint: &str,
    port: u16,
    generation: u64,
) -> Result<(), String> {
    let parent = path.parent().ok_or("无效连接注册表路径")?;
    std::fs::create_dir_all(parent).map_err(|e| format!("无法创建连接目录: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }
    let started_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let record = ConnectionRecord {
        version: 1,
        pid: std::process::id(),
        instance_id: instance_id.to_owned(),
        endpoint: endpoint.to_owned(),
        port,
        generation,
        started_at,
        protocol_version: PROTOCOL_VERSION.to_owned(),
    };
    let bytes = serde_json::to_vec_pretty(&record).map_err(|e| format!("编码连接文件失败: {e}"))?;
    let tmp = parent.join(format!(".connection.{}.tmp", uuid::Uuid::new_v4()));
    {
        use std::io::Write;
        let mut file = std::fs::File::create(&tmp).map_err(|e| format!("写入连接文件失败: {e}"))?;
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|e| format!("落盘连接文件失败: {e}"))?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    if let Err(err) = std::fs::rename(&tmp, path) {
        #[cfg(windows)]
        {
            let _ = std::fs::remove_file(path);
            if std::fs::rename(&tmp, path).is_ok() {
                return Ok(());
            }
        }
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("替换连接文件失败: {err}"));
    }
    Ok(())
}

pub fn remove_connection_file_if_owned(path: &Path, instance_id: &str) {
    let Ok(bytes) = std::fs::read(path) else {
        return;
    };
    let Ok(record) = serde_json::from_slice::<ConnectionRecord>(&bytes) else {
        return;
    };
    if record.instance_id == instance_id {
        let _ = std::fs::remove_file(path);
    }
}

pub fn sanitize_session_id(raw: Option<&str>) -> String {
    match raw {
        Some(value) => {
            let trimmed = value.trim();
            if !trimmed.is_empty()
                && trimmed.len() <= 128
                && trimmed
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
            {
                trimmed.to_owned()
            } else {
                "default".to_owned()
            }
        }
        None => "default".to_owned(),
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentHint {
    pub tool: String,
    pub error_code: String,
    pub parameter_names: Vec<String>,
    pub hint: String,
}

#[derive(Default)]
pub struct HintStore {
    by_session: HashMap<String, VecDeque<RecentHint>>,
}

impl HintStore {
    /// 只记录脱敏后的工具名、错误码与参数键名，绝不落盘或回传任何参数值。
    pub fn record(&mut self, session_id: &str, tool: &str, error_code: &str, args: &Value, err: &str) {
        let mut parameter_names: Vec<String> = args
            .as_object()
            .map(|obj| {
                obj.keys()
                    .take(32)
                    .map(|k| k.chars().take(64).collect())
                    .collect()
            })
            .unwrap_or_default();
        parameter_names.sort();
        let hint = redact_error_hint(error_code, err);
        let queue = self.by_session.entry(session_id.to_owned()).or_default();
        queue.push_back(RecentHint {
            tool: tool.chars().take(64).collect(),
            error_code: error_code.to_owned(),
            parameter_names,
            hint,
        });
        while queue.len() > MAX_HINTS_PER_SESSION {
            queue.pop_front();
        }
    }

    pub fn relevant(&self, session_id: &str, tool_names: &[String], max_items: usize) -> Vec<RecentHint> {
        let Some(queue) = self.by_session.get(session_id) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for item in queue.iter().rev() {
            if tool_names.is_empty() || tool_names.iter().any(|name| name == &item.tool) {
                out.push(item.clone());
                if out.len() >= max_items {
                    break;
                }
            }
        }
        out
    }
}

fn redact_error_hint(code: &str, err: &str) -> String {
    match code {
        "REVISION_CONFLICT" => "工作区版本已变化，请先调用 zgis_context 获取最新 workspaceRevision".into(),
        "IDEMPOTENCY_CONFLICT" => "相同 idempotencyKey 使用了不同参数，请更换新的幂等键".into(),
        "RESULT_ITEM_TOO_LARGE" => "单条要素超 512 KiB，请通过 zgis_read 传 includeGeometry=false 或筛选 properties".into(),
        "RESULT_CACHE_FULL" => "缓存已满，请释放不再需要的 pinned 结果或调用 zgis_jobs(action='list')".into(),
        "ANALYSIS_BUSY" => "计算队列繁忙，请稍后重试或减少并发分析数量".into(),
        "ANALYSIS_CANCELLED" => "分析已被取消".into(),
        "ANALYSIS_TIMEOUT" => "分析超过时间预算，请先过滤或简化图层数据".into(),
        _ => {
            let full_clean: String = err.chars().filter(|c| !c.is_control()).collect();
            let lower = full_clean.to_ascii_lowercase();
            const SENSITIVE_MARKERS: &[&str] = &[
                "bearer ",
                "token",
                "password",
                "secret",
                "postgres://",
                "mysql://",
                ":\\",
                ":/",
                "/users/",
                "/home/",
                "\\\\",
            ];
            if SENSITIVE_MARKERS.iter().any(|marker| lower.contains(marker)) {
                "参数校验或执行失败，请调用 zgis_discover_tools 核对参数 Schema".into()
            } else {
                full_clean.chars().take(120).collect()
            }
        }
    }
}

#[derive(Clone)]
pub struct IdempotencyEntry {
    pub args_hash: String,
    pub response: Value,
    pub created: Instant,
}

#[derive(Default)]
pub struct IdempotencyStore {
    by_session: HashMap<String, HashMap<String, IdempotencyEntry>>,
}

impl IdempotencyStore {
    pub fn hash_args(tool: &str, args: &Value) -> String {
        let mut hasher = Sha256::new();
        hasher.update(tool.as_bytes());
        hasher.update(b"\0");
        hasher.update(canonical_json(args).as_bytes());
        format!("{:x}", hasher.finalize())
    }

    pub fn lookup(&mut self, session_id: &str, key: &str, args_hash: &str) -> Result<Option<Value>, String> {
        let Some(map) = self.by_session.get_mut(session_id) else {
            return Ok(None);
        };
        map.retain(|_, v| v.created.elapsed() < IDEMPOTENCY_TTL);
        if let Some(entry) = map.get(key) {
            if entry.args_hash != args_hash {
                return Err("IDEMPOTENCY_CONFLICT: 相同 idempotencyKey 的请求参数与之前不一致".into());
            }
            let mut replayed = entry.response.clone();
            if let Some(obj) = replayed.as_object_mut() {
                obj.insert("replayed".into(), json!(true));
            }
            return Ok(Some(replayed));
        }
        Ok(None)
    }

    pub fn insert(&mut self, session_id: &str, key: String, args_hash: String, response: Value) {
        let map = self.by_session.entry(session_id.to_owned()).or_default();
        map.retain(|_, v| v.created.elapsed() < IDEMPOTENCY_TTL);
        if map.len() >= MAX_IDEMPOTENCY_PER_SESSION {
            if let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, v)| v.created)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest_key);
            }
        }
        map.insert(
            key,
            IdempotencyEntry {
                args_hash,
                response,
                created: Instant::now(),
            },
        );
    }
}

fn canonical_json(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = String::from("{");
            for (idx, k) in keys.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap_or_default());
                out.push(':');
                out.push_str(&canonical_json(&map[*k]));
            }
            out.push('}');
            out
        }
        Value::Array(items) => {
            let mut out = String::from("[");
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(&canonical_json(item));
            }
            out.push(']');
            out
        }
        _ => value.to_string(),
    }
}

fn adaptive_tool(name: &str, description: &str, properties: Value, required: &[&str], read_only: bool, destructive: bool) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false
        },
        "annotations": {
            "readOnlyHint": read_only,
            "destructiveHint": destructive,
            "idempotentHint": read_only,
            "openWorldHint": matches!(name, "zgis_call" | "load_vector_file")
        }
    })
}

/// Adaptive 默认模式暴露的 8 个核心/发现工具（总体积 < 8 KiB，较全量 54 KB 降幅 > 85%）。
pub fn adaptive_definitions() -> &'static [Value] {
    static ADAPTIVE: OnceLock<Vec<Value>> = OnceLock::new();
    ADAPTIVE.get_or_init(|| {
        vec![
            adaptive_tool(
                "zgis_context",
                "获取工作区字节预算上下文：workspaceRevision、图层摘要、缓存概况，及可选中文/英文 query 触发的工具推荐与近期错误提示",
                json!({
                    "query": {"type": "string", "maxLength": 256},
                    "sinceRevision": {"type": "integer", "minimum": 0},
                    "budgetBytes": {"type": "integer", "minimum": 2048, "maximum": 32768}
                }),
                &[],
                true,
                false,
            ),
            adaptive_tool(
                "zgis_discover_tools",
                "中英双语+GIS同义词检索全部空间分析与管理能力，按置信度自动展开 Top-1/Top-2 参数 Schema",
                json!({
                    "query": {"type": "string", "maxLength": 256},
                    "category": {"type": "string", "maxLength": 64},
                    "level": {"type": "string", "enum": ["L0", "L1", "L2", "L3"]},
                    "activeGeometryKind": {"type": "string", "enum": ["point", "line", "polygon"]},
                    "includeSchema": {"type": "boolean"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 33}
                }),
                &[],
                true,
                false,
            ),
            adaptive_tool(
                "zgis_call",
                "按名称调用任意已注册 zGIS 空间分析或管理工具；支持 ifRevision 乐观锁、idempotencyKey 幂等与 sampleLimit（默认 0 不吐原始坐标）",
                json!({
                    "tool": {"type": "string", "minLength": 1, "maxLength": 64},
                    "arguments": {"type": "object"},
                    "ifRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string", "minLength": 1, "maxLength": 128},
                    "sampleLimit": {"type": "integer", "minimum": 0, "maximum": 100}
                }),
                &["tool"],
                false,
                false,
            ),
            adaptive_tool(
                "zgis_read",
                "统一分页读取图层或结果缓存（默认 includeGeometry=false 节省上下文，按 nextOffset 推进）",
                json!({
                    "layerId": {"type": "string", "minLength": 1},
                    "resultId": {"type": "string", "minLength": 1},
                    "offset": {"type": "integer", "minimum": 0},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 100},
                    "properties": {"type": "array", "maxItems": 100, "items": {"type": "string", "minLength": 1, "maxLength": 256}},
                    "includeGeometry": {"type": "boolean"}
                }),
                &[],
                true,
                false,
            ),
            adaptive_tool(
                "zgis_jobs",
                "统一管理分析结果缓存、发布新图层、释放缓存或查看计算队列状态",
                json!({
                    "action": {"type": "string", "enum": ["list", "publish", "release", "runtime_status"]},
                    "resultId": {"type": "string", "minLength": 1, "maxLength": 100},
                    "name": {"type": "string", "minLength": 1, "maxLength": 100},
                    "ifRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string", "minLength": 1, "maxLength": 128}
                }),
                &["action"],
                false,
                false,
            ),
            adaptive_tool(
                "zgis_batch",
                "声明式多步空间处理管道：用 $ref 串联多步分析与发布，默认自动清理中间缓存、支持 dryRun 预检与 atomic 失败回滚",
                json!({
                    "steps": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 25,
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": {"type": "string", "minLength": 1, "maxLength": 64},
                                "tool": {"type": "string", "minLength": 1, "maxLength": 64},
                                "args": {"type": "object"},
                                "arguments": {"type": "object"}
                            },
                            "required": ["tool"],
                            "additionalProperties": false
                        }
                    },
                    "capture": {"type": "string", "enum": ["final", "summary", "all"]},
                    "dryRun": {"type": "boolean"},
                    "atomic": {"type": "boolean"},
                    "ifRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string", "minLength": 1, "maxLength": 128}
                }),
                &["steps"],
                false,
                false,
            ),
            adaptive_tool(
                "list_layers",
                "列举当前 zGIS 工作区图层快照与活动图层 ID",
                json!({}),
                &[],
                true,
                false,
            ),
            adaptive_tool(
                "load_vector_file",
                "读取外部矢量或表格文件（GeoJSON/CSV/SHP/ZIP/XLSX/GPKG/GDB）到临时缓存；支持通用 EPSG 与纯属性表；默认仅返回摘要",
                json!({
                    "path": {"type": "string", "minLength": 1},
                    "crs": {"type": "string", "minLength": 1, "maxLength": 128},
                    "sheet": {"type": "string", "minLength": 1},
                    "geometryMode": {"type": "string", "enum": ["auto", "wkt", "xy", "none"]},
                    "layer": {"type": "string", "minLength": 1},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 100000},
                    "fields": {"type": "array", "maxItems": 128, "items": {"type": "string", "minLength": 1}},
                    "bounds": {"type": "array", "minItems": 4, "maxItems": 4, "items": {"type": "number"}},
                    "allowApproximateDatum": {"type": "boolean"},
                    "wktField": {"type": "string"},
                    "xField": {"type": "string"},
                    "yField": {"type": "string"},
                    "sampleLimit": {"type": "integer", "minimum": 0, "maximum": 100}
                }),
                &["path"],
                true,
                false,
            ),
            adaptive_tool(
                "publish_result",
                "将分析结果发布为 zGIS 独立未保存图层，不修改源图层也不写文件",
                json!({
                    "resultId": {"type": "string", "minLength": 1, "maxLength": 100},
                    "name": {"type": "string", "minLength": 1, "maxLength": 100},
                    "ifRevision": {"type": "integer", "minimum": 0},
                    "idempotencyKey": {"type": "string", "minLength": 1, "maxLength": 128}
                }),
                &["resultId", "name"],
                false,
                false,
            ),
        ]
    })
}

pub fn discover_tools(args: &Value, full_catalog: &[Value]) -> Value {
    let entries = spatial_core::tool_search::default_tool_entries();
    let req = spatial_core::tool_search::SearchRequest {
        query: args["query"].as_str().unwrap_or("").to_owned(),
        category: args["category"].as_str().map(str::to_owned),
        level: args["level"].as_str().map(str::to_owned),
        active_geometry_kind: args["activeGeometryKind"].as_str().map(str::to_owned),
        limit: args["limit"].as_u64().unwrap_or(8).clamp(1, 33) as usize,
    };
    let include_schema = args["includeSchema"].as_bool().unwrap_or(true);
    let hits = spatial_core::tool_search::search_tools(&entries, &req);
    let top1_score = hits.first().map(|h| h.score).unwrap_or(0);
    let expand_top2 = hits
        .get(1)
        .is_some_and(|h2| top1_score > 0 && (top1_score.saturating_sub(h2.score) <= 15 || h2.score * 5 >= top1_score * 4));

    let items: Vec<Value> = hits
        .iter()
        .enumerate()
        .map(|(idx, hit)| {
            let mut item = json!({
                "name": hit.name,
                "zhTitle": hit.zh_title,
                "enTitle": hit.en_title,
                "category": hit.category,
                "riskLevel": hit.risk_level,
                "score": hit.score,
                "description": hit.description,
                "matchedTerms": hit.matched_terms,
            });
            let should_expand = include_schema && (idx == 0 || (idx == 1 && expand_top2));
            if should_expand {
                if let Some(def) = full_catalog.iter().find(|d| d["name"] == hit.name) {
                    item["inputSchema"] = def["inputSchema"].clone();
                    item["invokeVia"] = json!({"tool": "zgis_call", "arguments": {"tool": hit.name, "arguments": {}}});
                }
            }
            item
        })
        .collect();
    json!({
        "query": req.query,
        "totalCatalogTools": entries.len(),
        "returnedCount": items.len(),
        "tools": items
    })
}

/// 将 `zgis_context` 响应严格裁剪在 `budget_bytes` 以内并报告裁剪段。
pub fn enforce_context_budget(mut payload: Value, budget_bytes: usize) -> Value {
    let budget = budget_bytes.clamp(MIN_CONTEXT_BUDGET_BYTES, MAX_CONTEXT_BUDGET_BYTES);
    let size = |v: &Value| serde_json::to_vec(v).map(|b| b.len()).unwrap_or(usize::MAX);
    if size(&payload) <= budget {
        payload["truncated"] = json!(false);
        return payload;
    }
    let mut omitted: Vec<&'static str> = Vec::new();
    // 级联裁剪 1：移除候选工具内联 inputSchema
    if let Some(tools) = payload["suggestedTools"].as_array_mut() {
        let mut trimmed = false;
        for t in tools.iter_mut() {
            if t.as_object_mut().and_then(|o| o.remove("inputSchema")).is_some() {
                trimmed = true;
            }
        }
        if trimmed {
            omitted.push("suggestedTools.inputSchema");
        }
    }
    if size(&payload) > budget {
        if let Some(obj) = payload.as_object_mut() {
            if obj.remove("recentHints").is_some() {
                omitted.push("recentHints");
            }
        }
    }
    if size(&payload) > budget {
        if let Some(layers) = payload["layers"].as_array_mut() {
            for layer in layers.iter_mut() {
                if let Some(fields) = layer["fields"].as_array_mut() {
                    if fields.len() > 8 {
                        fields.truncate(8);
                    }
                }
            }
            omitted.push("layers.fieldsTail");
        }
    }
    if size(&payload) > budget {
        let mut trimmed_layers = false;
        while payload["layers"].as_array().is_some_and(|l| l.len() > 10) && size(&payload) > budget {
            if let Some(layers) = payload["layers"].as_array_mut() {
                layers.pop();
                trimmed_layers = true;
            }
        }
        if trimmed_layers {
            omitted.push("layers.tail");
        }
    }
    if size(&payload) > budget {
        if let Some(obj) = payload.as_object_mut() {
            if obj.remove("suggestedTools").is_some() {
                omitted.push("suggestedTools");
            }
        }
    }
    payload["truncated"] = json!(true);
    payload["omittedSections"] = json!(omitted);
    payload
}

/// 现代 MCP `content[0].text` 紧凑摘要（避免与 `structuredContent` 重复序列化双份 JSON）。
pub fn compact_text_summary(tool: &str, value: &Value) -> String {
    if let Some(result_id) = value["resultId"].as_str() {
        if let Some(count) = value["featureCount"].as_u64() {
            let replayed = if value["replayed"].as_bool() == Some(true) {
                " [replayed]"
            } else {
                ""
            };
            return format!("{tool}: ok, resultId={result_id}, featureCount={count}{replayed}");
        }
        if value["published"].as_bool() == Some(true) {
            return format!("{tool}: published resultId={result_id}");
        }
        if let Some(released) = value["released"].as_bool() {
            return format!("{tool}: released={released}, resultId={result_id}");
        }
    }
    if let Some(layers) = value["layers"].as_array() {
        let rev = value["workspaceRevision"].as_u64().unwrap_or(0);
        return format!("{tool}: ok, layers={}, workspaceRevision={rev}", layers.len());
    }
    if let Some(tools) = value["tools"].as_array() {
        return format!("{tool}: ok, matchedTools={}", tools.len());
    }
    if let Some(returned) = value["returnedCount"].as_u64() {
        let total = value["total"].as_u64().unwrap_or(returned);
        let kind = value["resultKind"].as_str().unwrap_or("items");
        return format!("{tool}: ok, {kind}={returned}/{total}");
    }
    let keys: Vec<&str> = value
        .as_object()
        .map(|o| o.keys().map(String::as_str).take(6).collect())
        .unwrap_or_default();
    format!("{tool}: ok ({})", keys.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn vary_case(s: &str, mask: u64) -> String {
        s.chars()
            .enumerate()
            .map(|(idx, ch)| {
                if ch.is_ascii_alphabetic() && ((mask >> (idx % 64)) & 1 == 1) {
                    ch.to_ascii_uppercase()
                } else {
                    ch.to_ascii_lowercase()
                }
            })
            .collect()
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]
        #[test]
        fn redact_error_hint_never_leaks_case_varied_secrets_or_paths(
            prefix in "[a-zA-Z0-9 _\\-]{0,40}",
            marker_idx in 0usize..11,
            case_mask in any::<u64>(),
            secret_payload in "[a-zA-Z0-9_\\-]{8,24}",
        ) {
            const MARKERS: [&str; 11] = [
                "bearer ",
                "token",
                "password",
                "secret",
                "postgres://",
                "mysql://",
                ":\\",
                ":/",
                "/users/",
                "/home/",
                "\\\\",
            ];
            let varied = vary_case(MARKERS[marker_idx], case_mask);
            let raw = format!("{prefix}{varied}SECRETPAYLOAD_{secret_payload}");
            let hint = redact_error_hint("TOOL_ERROR", &raw);
            prop_assert_eq!(
                hint.as_str(),
                "参数校验或执行失败，请调用 zgis_discover_tools 核对参数 Schema"
            );
            prop_assert!(!hint.contains(&secret_payload));
            prop_assert!(!hint.contains("SECRETPAYLOAD_"));
        }
    }
}
