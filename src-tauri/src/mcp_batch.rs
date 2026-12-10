//! Phase 1B 声明式多步空间分析管道引擎 (`zgis_batch`)：
//! 支持 `$ref` + JSON Pointer 跨步引用、`dryRun` 全链路预检、`capture` 自动清理中间缓存与 `atomic` 失败回滚。
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

pub const MAX_BATCH_STEPS: usize = 25;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureMode {
    Final,
    Summary,
    All,
}

impl CaptureMode {
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw.unwrap_or("final") {
            "final" => Ok(Self::Final),
            "summary" => Ok(Self::Summary),
            "all" => Ok(Self::All),
            _ => Err("capture 必须为 final、summary 或 all".into()),
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Final => "final",
            Self::Summary => "summary",
            Self::All => "all",
        }
    }
}

#[derive(Clone, Debug)]
pub struct BatchStep {
    pub id: String,
    pub tool: String,
    pub args: Value,
}

#[derive(Clone, Debug)]
pub struct ParsedBatch {
    pub steps: Vec<BatchStep>,
    pub capture: CaptureMode,
    pub dry_run: bool,
    pub atomic: bool,
    pub if_revision: Option<u64>,
    pub idempotency_key: Option<String>,
}

pub fn parse_batch_request(args: &Value) -> Result<ParsedBatch, String> {
    let obj = args.as_object().ok_or("zgis_batch 参数必须为对象")?;
    let steps_raw = obj
        .get("steps")
        .and_then(Value::as_array)
        .ok_or("zgis_batch 缺少 steps 数组")?;
    if steps_raw.is_empty() || steps_raw.len() > MAX_BATCH_STEPS {
        return Err("zgis_batch 步骤数必须为 1 至 25 步".into());
    }
    let capture = CaptureMode::parse(obj.get("capture").and_then(Value::as_str))?;
    let dry_run = obj.get("dryRun").and_then(Value::as_bool).unwrap_or(false);
    let atomic = obj.get("atomic").and_then(Value::as_bool).unwrap_or(true);
    let if_revision = obj.get("ifRevision").and_then(Value::as_u64);
    let idempotency_key = obj
        .get("idempotencyKey")
        .and_then(Value::as_str)
        .map(str::to_owned);

    let mut seen_ids = HashSet::new();
    let mut steps = Vec::with_capacity(steps_raw.len());
    for (idx, raw) in steps_raw.iter().enumerate() {
        let step_obj = raw.as_object().ok_or("zgis_batch 每个步骤必须为对象")?;
        let id = step_obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| {
                !s.is_empty()
                    && s.len() <= 64
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            })
            .map(str::to_owned)
            .unwrap_or_else(|| format!("step_{}", idx + 1));
        if !seen_ids.insert(id.clone()) {
            return Err(format!("zgis_batch 步骤 id 重复：{id}"));
        }
        let tool = step_obj
            .get("tool")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && s.len() <= 64)
            .ok_or("zgis_batch 步骤缺少有效 tool 名称")?
            .to_owned();
        if matches!(
            tool.as_str(),
            "zgis_batch" | "zgis_call" | "zgis_context" | "zgis_discover_tools" | "zgis_jobs"
        ) {
            return Err("zgis_batch 禁止嵌套调用管道或发现类工具".into());
        }
        if matches!(tool.as_str(), "export_layer" | "export_split_by_attribute") {
            return Err(
                "BATCH_L3_FORBIDDEN: 落盘导出工具不能在 zgis_batch 中执行，请单独调用并经桌面确认"
                    .into(),
            );
        }
        if atomic
            && matches!(
                tool.as_str(),
                "set_layer_visibility"
                    | "set_layer_style"
                    | "rename_layer"
                    | "update_feature_attributes"
                    | "delete_features"
                    | "split_layer_to_memory"
            )
        {
            return Err(
                "BATCH_ATOMIC_UI_FORBIDDEN: atomic=true 时禁止在 zgis_batch 中调用无法后端回滚的界面变更工具，请改传 atomic=false 或单独调用"
                    .into(),
            );
        }
        let step_args = step_obj
            .get("args")
            .or_else(|| step_obj.get("arguments"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        if !step_args.is_object() {
            return Err(format!("zgis_batch 步骤 {id} 的 args 必须为对象"));
        }
        steps.push(BatchStep {
            id,
            tool,
            args: step_args,
        });
    }

    Ok(ParsedBatch {
        steps,
        capture,
        dry_run,
        atomic,
        if_revision,
        idempotency_key,
    })
}

