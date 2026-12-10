//! 按属性分组与跨平台安全文件名消毒；纯 Rust、WASM 兼容。
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub const DEFAULT_MAX_FILENAME_CHARS: usize = 80;
pub const MAX_SPLIT_GROUPS: usize = 1000;
const MAX_KEY_BYTES: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SplitGroup {
    pub key_display: String,
    pub sanitized_name: String,
    pub feature_indices: Vec<usize>,
}

fn is_windows_reserved_device_name(stem: &str) -> bool {
    let base = stem
        .split('.')
        .next()
        .unwrap_or(stem)
        .trim_end_matches(|c: char| c.is_whitespace() || c == '.');
    let upper = base.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "CONIN$"
            | "CONOUT$"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

/// 将任意属性值消毒为跨平台（Windows/macOS/Linux）安全的文件名主干（不含扩展名）。
pub fn sanitize_split_filename(raw: &str, max_chars: usize) -> String {
    let limit = if max_chars == 0 {
        DEFAULT_MAX_FILENAME_CHARS
    } else {
        max_chars
    };

    // 1. 替换非法字符、控制字符与路径分隔符
    let mut cleaned = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_control()
            || matches!(
                ch,
                '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'
            )
        {
            cleaned.push('_');
        } else {
            cleaned.push(ch);
        }
    }

    // 2. 先去除首尾点号与空白，避免纯点号被 `..` 替换成孤立下划线
    let mut result = cleaned
        .trim_matches(|c: char| c.is_whitespace() || c == '.')
        .to_owned();

    // 3. 彻底消除路径穿越序列 `..`，再清理首尾点号与空白
    while result.contains("..") {
        result = result.replace("..", "_");
    }
    result = result
        .trim_matches(|c: char| c.is_whitespace() || c == '.')
        .to_owned();

    // 4. 截断至 max_chars 并再次清理尾部点与空白
    if result.chars().count() > limit {
        result = truncate_chars(&result, limit);
        result = result
            .trim_end_matches(|c: char| c.is_whitespace() || c == '.')
            .to_owned();
    }

    // 5. 空结果或全下划线回退 `_empty`
    if result.is_empty() || result.chars().all(|c| c == '_') {
        return truncate_chars("_empty", limit);
    }

    // 6. 拦截 Windows 保留设备名（忽略大小写及首点之后的扩展名）
    if is_windows_reserved_device_name(&result) {
        let mut prefixed = String::with_capacity(result.len() + 1);
        prefixed.push('_');
        prefixed.push_str(&result);
        result = if prefixed.chars().count() > limit {
            truncate_chars(&prefixed, limit)
                .trim_end_matches(|c: char| c.is_whitespace() || c == '.')
                .to_owned()
        } else {
            prefixed
        };
        if result.is_empty() || result.chars().all(|c| c == '_') {
            return truncate_chars("_empty", limit);
        }
    }

    result
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum StrictGroupKey {
    Missing,
    Null,
    Bool(bool),
    Number(String),
    Text(String),
}

fn deduplicate_filename(base: &str, used_lower: &mut HashSet<String>, max_chars: usize) -> String {
    let limit = if max_chars == 0 {
        DEFAULT_MAX_FILENAME_CHARS
    } else {
        max_chars
    };
    let lower = base.to_lowercase();
    if used_lower.insert(lower) {
        return base.to_owned();
    }
    let mut seq = 2usize;
    loop {
        let suffix = format!("_{seq}");
        let suffix_chars = suffix.chars().count();
        let prefix_budget = limit.saturating_sub(suffix_chars).max(1);
        let prefix = truncate_chars(base, prefix_budget)
            .trim_end_matches(|c: char| c.is_whitespace() || c == '.')
            .to_owned();
        let mut candidate = if prefix.is_empty() {
            format!("_empty{suffix}")
        } else {
            format!("{prefix}{suffix}")
        };
        if is_windows_reserved_device_name(&candidate) {
            let reserved_budget = limit.saturating_sub(suffix_chars + 1).max(1);
            let reserved_prefix = truncate_chars(base, reserved_budget)
                .trim_end_matches(|c: char| c.is_whitespace() || c == '.')
                .to_owned();
            candidate = format!("_{reserved_prefix}{suffix}");
        }
        let cand_lower = candidate.to_lowercase();
        if used_lower.insert(cand_lower) {
            return candidate;
        }
        seq += 1;
    }
}

/// 按单个属性字段严格类型分组，生成跨平台安全且大小写不敏感去重的分组清单。
pub fn group_features_by_attribute(
    features: &[Value],
    field: &str,
    max_groups: usize,
) -> Result<Vec<SplitGroup>, String> {
    if field.is_empty() || field.chars().count() > 256 {
        return Err("拆分字段长度必须为 1 至 256".into());
    }
    if max_groups == 0 || max_groups > MAX_SPLIT_GROUPS {
        return Err("拆分分组上限必须为 1 至 1000".into());
    }

    let mut groups: Vec<(String, String, Vec<usize>)> = Vec::new();
    let mut index_map: HashMap<StrictGroupKey, usize> = HashMap::new();

    for (idx, feature) in features.iter().enumerate() {
        crate::checkpoint()?;
        let val = feature
            .get("properties")
            .and_then(Value::as_object)
            .and_then(|p| p.get(field));
        let (key, display, base_name) = match val {
            None => (
                StrictGroupKey::Missing,
                "_missing".to_owned(),
                "_missing".to_owned(),
            ),
            Some(Value::Null) => (
                StrictGroupKey::Null,
                "_null".to_owned(),
                "_null".to_owned(),
            ),
            Some(Value::Bool(b)) => {
                let s = if *b { "true" } else { "false" }.to_owned();
                (StrictGroupKey::Bool(*b), s.clone(), s)
            }
            Some(Value::String(s)) => {
                if s.len() > MAX_KEY_BYTES {
                    return Err("分组值超过4096字节".into());
                }
                if s.is_empty() {
                    (
                        StrictGroupKey::Text(String::new()),
                        "_empty".to_owned(),
                        "_empty".to_owned(),
                    )
                } else {
                    (
                        StrictGroupKey::Text(s.clone()),
                        s.clone(),
                        sanitize_split_filename(s, DEFAULT_MAX_FILENAME_CHARS),
                    )
                }
            }
            Some(v @ Value::Number(_)) => {
                let text = v.to_string();
                if text.len() > MAX_KEY_BYTES {
                    return Err("分组值超过4096字节".into());
                }
                let norm = crate::attributes::number_key(v)?;
                let safe = sanitize_split_filename(&text, DEFAULT_MAX_FILENAME_CHARS);
                (StrictGroupKey::Number(norm), text, safe)
            }
            Some(Value::Array(_) | Value::Object(_)) => {
                return Err("分组字段只支持标量或空值".into());
            }
        };

        if let Some(&group_idx) = index_map.get(&key) {
            groups[group_idx].2.push(idx);
        } else {
            if groups.len() >= max_groups {
                return Err(format!("属性拆分分组超过上限 {max_groups}"));
            }
            let group_idx = groups.len();
            index_map.insert(key, group_idx);
            groups.push((display, base_name, vec![idx]));
        }
    }

    let mut used_lower = HashSet::with_capacity(groups.len());
    let mut out = Vec::with_capacity(groups.len());
    for (key_display, base_name, feature_indices) in groups {
        crate::checkpoint()?;
        let sanitized_name =
            deduplicate_filename(&base_name, &mut used_lower, DEFAULT_MAX_FILENAME_CHARS);
        out.push(SplitGroup {
            key_display,
            sanitized_name,
            feature_indices,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sanitizes_illegal_chars_traversal_reserved_names_and_length() {
        assert_eq!(sanitize_split_filename("武汉市/洪山区", 80), "武汉市_洪山区");
        assert_eq!(sanitize_split_filename("a<b>c:d\"e\\f|g?h*i", 80), "a_b_c_d_e_f_g_h_i");
        assert!(!sanitize_split_filename("../../etc/passwd", 80).contains(".."));
        assert!(!sanitize_split_filename("../../etc/passwd", 80).contains('/'));
        assert_eq!(sanitize_split_filename("CON", 80), "_CON");
        assert_eq!(sanitize_split_filename("con.txt", 80), "_con.txt");
        assert_eq!(sanitize_split_filename("CON .txt", 80), "_CON .txt");
        assert_eq!(sanitize_split_filename("CONIN$", 80), "_CONIN$");
        assert_eq!(sanitize_split_filename("CONOUT$.geojson", 80), "_CONOUT$.geojson");
        assert_eq!(sanitize_split_filename("NUL.", 80), "_NUL");
        assert_eq!(sanitize_split_filename("NUL.geojson", 80), "_NUL.geojson");
        assert_eq!(sanitize_split_filename("com1", 80), "_com1");
        assert_eq!(sanitize_split_filename("LPT9", 80), "_LPT9");
        assert_eq!(sanitize_split_filename("   ...  ", 80), "_empty");
        assert_eq!(sanitize_split_filename("___", 80), "_empty");
        assert_eq!(sanitize_split_filename("///", 80), "_empty");
        assert_eq!(sanitize_split_filename("", 80), "_empty");
        assert_eq!(sanitize_split_filename("hello\x00world\n", 80), "hello_world_");
        let long = "区".repeat(120);
        assert_eq!(sanitize_split_filename(&long, 80).chars().count(), 80);
    }

    #[test]
    fn groups_strict_types_and_deduplicates_case_insensitively() {
        let features = vec![
            json!({"type":"Feature","geometry":{"type":"Point","coordinates":[0,0]},"properties":{"k":"Alpha"}}),
            json!({"type":"Feature","geometry":{"type":"Point","coordinates":[0,0]},"properties":{"k":"alpha"}}),
            json!({"type":"Feature","geometry":{"type":"Point","coordinates":[0,0]},"properties":{"k":1}}),
            json!({"type":"Feature","geometry":{"type":"Point","coordinates":[0,0]},"properties":{"k":1.0}}),
            json!({"type":"Feature","geometry":{"type":"Point","coordinates":[0,0]},"properties":{"k":"1"}}),
            json!({"type":"Feature","geometry":{"type":"Point","coordinates":[0,0]},"properties":{"k":null}}),
            json!({"type":"Feature","geometry":{"type":"Point","coordinates":[0,0]},"properties":{"k":""}}),
            json!({"type":"Feature","geometry":{"type":"Point","coordinates":[0,0]},"properties":{}}),
        ];
        let groups = group_features_by_attribute(&features, "k", 50).unwrap();
        assert_eq!(groups.len(), 7);
        assert_eq!(groups[0].sanitized_name, "Alpha");
        assert_eq!(groups[0].feature_indices, vec![0]);
        assert_eq!(groups[1].sanitized_name, "alpha_2");
        assert_eq!(groups[1].feature_indices, vec![1]);
        assert_eq!(groups[2].sanitized_name, "1");
        assert_eq!(groups[2].feature_indices, vec![2, 3]);
        assert_eq!(groups[3].sanitized_name, "1_2");
        assert_eq!(groups[3].feature_indices, vec![4]);
        assert_eq!(groups[4].key_display, "_null");
        assert_eq!(groups[4].sanitized_name, "_null");
        assert_eq!(groups[5].key_display, "_empty");
        assert_eq!(groups[5].sanitized_name, "_empty");
        assert_eq!(groups[6].key_display, "_missing");
        assert_eq!(groups[6].sanitized_name, "_missing");
    }

    #[test]
    fn deduplicates_unicode_case_collisions() {
        let features = vec![
            json!({"type":"Feature","geometry":{"type":"Point","coordinates":[0,0]},"properties":{"k":"Ä"}}),
            json!({"type":"Feature","geometry":{"type":"Point","coordinates":[0,0]},"properties":{"k":"ä"}}),
        ];
        let groups = group_features_by_attribute(&features, "k", 50).unwrap();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].sanitized_name, "Ä");
        assert_eq!(groups[1].sanitized_name, "ä_2");
        assert_ne!(
            groups[0].sanitized_name.to_lowercase(),
            groups[1].sanitized_name.to_lowercase()
        );
    }

    #[test]
    fn rejects_excess_groups() {
        let features: Vec<Value> = (0..5)
            .map(|i| json!({"type":"Feature","geometry":{"type":"Point","coordinates":[0,0]},"properties":{"k":i}}))
            .collect();
        assert!(group_features_by_attribute(&features, "k", 4).is_err());
    }
}
