//! 按属性拆分批量导出引擎。
//!
//! 提供自包含的跨平台安全文件名消毒器，以及三阶段能力：
//! - L0 预检计划（零落盘冲突探测与预算校验）
//! - L2 内存拆分为多图层
//! - L3 原子批量目录导出（GeoJSON / CSV WKT / CSV XY / SHP ZIP）

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    fs,
    io::Write,
    path::{Component, Path, PathBuf},
};

pub const MAX_SPLIT_GROUPS: usize = 500;
pub const MAX_SPLIT_TOTAL_BYTES: usize = 256 * 1024 * 1024;
#[allow(dead_code)]
pub const DEFAULT_MAX_MEMORY_LAYERS: usize = 20;
pub const MAX_FILENAME_CHARS: usize = 80;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitExportFormat {
    Geojson,
    CsvWkt,
    CsvXy,
    ShpZip,
}

impl SplitExportFormat {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "geojson" => Ok(Self::Geojson),
            "csv_wkt" => Ok(Self::CsvWkt),
            "csv_xy" => Ok(Self::CsvXy),
            "shp_zip" => Ok(Self::ShpZip),
            _ => Err("不支持的导出格式，可选 geojson、csv_wkt、csv_xy 或 shp_zip".into()),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Geojson => "geojson",
            Self::CsvWkt => "csv_wkt",
            Self::CsvXy => "csv_xy",
            Self::ShpZip => "shp_zip",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Geojson => "geojson",
            Self::CsvWkt | Self::CsvXy => "csv",
            Self::ShpZip => "zip",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConflictPolicy {
    Abort,
    Skip,
    Overwrite,
}

impl ConflictPolicy {
    fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            None | Some("") | Some("abort") => Ok(Self::Abort),
            Some("skip") => Ok(Self::Skip),
            Some("overwrite") => Ok(Self::Overwrite),
            Some(_) => Err("不支持的 conflictPolicy，可选 abort、skip 或 overwrite".into()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitExportFilePlan {
    pub key: String,
    pub stem: String,
    pub file_name: String,
    pub path: String,
    pub feature_count: usize,
    pub exists: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitExportPlan {
    pub field: String,
    pub output_dir: String,
    pub format: String,
    pub total_groups: usize,
    pub total_features: usize,
    pub estimated_bytes: usize,
    pub conflicts: Vec<String>,
    pub files: Vec<SplitExportFilePlan>,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitMemoryLayer {
    pub name: String,
    pub key: String,
    pub features: Vec<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitExportOptions {
    pub field: String,
    pub output_dir: String,
    pub format: String,
    #[serde(default)]
    pub prefix: Option<String>,
    #[serde(default)]
    pub conflict_policy: Option<String>,
    #[serde(default)]
    pub crs: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitExportWrittenFile {
    pub key: String,
    pub file_name: String,
    pub path: String,
    pub feature_count: usize,
    pub bytes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitExportResult {
    pub output_dir: String,
    pub format: String,
    pub total_groups: usize,
    pub total_features: usize,
    pub written_files: Vec<SplitExportWrittenFile>,
    pub skipped_files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum GroupKey {
    Missing,
    Null,
    Empty,
    Value(String),
}

impl GroupKey {
    fn from_feature(feature: &Value, field: &str) -> Result<Self, String> {
        if feature.get("type").and_then(Value::as_str) != Some("Feature") {
            return Err("输入元素必须为 GeoJSON Feature".into());
        }
        let Some(props) = feature.get("properties") else {
            return Ok(Self::Missing);
        };
        if props.is_null() {
            return Ok(Self::Missing);
        }
        let Some(obj) = props.as_object() else {
            return Err("Feature 的 properties 必须为对象或 null".into());
        };
        let Some(val) = obj.get(field) else {
            return Ok(Self::Missing);
        };
        match val {
            Value::Null => Ok(Self::Null),
            Value::String(s) => {
                if s.trim().is_empty() {
                    Ok(Self::Empty)
                } else {
                    Ok(Self::Value(s.clone()))
                }
            }
            Value::Number(n) => Ok(Self::Value(n.to_string())),
            Value::Bool(b) => Ok(Self::Value(if *b { "true" } else { "false" }.to_string())),
            Value::Array(_) | Value::Object(_) => {
                let text =
                    serde_json::to_string(val).map_err(|e| format!("属性值序列化失败：{e}"))?;
                Ok(Self::Value(text))
            }
        }
    }

    fn key_label(&self) -> String {
        match self {
            Self::Missing => "_missing".to_string(),
            Self::Null => "_null".to_string(),
            Self::Empty => "_empty".to_string(),
            Self::Value(s) => s.clone(),
        }
    }

    fn base_stem(&self) -> String {
        match self {
            Self::Missing => "_missing".to_string(),
            Self::Null => "_null".to_string(),
            Self::Empty => "_empty".to_string(),
            Self::Value(s) => sanitize_filename_stem(s),
        }
    }
}

struct FeatureGroup<'a> {
    key: GroupKey,
    features: Vec<&'a Value>,
}

fn is_windows_reserved_name(stem: &str) -> bool {
    let base = stem
        .split('.')
        .next()
        .unwrap_or(stem)
        .trim_end_matches(|c: char| c.is_whitespace() || c == '.');
    let upper = base.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    if upper.len() == 4 && (upper.starts_with("COM") || upper.starts_with("LPT")) {
        return upper
            .as_bytes()
            .get(3)
            .is_some_and(|b| (b'1'..=b'9').contains(b));
    }
    false
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let truncated: String = text.chars().take(max_chars).collect();
    truncated
        .trim_matches(|c: char| c == '.' || c.is_whitespace())
        .to_string()
}

/// 跨平台安全文件名主干消毒器：清理非法字符/控制字符/路径穿越，规避 Windows 设备保留名并限长 80 字符。
pub fn sanitize_filename_stem(raw: &str) -> String {
    let mut cleaned: String = raw
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();

    while cleaned.contains("..") {
        cleaned = cleaned.replace("..", "_");
    }

    cleaned = cleaned
        .trim_matches(|c: char| c == '.' || c.is_whitespace())
        .to_string();

    if cleaned.is_empty() || cleaned.chars().all(|c| c == '_') {
        return "_empty".to_string();
    }

    cleaned = truncate_chars(&cleaned, MAX_FILENAME_CHARS);
    if cleaned.is_empty() || cleaned.chars().all(|c| c == '_') {
        return "_empty".to_string();
    }

    if is_windows_reserved_name(&cleaned) {
        let prefixed = format!("_{cleaned}");
        cleaned = truncate_chars(&prefixed, MAX_FILENAME_CHARS);
    }

    if cleaned.is_empty() {
        "_empty".to_string()
    } else {
        cleaned
    }
}

fn combine_prefix_and_stem(prefix: Option<&str>, base_stem: &str) -> String {
    let Some(raw_prefix) = prefix.map(str::trim).filter(|s| !s.is_empty()) else {
        return sanitize_filename_stem(base_stem);
    };
    let clean_prefix = sanitize_filename_stem(raw_prefix);
    let combined = format!("{clean_prefix}_{base_stem}");
    sanitize_filename_stem(&combined)
}

fn allocate_unique_stem(candidate: &str, used_lower: &mut HashSet<String>) -> String {
    let normalized = sanitize_filename_stem(candidate);
    let lower = normalized.to_lowercase();
    if used_lower.insert(lower) {
        return normalized;
    }

    let mut index = 2usize;
    loop {
        let suffix = format!("_{index}");
        let max_base = MAX_FILENAME_CHARS.saturating_sub(suffix.chars().count());
        let mut base = truncate_chars(&normalized, max_base);
        if base.is_empty() {
            base = "_item".to_string();
        }
        let mut next = format!("{base}{suffix}");
        if is_windows_reserved_name(&next) {
            let max_base_reserved = MAX_FILENAME_CHARS.saturating_sub(suffix.chars().count() + 1);
            let reserved_base = truncate_chars(&normalized, max_base_reserved);
            next = format!("_{reserved_base}{suffix}");
        }
        let next_lower = next.to_lowercase();
        if used_lower.insert(next_lower) {
            return next;
        }
        index += 1;
    }
}

fn validate_output_dir(output_dir: &Path) -> Result<(), String> {
    if output_dir.as_os_str().is_empty() {
        return Err("输出目录不能为空".into());
    }
    let raw = output_dir.to_string_lossy();
    if raw.contains('\0') {
        return Err("输出目录包含非法路径字符".into());
    }
    if raw.starts_with("\\\\") || raw.starts_with("//") {
        return Err("禁止导出至网络共享或设备路径".into());
    }
    for comp in output_dir.components() {
        match comp {
            Component::Prefix(prefix) => match prefix.kind() {
                std::path::Prefix::Disk(_) => {}
                _ => return Err("禁止导出至网络共享或设备路径".into()),
            },
            Component::Normal(seg) => {
                let seg_str = seg.to_string_lossy();
                if seg_str.contains(':') {
                    return Err("输出目录包含非法路径字符".into());
                }
                if seg_str.eq_ignore_ascii_case("_credentials") {
                    return Err("禁止导出至凭据目录".into());
                }
            }
            _ => {}
        }
    }

    // 沿目录链向上寻找最长已存在祖先并规范化，阻止通过符号链接或目录联接绕过 _credentials 限制。
    let mut ancestor = Some(output_dir);
    while let Some(cur) = ancestor {
        if cur.as_os_str().is_empty() {
            if output_dir.is_relative() {
                if let Ok(canonical) = fs::canonicalize(Path::new(".")) {
                    if canonical.components().any(|c| {
                        c.as_os_str()
                            .to_string_lossy()
                            .eq_ignore_ascii_case("_credentials")
                    }) {
                        return Err("禁止导出至凭据目录".into());
                    }
                }
            }
            break;
        }
        match cur.try_exists() {
            Ok(true) => {
                let canonical = fs::canonicalize(cur)
                    .map_err(|e| format!("解析输出目录真实路径失败：{e}"))?;
                if canonical.components().any(|c| {
                    c.as_os_str()
                        .to_string_lossy()
                        .eq_ignore_ascii_case("_credentials")
                }) {
                    return Err("禁止导出至凭据目录".into());
                }
                break;
            }
            Ok(false) => {
                ancestor = cur.parent();
            }
            Err(e) => {
                return Err(format!("检查输出目录状态失败：{e}"));
            }
        }
    }

    match output_dir.try_exists() {
        Ok(true) if !output_dir.is_dir() => {
            return Err("指定的输出路径已存在且不是目录".into());
        }
        Ok(_) => {}
        Err(e) => return Err(format!("检查输出目录状态失败：{e}")),
    }
    Ok(())
}

/// 严格校验目标文件路径必须直接位于 `output_dir` 下，杜绝任何路径穿越。
pub fn safe_output_path(output_dir: &Path, file_name: &str) -> Result<PathBuf, String> {
    if file_name.is_empty()
        || file_name.contains('\0')
        || file_name.contains('/')
        || file_name.contains('\\')
        || file_name.contains(':')
    {
        return Err(format!("非法输出文件名：{file_name}"));
    }
    let mut components = Path::new(file_name).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => {}
        _ => return Err(format!("检测到非法路径穿越文件名：{file_name}")),
    }

    let target = output_dir.join(file_name);
    if target.parent() != Some(output_dir) {
        return Err(format!("检测到路径越界，已拒绝写入：{file_name}"));
    }
    if target.file_name() != Some(OsStr::new(file_name)) {
        return Err(format!("输出文件名校验不一致：{file_name}"));
    }
    Ok(target)
}

fn bounded_json_bytes(value: &impl Serialize, limit: usize) -> Result<usize, String> {
    struct Counter {
        bytes: usize,
        limit: usize,
    }
    impl Write for Counter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if buf.len() > self.limit.saturating_sub(self.bytes) {
                return Err(std::io::Error::other("数据超过 256 MiB 上限"));
            }
            self.bytes += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter { bytes: 0, limit };
    serde_json::to_writer(&mut counter, value).map_err(|_| "拆分导出总数据量超过 256 MiB 上限")?;
    Ok(counter.bytes)
}

fn group_features<'a>(
    features: &'a [Value],
    field: &str,
    max_groups: usize,
) -> Result<(Vec<FeatureGroup<'a>>, usize), String> {
    if field.trim().is_empty() {
        return Err("拆分字段名不能为空".into());
    }
    if features.is_empty() {
        return Err("输入要素为空，无法拆分".into());
    }

    let mut total_bytes = 0usize;
    let mut group_index: HashMap<GroupKey, usize> = HashMap::new();
    let mut groups: Vec<FeatureGroup<'a>> = Vec::new();

    for feature in features {
        crate::analysis_runtime::checkpoint()?;
        let remaining = MAX_SPLIT_TOTAL_BYTES.saturating_sub(total_bytes);
        let size = bounded_json_bytes(feature, remaining)?;
        total_bytes = total_bytes
            .checked_add(size)
            .filter(|&sum| sum <= MAX_SPLIT_TOTAL_BYTES)
            .ok_or_else(|| "拆分导出总数据量超过 256 MiB 上限".to_string())?;

        let key = GroupKey::from_feature(feature, field)?;
        if let Some(&idx) = group_index.get(&key) {
            groups[idx].features.push(feature);
        } else {
            if groups.len() >= max_groups {
                return Err(format!("拆分分组数量超过上限 ({max_groups})"));
            }
            let idx = groups.len();
            group_index.insert(key.clone(), idx);
            groups.push(FeatureGroup {
                key,
                features: vec![feature],
            });
        }
    }

    Ok((groups, total_bytes))
}

fn format_coord_pair(coord: &Value) -> Result<(String, bool), String> {
    let arr = coord.as_array().ok_or("坐标必须为数组")?;
    if ![2, 3].contains(&arr.len()) {
        return Err("仅支持二维或三维 XYZ 坐标".into());
    }
    let x = arr[0]
        .as_f64()
        .filter(|v| v.is_finite())
        .ok_or("无效 X 坐标")?;
    let y = arr[1]
        .as_f64()
        .filter(|v| v.is_finite())
        .ok_or("无效 Y 坐标")?;
    if arr.len() == 3 {
        let z = arr[2]
            .as_f64()
            .filter(|v| v.is_finite())
            .ok_or("无效 Z 坐标")?;
        Ok((format!("{x} {y} {z}"), true))
    } else {
        Ok((format!("{x} {y}"), false))
    }
}

fn format_coord_seq(coords: &Value) -> Result<(String, bool), String> {
    let arr = coords.as_array().ok_or("坐标序列必须为数组")?;
    if arr.is_empty() {
        return Err("不支持空坐标序列".into());
    }
    let mut has_z = false;
    let mut parts = Vec::with_capacity(arr.len());
    for item in arr {
        let (text, z) = format_coord_pair(item)?;
        has_z |= z;
        parts.push(text);
    }
    Ok((parts.join(", "), has_z))
}

fn format_ring_list(rings: &Value) -> Result<(String, bool), String> {
    let arr = rings.as_array().ok_or("环集合必须为数组")?;
    if arr.is_empty() {
        return Err("不支持空多边形".into());
    }
    let mut has_z = false;
    let mut parts = Vec::with_capacity(arr.len());
    for ring in arr {
        let (seq, z) = format_coord_seq(ring)?;
        has_z |= z;
        parts.push(format!("({seq})"));
    }
    Ok((parts.join(", "), has_z))
}

fn geometry_to_wkt(geometry: &Value) -> Result<String, String> {
    if geometry.is_null() {
        return Ok(String::new());
    }
    let kind = geometry
        .get("type")
        .and_then(Value::as_str)
        .ok_or("无效几何：缺少 type")?;
    let coords = geometry
        .get("coordinates")
        .ok_or("无效几何：缺少 coordinates")?;

    match kind {
        "Point" => {
            let (pt, z) = format_coord_pair(coords)?;
            Ok(if z {
                format!("POINT Z ({pt})")
            } else {
                format!("POINT ({pt})")
            })
        }
        "MultiPoint" => {
            let arr = coords.as_array().ok_or("MultiPoint 坐标必须为数组")?;
            if arr.is_empty() {
                return Err("不支持空 MultiPoint".into());
            }
            let mut has_z = false;
            let mut parts = Vec::with_capacity(arr.len());
            for item in arr {
                let (pt, z) = format_coord_pair(item)?;
                has_z |= z;
                parts.push(format!("({pt})"));
            }
            Ok(if has_z {
                format!("MULTIPOINT Z ({})", parts.join(", "))
            } else {
                format!("MULTIPOINT ({})", parts.join(", "))
            })
        }
        "LineString" => {
            let (seq, z) = format_coord_seq(coords)?;
            Ok(if z {
                format!("LINESTRING Z ({seq})")
            } else {
                format!("LINESTRING ({seq})")
            })
        }
        "MultiLineString" => {
            let (list, z) = format_ring_list(coords)?;
            Ok(if z {
                format!("MULTILINESTRING Z ({list})")
            } else {
                format!("MULTILINESTRING ({list})")
            })
        }
        "Polygon" => {
            let (list, z) = format_ring_list(coords)?;
            Ok(if z {
                format!("POLYGON Z ({list})")
            } else {
                format!("POLYGON ({list})")
            })
        }
        "MultiPolygon" => {
            let arr = coords.as_array().ok_or("MultiPolygon 坐标必须为数组")?;
            if arr.is_empty() {
                return Err("不支持空 MultiPolygon".into());
            }
            let mut has_z = false;
            let mut parts = Vec::with_capacity(arr.len());
            for poly in arr {
                let (rings, z) = format_ring_list(poly)?;
                has_z |= z;
                parts.push(format!("({rings})"));
            }
            Ok(if has_z {
                format!("MULTIPOLYGON Z ({})", parts.join(", "))
            } else {
                format!("MULTIPOLYGON ({})", parts.join(", "))
            })
        }
        _ => Err(format!("暂不支持将 {kind} 导出为 WKT")),
    }
}

fn collect_property_columns(features: &[&Value]) -> Vec<String> {
    let mut columns = Vec::new();
    let mut seen = HashSet::new();
    for feature in features {
        if let Some(obj) = feature.get("properties").and_then(Value::as_object) {
            for key in obj.keys() {
                if seen.insert(key.clone()) {
                    columns.push(key.clone());
                }
            }
        }
    }
    columns
}

fn format_csv_property(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => if *b { "true" } else { "false" }.to_string(),
        Some(other) => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn pick_extra_column(existing: &[String], preferred: &str, fallback: &str) -> String {
    if !existing.iter().any(|c| c.eq_ignore_ascii_case(preferred)) {
        return preferred.to_string();
    }
    let mut candidate = fallback.to_string();
    let mut n = 2usize;
    while existing.iter().any(|c| c.eq_ignore_ascii_case(&candidate)) {
        candidate = format!("{fallback}_{n}");
        n += 1;
    }
    candidate
}

fn serialize_group_bytes(
    features: &[&Value],
    stem: &str,
    format: SplitExportFormat,
    crs: &str,
) -> Result<Vec<u8>, String> {
    match format {
        SplitExportFormat::Geojson => {
            let fc = json!({
                "type": "FeatureCollection",
                "features": features,
            });
            serde_json::to_vec(&fc).map_err(|e| format!("GeoJSON 序列化失败：{e}"))
        }
        SplitExportFormat::CsvWkt => {
            let prop_cols = collect_property_columns(features);
            let wkt_col = pick_extra_column(&prop_cols, "wkt", "_wkt");
            let mut writer = csv::Writer::from_writer(Vec::new());
            let mut headers = prop_cols.clone();
            headers.push(wkt_col);
            writer
                .write_record(&headers)
                .map_err(|e| format!("写入 CSV 表头失败：{e}"))?;

            for feature in features {
                crate::analysis_runtime::checkpoint()?;
                let props = feature.get("properties").and_then(Value::as_object);
                let mut row = Vec::with_capacity(headers.len());
                for col in &prop_cols {
                    row.push(format_csv_property(props.and_then(|m| m.get(col))));
                }
                let geom = feature.get("geometry").unwrap_or(&Value::Null);
                row.push(geometry_to_wkt(geom)?);
                writer
                    .write_record(&row)
                    .map_err(|e| format!("写入 CSV 数据行失败：{e}"))?;
            }
            writer
                .into_inner()
                .map_err(|e| format!("完成 CSV 缓冲失败：{e}"))
        }
        SplitExportFormat::CsvXy => {
            let prop_cols = collect_property_columns(features);
            let mut has_z = false;
            let mut coords_list: Vec<Option<(f64, f64, Option<f64>)>> =
                Vec::with_capacity(features.len());

            for feature in features {
                crate::analysis_runtime::checkpoint()?;
                let geom = feature.get("geometry").unwrap_or(&Value::Null);
                if geom.is_null() {
                    coords_list.push(None);
                    continue;
                }
                if geom.get("type").and_then(Value::as_str) != Some("Point") {
                    return Err(
                        "csv_xy 格式仅支持 Point 点要素或空几何，其他几何类型请改用 csv_wkt".into(),
                    );
                }
                let coords = geom
                    .get("coordinates")
                    .and_then(Value::as_array)
                    .ok_or("Point 几何缺少有效 coordinates")?;
                if ![2, 3].contains(&coords.len()) {
                    return Err("仅支持二维或三维 XYZ 点坐标".into());
                }
                let x = coords[0]
                    .as_f64()
                    .filter(|v| v.is_finite())
                    .ok_or("无效 X 坐标")?;
                let y = coords[1]
                    .as_f64()
                    .filter(|v| v.is_finite())
                    .ok_or("无效 Y 坐标")?;
                let z = if coords.len() == 3 {
                    has_z = true;
                    Some(
                        coords[2]
                            .as_f64()
                            .filter(|v| v.is_finite())
                            .ok_or("无效 Z 坐标")?,
                    )
                } else {
                    None
                };
                coords_list.push(Some((x, y, z)));
            }

            let x_col = pick_extra_column(&prop_cols, "x", "_geom_x");
            let y_col = pick_extra_column(&prop_cols, "y", "_geom_y");
            let z_col = has_z.then(|| pick_extra_column(&prop_cols, "z", "_geom_z"));

            let mut writer = csv::Writer::from_writer(Vec::new());
            let mut headers = prop_cols.clone();
            headers.push(x_col);
            headers.push(y_col);
            if let Some(zc) = &z_col {
                headers.push(zc.clone());
            }
            writer
                .write_record(&headers)
                .map_err(|e| format!("写入 CSV 表头失败：{e}"))?;

            for (feature, coord) in features.iter().zip(coords_list) {
                let props = feature.get("properties").and_then(Value::as_object);
                let mut row = Vec::with_capacity(headers.len());
                for col in &prop_cols {
                    row.push(format_csv_property(props.and_then(|m| m.get(col))));
                }
                match coord {
                    Some((x, y, z)) => {
                        row.push(x.to_string());
                        row.push(y.to_string());
                        if z_col.is_some() {
                            row.push(z.map(|v| v.to_string()).unwrap_or_default());
                        }
                    }
                    None => {
                        row.push(String::new());
                        row.push(String::new());
                        if z_col.is_some() {
                            row.push(String::new());
                        }
                    }
                }
                writer
                    .write_record(&row)
                    .map_err(|e| format!("写入 CSV 数据行失败：{e}"))?;
            }
            writer
                .into_inner()
                .map_err(|e| format!("完成 CSV 缓冲失败：{e}"))
        }
        SplitExportFormat::ShpZip => {
            let owned: Vec<Value> = features.iter().map(|f| (*f).clone()).collect();
            spatial_core::export::build_zip_crs(&owned, stem, crs)
        }
    }
}

fn write_atomic_split_file(
    output_dir: &Path,
    target: &Path,
    bytes: &[u8],
    allow_overwrite: bool,
) -> Result<(), String> {
    let temp_name = format!(".zgis-split-{}.tmp", uuid::Uuid::new_v4());
    let temp_path = safe_output_path(output_dir, &temp_name)?;
    let write_res = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
            .map_err(|e| format!("创建临时文件失败：{e}"))?;
        file.write_all(bytes)
            .map_err(|e| format!("写入临时文件失败：{e}"))?;
        file.sync_all()
            .map_err(|e| format!("同步临时文件落盘失败：{e}"))?;
        drop(file);

        if allow_overwrite {
            crate::replace_file(&temp_path, target)?;
        } else {
            crate::publish_new(&temp_path, target)?;
            #[cfg(not(windows))]
            let _ = fs::remove_file(&temp_path);
        }
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    write_res
}

/// L0 预检计划：零磁盘写入，返回分组清单、拟写路径与已存在冲突文件列表。
pub fn plan_split_export(
    features: &[Value],
    field: &str,
    output_dir: &Path,
    format: &str,
    prefix: Option<&str>,
) -> Result<SplitExportPlan, String> {
    validate_output_dir(output_dir)?;
    let fmt = SplitExportFormat::parse(format)?;
    let (groups, estimated_bytes) = group_features(features, field, MAX_SPLIT_GROUPS)?;

    let mut used_lower = HashSet::with_capacity(groups.len());
    let mut files = Vec::with_capacity(groups.len());
    let mut conflicts = Vec::new();

    for group in &groups {
        let combined = combine_prefix_and_stem(prefix, &group.key.base_stem());
        let stem = allocate_unique_stem(&combined, &mut used_lower);
        let file_name = format!("{stem}.{}", fmt.extension());
        let target = safe_output_path(output_dir, &file_name)?;
        let exists = target
            .try_exists()
            .map_err(|e| format!("检查目标文件状态失败：{e}"))?;
        if exists {
            conflicts.push(file_name.clone());
        }
        files.push(SplitExportFilePlan {
            key: group.key.key_label(),
            stem,
            file_name,
            path: target.to_string_lossy().into_owned(),
            feature_count: group.features.len(),
            exists,
        });
    }

    Ok(SplitExportPlan {
        field: field.to_string(),
        output_dir: output_dir.to_string_lossy().into_owned(),
        format: fmt.as_str().to_string(),
        total_groups: groups.len(),
        total_features: features.len(),
        estimated_bytes,
        conflicts,
        files,
    })
}

/// L2 内存拆分为多图层（默认上限 20 个分组图层，避免前端内存爆炸）。
#[allow(dead_code)]
pub fn split_to_memory_layers(
    features: &[Value],
    field: &str,
    max_layers: Option<usize>,
) -> Result<Vec<SplitMemoryLayer>, String> {
    let limit = max_layers.unwrap_or(DEFAULT_MAX_MEMORY_LAYERS);
    if limit == 0 {
        return Err("maxLayers 必须大于 0".into());
    }
    let effective_limit = limit.min(MAX_SPLIT_GROUPS);
    let (groups, _) = group_features(features, field, effective_limit).map_err(|err| {
        if err.contains("拆分分组数量超过上限") {
            format!("拆分分组数量超过内存图层上限 ({effective_limit})，请改用目录批量导出")
        } else {
            err
        }
    })?;

    let mut used_lower = HashSet::with_capacity(groups.len());
    let mut layers = Vec::with_capacity(groups.len());
    for group in groups {
        let name = allocate_unique_stem(&group.key.base_stem(), &mut used_lower);
        layers.push(SplitMemoryLayer {
            name,
            key: group.key.key_label(),
            features: group.features.into_iter().cloned().collect(),
        });
    }
    Ok(layers)
}

/// L3 原子批量目录导出：默认 `conflictPolicy=abort` 发现任意冲突零写入；逐文件临时文件 sync 后原子重命名。
pub fn execute_split_export(
    features: &[Value],
    options: &SplitExportOptions,
) -> Result<SplitExportResult, String> {
    let output_dir = Path::new(&options.output_dir);
    validate_output_dir(output_dir)?;
    let fmt = SplitExportFormat::parse(&options.format)?;
    let policy = ConflictPolicy::parse(options.conflict_policy.as_deref())?;
    let crs = options
        .crs
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("EPSG:4326");

    let (groups, _) = group_features(features, &options.field, MAX_SPLIT_GROUPS)?;

    struct PlannedWrite<'a> {
        key: String,
        stem: String,
        file_name: String,
        target: PathBuf,
        exists: bool,
        features: Vec<&'a Value>,
    }

    let mut used_lower = HashSet::with_capacity(groups.len());
    let mut planned = Vec::with_capacity(groups.len());
    let mut conflicts = Vec::new();

    for group in groups {
        let combined = combine_prefix_and_stem(options.prefix.as_deref(), &group.key.base_stem());
        let stem = allocate_unique_stem(&combined, &mut used_lower);
        let file_name = format!("{stem}.{}", fmt.extension());
        let target = safe_output_path(output_dir, &file_name)?;
        let exists = target
            .try_exists()
            .map_err(|e| format!("检查目标文件状态失败：{e}"))?;
        if exists {
            conflicts.push(file_name.clone());
        }
        planned.push(PlannedWrite {
            key: group.key.key_label(),
            stem,
            file_name,
            target,
            exists,
            features: group.features,
        });
    }

    if policy == ConflictPolicy::Abort && !conflicts.is_empty() {
        return Err(format!(
            "目标目录已存在 {} 个同名文件（{}），已中止整批导出且未写入任何文件",
            conflicts.len(),
            conflicts.join(", ")
        ));
    }

    // 在触碰磁盘前先完整序列化并校验全部待写文件，确保总输出不超过 256 MiB 且无格式错误。
    let mut payloads: Vec<(PlannedWrite<'_>, Vec<u8>)> = Vec::new();
    let mut skipped_files = Vec::new();
    let mut total_output_bytes = 0usize;

    for item in planned {
        if item.exists && policy == ConflictPolicy::Skip {
            skipped_files.push(item.file_name);
            continue;
        }
        let bytes = serialize_group_bytes(&item.features, &item.stem, fmt, crs)
            .map_err(|e| format!("准备导出文件「{}」失败：{e}", item.file_name))?;
        total_output_bytes = total_output_bytes
            .checked_add(bytes.len())
            .filter(|&sum| sum <= MAX_SPLIT_TOTAL_BYTES)
            .ok_or_else(|| "拆分导出输出总大小超过 256 MiB 上限".to_string())?;
        payloads.push((item, bytes));
    }

    if !payloads.is_empty() && !output_dir.exists() {
        fs::create_dir_all(output_dir).map_err(|e| format!("创建输出目录失败：{e}"))?;
    }

    let allow_overwrite = policy == ConflictPolicy::Overwrite;
    let mut written_files = Vec::with_capacity(payloads.len());

    for (item, bytes) in payloads {
        crate::analysis_runtime::checkpoint()?;
        if let Err(err) = write_atomic_split_file(output_dir, &item.target, &bytes, allow_overwrite)
        {
            let committed_names: Vec<&str> = written_files
                .iter()
                .map(|f: &SplitExportWrittenFile| f.file_name.as_str())
                .collect();
            return Err(format!(
                "写入文件「{}」失败：{err}；未完成临时文件已清理（此前已落盘 {} 个文件：[{}]）",
                item.file_name,
                written_files.len(),
                committed_names.join(", ")
            ));
        }
        written_files.push(SplitExportWrittenFile {
            key: item.key,
            file_name: item.file_name,
            path: item.target.to_string_lossy().into_owned(),
            feature_count: item.features.len(),
            bytes: bytes.len(),
        });
    }

    Ok(SplitExportResult {
        output_dir: output_dir.to_string_lossy().into_owned(),
        format: fmt.as_str().to_string(),
        total_groups: written_files.len() + skipped_files.len(),
        total_features: features.len(),
        written_files,
        skipped_files,
    })
}

#[tauri::command]
pub async fn gis_plan_split_export(
    features: Vec<Value>,
    field: String,
    output_dir: String,
    format: String,
    prefix: Option<String>,
) -> Result<SplitExportPlan, String> {
    tauri::async_runtime::spawn_blocking(move || {
        plan_split_export(
            &features,
            &field,
            Path::new(&output_dir),
            &format,
            prefix.as_deref(),
        )
    })
    .await
    .map_err(|e| format!("拆分预检任务异常：{e}"))?
}

#[tauri::command]
pub async fn gis_execute_split_export(
    features: Vec<Value>,
    options: SplitExportOptions,
) -> Result<SplitExportResult, String> {
    tauri::async_runtime::spawn_blocking(move || execute_split_export(&features, &options))
        .await
        .map_err(|e| format!("拆分导出任务异常：{e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn pt_feature(lon: f64, lat: f64, props: Value) -> Value {
        json!({
            "type": "Feature",
            "geometry": { "type": "Point", "coordinates": [lon, lat] },
            "properties": props,
        })
    }

    #[test]
    fn sanitizes_special_chars_windows_reserved_names_and_truncates() {
        assert_eq!(
            sanitize_filename_stem("a/b\\c:d*e?f\"g<h>i|j"),
            "a_b_c_d_e_f_g_h_i_j"
        );
        assert_eq!(sanitize_filename_stem("../secret/file"), "__secret_file");
        assert_eq!(sanitize_filename_stem(".."), "_empty");
        assert_eq!(sanitize_filename_stem("  .foo.  "), "foo");
        assert_eq!(sanitize_filename_stem("CON"), "_CON");
        assert_eq!(sanitize_filename_stem("CON .txt"), "_CON .txt");
        assert_eq!(sanitize_filename_stem("CONIN$"), "_CONIN$");
        assert_eq!(sanitize_filename_stem("CONOUT$.csv"), "_CONOUT$.csv");
        assert_eq!(sanitize_filename_stem("NUL."), "_NUL");
        assert_eq!(sanitize_filename_stem("___"), "_empty");
        assert_eq!(sanitize_filename_stem("nul"), "_nul");
        assert_eq!(sanitize_filename_stem("COM1"), "_COM1");
        assert_eq!(sanitize_filename_stem("lpt9.backup"), "_lpt9.backup");
        assert_eq!(sanitize_filename_stem("CON1"), "CON1");

        let long_name = "中".repeat(120);
        assert_eq!(
            sanitize_filename_stem(&long_name).chars().count(),
            MAX_FILENAME_CHARS
        );
    }

    #[test]
    fn deduplicates_case_insensitive_and_guards_path_traversal() {
        let dir = tempfile::tempdir().unwrap();
        assert!(safe_output_path(dir.path(), "../evil.geojson").is_err());
        assert!(safe_output_path(dir.path(), "sub/file.geojson").is_err());
        assert!(safe_output_path(dir.path(), "sub\\file.geojson").is_err());
        assert!(safe_output_path(dir.path(), "..").is_err());
        assert!(safe_output_path(dir.path(), "ok.geojson").is_ok());

        let features = vec![
            pt_feature(116.4, 39.9, json!({ "grp": "A" })),
            pt_feature(116.5, 39.9, json!({ "grp": "a" })),
            pt_feature(116.6, 39.9, json!({ "grp": "../outside" })),
            pt_feature(116.7, 39.9, json!({ "grp": "CON" })),
            pt_feature(116.8, 39.9, json!({ "grp": Value::Null })),
            pt_feature(116.9, 39.9, json!({ "grp": "" })),
            pt_feature(117.0, 39.9, json!({ "other": 1 })),
        ];

        let plan = plan_split_export(&features, "grp", dir.path(), "geojson", None).unwrap();
        assert_eq!(plan.total_groups, 7);
        let names: Vec<&str> = plan.files.iter().map(|f| f.file_name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "A.geojson",
                "a_2.geojson",
                "__outside.geojson",
                "_CON.geojson",
                "_null.geojson",
                "_empty.geojson",
                "_missing.geojson",
            ]
        );
        for file in &plan.files {
            assert_eq!(Path::new(&file.path).parent(), Some(dir.path()));
        }
        // L0 预检绝不写磁盘
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn abort_policy_writes_zero_files_when_any_conflict_exists() {
        let dir = tempfile::tempdir().unwrap();
        let existing = dir.path().join("east.geojson");
        fs::write(&existing, b"keep-original").unwrap();

        let features = vec![
            pt_feature(116.4, 39.9, json!({ "region": "north" })),
            pt_feature(121.4, 31.2, json!({ "region": "east" })),
        ];

        let plan = plan_split_export(&features, "region", dir.path(), "geojson", None).unwrap();
        assert_eq!(plan.conflicts, vec!["east.geojson"]);

        let err = execute_split_export(
            &features,
            &SplitExportOptions {
                field: "region".into(),
                output_dir: dir.path().to_string_lossy().into_owned(),
                format: "geojson".into(),
                prefix: None,
                conflict_policy: None, // 默认 abort
                crs: None,
            },
        )
        .unwrap_err();
        assert!(err.contains("east.geojson"), "unexpected error: {err}");
        // north.geojson 不得被写入，east.geojson 必须保持原内容
        assert!(!dir.path().join("north.geojson").exists());
        assert_eq!(fs::read(&existing).unwrap(), b"keep-original");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn memory_split_enforces_layer_limit_and_returns_groups() {
        let features = vec![
            pt_feature(116.4, 39.9, json!({ "city": "北京" })),
            pt_feature(116.5, 39.9, json!({ "city": "北京" })),
            pt_feature(121.4, 31.2, json!({ "city": "上海" })),
        ];
        let layers = split_to_memory_layers(&features, "city", None).unwrap();
        assert_eq!(layers.len(), 2);
        assert_eq!(layers[0].name, "北京");
        assert_eq!(layers[0].features.len(), 2);
        assert_eq!(layers[1].name, "上海");
        assert_eq!(layers[1].features.len(), 1);

        assert!(split_to_memory_layers(&features, "city", Some(1)).is_err());
    }

    #[test]
    fn batch_exports_geojson_csv_wkt_csv_xy_and_shp_zip() {
        let features = vec![
            pt_feature(
                116.4,
                39.9,
                json!({ "grp": "north", "name": "北京", "val": 10 }),
            ),
            pt_feature(
                117.2,
                39.1,
                json!({ "grp": "north", "name": "天津", "val": 20 }),
            ),
            pt_feature(
                121.4,
                31.2,
                json!({ "grp": "east", "name": "上海", "val": 30 }),
            ),
        ];

        // 1. GeoJSON 批量导出
        let dir_geo = tempfile::tempdir().unwrap();
        let res_geo = execute_split_export(
            &features,
            &SplitExportOptions {
                field: "grp".into(),
                output_dir: dir_geo.path().to_string_lossy().into_owned(),
                format: "geojson".into(),
                prefix: Some("out".into()),
                conflict_policy: Some("abort".into()),
                crs: None,
            },
        )
        .unwrap();
        assert_eq!(res_geo.written_files.len(), 2);
        let north_fc: Value =
            serde_json::from_slice(&fs::read(dir_geo.path().join("out_north.geojson")).unwrap())
                .unwrap();
        assert_eq!(north_fc["type"], "FeatureCollection");
        assert_eq!(north_fc["features"].as_array().unwrap().len(), 2);
        assert_eq!(fs::read_dir(dir_geo.path()).unwrap().count(), 2);

        // 2. CSV WKT 批量导出
        let dir_wkt = tempfile::tempdir().unwrap();
        let res_wkt = execute_split_export(
            &features,
            &SplitExportOptions {
                field: "grp".into(),
                output_dir: dir_wkt.path().to_string_lossy().into_owned(),
                format: "csv_wkt".into(),
                prefix: None,
                conflict_policy: Some("abort".into()),
                crs: None,
            },
        )
        .unwrap();
        assert_eq!(res_wkt.written_files.len(), 2);
        let csv_text = fs::read_to_string(dir_wkt.path().join("east.csv")).unwrap();
        assert!(csv_text.contains("POINT (121.4 31.2)"), "csv: {csv_text}");
        assert!(csv_text.contains("上海"), "csv: {csv_text}");

        // 3. CSV XY 批量导出
        let dir_xy = tempfile::tempdir().unwrap();
        let res_xy = execute_split_export(
            &features,
            &SplitExportOptions {
                field: "grp".into(),
                output_dir: dir_xy.path().to_string_lossy().into_owned(),
                format: "csv_xy".into(),
                prefix: None,
                conflict_policy: Some("abort".into()),
                crs: None,
            },
        )
        .unwrap();
        assert_eq!(res_xy.written_files.len(), 2);
        let xy_text = fs::read_to_string(dir_xy.path().join("east.csv")).unwrap();
        assert!(
            xy_text.contains("121.4") && xy_text.contains("31.2"),
            "xy: {xy_text}"
        );

        // 非点几何拒绝 csv_xy 导出（零落盘）
        let dir_bad_xy = tempfile::tempdir().unwrap();
        let line_feature = json!({
            "type": "Feature",
            "geometry": { "type": "LineString", "coordinates": [[116.0, 39.0], [116.5, 39.5]] },
            "properties": { "grp": "road" },
        });
        assert!(execute_split_export(
            &[line_feature],
            &SplitExportOptions {
                field: "grp".into(),
                output_dir: dir_bad_xy.path().to_string_lossy().into_owned(),
                format: "csv_xy".into(),
                prefix: None,
                conflict_policy: Some("abort".into()),
                crs: None,
            },
        )
        .is_err());
        assert_eq!(fs::read_dir(dir_bad_xy.path()).unwrap().count(), 0);

        // 4. SHP ZIP 批量导出（验证 5 个 SHP 配套组件完整落盘）
        let dir_shp = tempfile::tempdir().unwrap();
        let res_shp = execute_split_export(
            &features,
            &SplitExportOptions {
                field: "grp".into(),
                output_dir: dir_shp.path().to_string_lossy().into_owned(),
                format: "shp_zip".into(),
                prefix: None,
                conflict_policy: Some("abort".into()),
                crs: Some("EPSG:4326".into()),
            },
        )
        .unwrap();
        assert_eq!(res_shp.written_files.len(), 2);
        let zip_bytes = fs::read(dir_shp.path().join("north.zip")).unwrap();
        let mut archive = zip::ZipArchive::new(Cursor::new(zip_bytes)).unwrap();
        assert_eq!(archive.len(), 5);
        for ext in ["shp", "shx", "dbf", "prj", "cpg"] {
            assert!(
                archive.by_name(&format!("north.{ext}")).is_ok(),
                "missing north.{ext}"
            );
        }
    }

    #[test]
    fn rejects_unc_device_ads_and_credentials_junction_paths() {
        let dir = tempfile::tempdir().unwrap();
        assert!(validate_output_dir(Path::new(r"\\server\share\out"))
            .unwrap_err()
            .contains("网络共享或设备路径"));
        assert!(validate_output_dir(Path::new("//server/share/out"))
            .unwrap_err()
            .contains("网络共享或设备路径"));
        assert!(validate_output_dir(Path::new(r"\\.\PhysicalDrive0"))
            .unwrap_err()
            .contains("网络共享或设备路径"));
        assert!(validate_output_dir(Path::new(r"\\?\C:\temp"))
            .unwrap_err()
            .contains("网络共享或设备路径"));
        let ads_path = dir.path().join("export:hidden_stream");
        assert!(validate_output_dir(&ads_path)
            .unwrap_err()
            .contains("非法路径字符"));

        // 通过目录联接/符号链接指向 _credentials 时，即使指向尚未创建的子目录也必须拦截
        let creds_dir = dir.path().join("_credentials");
        fs::create_dir(&creds_dir).unwrap();
        let link_dir = dir.path().join("innocent_alias");
        #[cfg(windows)]
        let linked = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link_dir)
            .arg(&creds_dir)
            .output()
            .is_ok_and(|o| o.status.success());
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&creds_dir, &link_dir).is_ok();
        if linked {
            assert!(validate_output_dir(&link_dir)
                .unwrap_err()
                .contains("凭据目录"));
            assert!(validate_output_dir(&link_dir.join("nested").join("leaf"))
                .unwrap_err()
                .contains("凭据目录"));
        }
    }

    #[test]
    fn abort_atomic_publish_never_overwrites_concurrently_created_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("raced.geojson");
        fs::write(&target, b"concurrent-winner").unwrap();

        let err = write_atomic_split_file(dir.path(), &target, b"late-writer", false).unwrap_err();
        assert!(err.contains("已存在"), "unexpected error: {err}");
        assert_eq!(fs::read(&target).unwrap(), b"concurrent-winner");
        // 未完成临时文件必须已清理，目录中仅保留并发创建的目标文件
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