/// 解析 `$ref` 引用，支持：
/// - `{"$ref": "s1.resultId"}` 或 `{"$ref": "s1.summary.bbox"}`
/// - `{"$ref": "s1#/resultId"}` 或 `{"$ref": "#/steps/s1/resultId"}`
pub fn parse_ref_expression(expr: &str) -> Result<(String, Vec<String>), String> {
    let trimmed = expr.trim();
    if let Some(rest) = trimmed.strip_prefix("#/steps/") {
        let mut parts = rest.split('/').map(unescape_pointer);
        let step_id = parts
            .next()
            .filter(|s| !s.is_empty())
            .ok_or("无效的 $ref 步骤引用")?;
        let path: Vec<String> = parts.collect();
        if path.is_empty() {
            return Err("无效的 $ref 字段路径".into());
        }
        return Ok((step_id, path));
    }
    if let Some((step_id, pointer)) = trimmed.split_once("#/") {
        if step_id.is_empty() || pointer.is_empty() {
            return Err("无效的 $ref JSON Pointer 引用".into());
        }
        let path: Vec<String> = pointer.split('/').map(unescape_pointer).collect();
        return Ok((step_id.to_owned(), path));
    }
    let mut parts = trimmed.split('.');
    let step_id = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or("无效的 $ref 步骤引用")?;
    let path: Vec<String> = parts.map(str::to_owned).collect();
    if path.is_empty() {
        return Err("无效的 $ref 字段路径".into());
    }
    Ok((step_id.to_owned(), path))
}

fn unescape_pointer(token: &str) -> String {
    token.replace("~1", "/").replace("~0", "~")
}

/// 递归解析步骤参数中的 `{"$ref": "..."}` 对象。
pub fn resolve_refs(value: &Value, outputs: &HashMap<String, Value>) -> Result<Value, String> {
    match value {
        Value::Object(map) => {
            if map.len() == 1 {
                if let Some(ref_expr) = map.get("$ref").and_then(Value::as_str) {
                    let (step_id, path) = parse_ref_expression(ref_expr)?;
                    let mut current = outputs
                        .get(&step_id)
                        .ok_or_else(|| format!("$ref 引用了未执行或不存在的步骤：{step_id}"))?;
                    for segment in &path {
                        current = match current {
                            Value::Object(obj) => obj.get(segment).ok_or_else(|| {
                                format!("$ref 在步骤 {step_id} 中找不到字段：{segment}")
                            })?,
                            Value::Array(arr) => {
                                let idx: usize = segment.parse().map_err(|_| {
                                    format!("$ref 数组索引无效：{segment}")
                                })?;
                                arr.get(idx).ok_or_else(|| {
                                    format!("$ref 在步骤 {step_id} 中数组越界：{idx}")
                                })?
                            }
                            _ => {
                                return Err(format!(
                                    "$ref 无法从步骤 {step_id} 的标量值继续访问：{segment}"
                                ))
                            }
                        };
                    }
                    return Ok(current.clone());
                }
            }
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), resolve_refs(v, outputs)?);
            }
            Ok(Value::Object(out))
        }
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(resolve_refs(item, outputs)?);
            }
            Ok(Value::Array(out))
        }
        _ => Ok(value.clone()),
    }
}

/// 静态预检步骤中所有 `$ref` 引用是否只指向前序步骤，并返回占位替换后的参数用于 schema 校验。
pub fn dry_run_resolve_refs(
    value: &Value,
    prior_step_ids: &HashSet<String>,
) -> Result<Value, String> {
    match value {
        Value::Object(map) => {
            if map.len() == 1 {
                if let Some(ref_expr) = map.get("$ref").and_then(Value::as_str) {
                    let (step_id, path) = parse_ref_expression(ref_expr)?;
                    if !prior_step_ids.contains(&step_id) {
                        return Err(format!("$ref 不能引用未定义或后续步骤：{step_id}"));
                    }
                    // 按常见字段推断类型占位符，便于干跑阶段执行静态 schema 校验。
                    let last = path.last().map(String::as_str).unwrap_or("");
                    return Ok(match last {
                        "bbox" => json!([0.0, 0.0, 1.0, 1.0]),
                        "featureCount" | "workspaceRevision" | "total" => json!(1),
                        _ => json!("__dry_run_ref__"),
                    });
                }
            }
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), dry_run_resolve_refs(v, prior_step_ids)?);
            }
            Ok(Value::Object(out))
        }
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(dry_run_resolve_refs(item, prior_step_ids)?);
            }
            Ok(Value::Array(out))
        }
        _ => Ok(value.clone()),
    }
}

pub fn step_risk_level(tool: &str) -> &'static str {
    match tool {
        "publish_result"
        | "release_result"
        | "set_layer_visibility"
        | "set_layer_style"
        | "zoom_to_layer"
        | "select_features"
        | "set_basemap"
        | "rename_layer" => "L1",
        "update_feature_attributes" | "delete_features" | "split_layer_to_memory" => "L2",
        "export_layer" | "export_split_by_attribute" | "export_gpkg" => "L3",
        _ => "L0",
    }
}

pub fn summarize_step_output(step: &BatchStep, output: &Value) -> Value {
    let mut item = json!({
        "id": step.id,
        "tool": step.tool,
        "riskLevel": step_risk_level(&step.tool),
    });
    if let Some(rid) = output["resultId"].as_str() {
        item["resultId"] = json!(rid);
    }
    if let Some(count) = output["featureCount"].as_u64() {
        item["featureCount"] = json!(count);
    }
    if let Some(published) = output["published"].as_bool() {
        item["published"] = json!(published);
    }
    if let Some(rev) = output["workspaceRevision"].as_u64() {
        item["workspaceRevision"] = json!(rev);
    }
    item
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dot_and_json_pointer_refs_and_resolves_nested_values() {
        let mut outputs = HashMap::new();
        outputs.insert(
            "s1".into(),
            json!({"resultId": "r-100", "summary": {"bbox": [114.0, 30.0, 115.0, 31.0]}}),
        );
        let args = json!({
            "source": {"resultId": {"$ref": "s1.resultId"}},
            "bbox": {"$ref": "#/steps/s1/summary/bbox"},
            "nested": [{"x": {"$ref": "s1#/summary/bbox/0"}}]
        });
        let resolved = resolve_refs(&args, &outputs).unwrap();
        assert_eq!(resolved["source"]["resultId"], "r-100");
        assert_eq!(resolved["bbox"], json!([114.0, 30.0, 115.0, 31.0]));
        assert_eq!(resolved["nested"][0]["x"], json!(114.0));
    }

    #[test]
    fn rejects_forward_references_and_nested_batch() {
        let parsed = parse_batch_request(&json!({
            "steps": [{"id": "s1", "tool": "zgis_batch", "args": {}}]
        }));
        assert!(parsed.is_err());

        let prior = HashSet::new();
        let err = dry_run_resolve_refs(&json!({"source": {"resultId": {"$ref": "s2.resultId"}}}), &prior)
            .unwrap_err();
        assert!(err.contains("s2"));
    }

    #[test]
    fn blocks_l3_disk_export_tools_inside_batch() {
        for tool in ["export_layer", "export_split_by_attribute"] {
            let err = parse_batch_request(&json!({
                "steps": [{"id": "s1", "tool": tool, "args": {}}]
            }))
            .unwrap_err();
            assert!(
                err.starts_with("BATCH_L3_FORBIDDEN:"),
                "expected BATCH_L3_FORBIDDEN for {tool}, got {err}"
            );
        }
    }

    #[test]
    fn blocks_zgis_jobs_and_ui_mutation_tools_in_atomic_batch() {
        let jobs_err = parse_batch_request(&json!({
            "steps": [{"id": "s1", "tool": "zgis_jobs", "args": {"action": "publish"}}]
        }))
        .unwrap_err();
        assert!(jobs_err.contains("禁止嵌套调用"));

        for tool in [
            "set_layer_visibility",
            "set_layer_style",
            "rename_layer",
            "update_feature_attributes",
            "delete_features",
            "split_layer_to_memory",
        ] {
            // Default atomic=true must reject
            let err = parse_batch_request(&json!({
                "steps": [{"id": "s1", "tool": tool, "args": {}}]
            }))
            .unwrap_err();
            assert!(
                err.starts_with("BATCH_ATOMIC_UI_FORBIDDEN:"),
                "expected BATCH_ATOMIC_UI_FORBIDDEN for {tool}, got {err}"
            );
            // Non-atomic batch allows UI bridge mutation tools
            assert!(parse_batch_request(&json!({
                "atomic": false,
                "steps": [{"id": "s1", "tool": tool, "args": {}}]
            }))
            .is_ok());
        }
    }
}
