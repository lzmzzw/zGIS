//! 纯 Rust Excel (`.xlsx`/`.xls`/`.ods`) 坐标表与纯属性表直读模块。
//!
//! 提供安全体积与 ZIP 炸弹校验、语义保真单元格解析、WKT/XY/纯属性表三模式加载
//! 与 WGS84 工作坐标转换（支持可选外部 PROJ 重投影钩子）。

use calamine::{open_workbook_auto_from_rs, Data, ExcelDateTime, Range, Reader, Sheets};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Number, Value};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{Cursor, Read},
    path::Path,
};

const MAX_EXCEL_FILE_BYTES: u64 = 100 * 1024 * 1024;
const MAX_ZIP_UNCOMPRESSED_BYTES: u64 = 200 * 1024 * 1024;
const MAX_ZIP_ENTRIES: usize = 10_000;
const MAX_SHEET_ROWS: usize = 100_000;
const MAX_SHEET_CELLS: usize = 2_000_000;
const MAX_SHEET_COLS: usize = 256;
const MAX_CELL_TEXT_BYTES: usize = 64 * 1024;
const MAX_FEATURE_COORDINATES: usize = 1_000_000;
const MAX_TOTAL_COORDINATES: usize = 2_000_000;
const MAX_SAFE_JS_INT: i64 = 9_007_199_254_740_991;
const PREVIEW_SAMPLE_ROWS: usize = 20;

const WKT_HEADER_CANDIDATES: &[&str] = &["wkt", "geom", "geometry", "the_geom"];
const X_HEADER_CANDIDATES: &[&str] = &["lon", "lng", "longitude", "x", "经度"];
const Y_HEADER_CANDIDATES: &[&str] = &["lat", "latitude", "y", "纬度"];

pub type ReprojectHook = fn(&[Value], &str, &str) -> Result<Vec<Value>, String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExcelGeometryMode {
    Auto,
    Wkt,
    Xy,
    None,
}

impl ExcelGeometryMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Wkt => "wkt",
            Self::Xy => "xy",
            Self::None => "none",
        }
    }

    fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "wkt" => Ok(Self::Wkt),
            "xy" => Ok(Self::Xy),
            "none" => Ok(Self::None),
            _ => Err("不支持的 geometryMode，可选 auto、wkt、xy 或 none".into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExcelSheetInfo {
    pub name: String,
    pub rows: usize,
    pub cols: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExcelPreview {
    pub sheets: Vec<ExcelSheetInfo>,
    pub active_sheet: String,
    pub columns: Vec<String>,
    pub sample_rows: Vec<Value>,
    pub detected_mode: String,
    pub detected_wkt_field: Option<String>,
    pub detected_x_field: Option<String>,
    pub detected_y_field: Option<String>,
    pub total_rows: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExcelLoadResult {
    pub sheet: String,
    pub features: Vec<Value>,
    pub source_crs: String,
    pub working_crs: String,
    pub geometry_mode: String,
    pub fields: Vec<String>,
}

#[derive(Default)]
struct CoordinateBudget {
    total: usize,
}

impl CoordinateBudget {
    fn add(&mut self, geometry: &Value) -> Result<(), String> {
        fn count_coords(v: &Value, count: &mut usize) -> Result<(), String> {
            crate::analysis_runtime::checkpoint()?;
            if let Some(arr) = v.as_array() {
                if arr.first().is_some_and(Value::is_number) {
                    *count += 1;
                    if *count > MAX_FEATURE_COORDINATES {
                        return Err("单要素坐标超过 1000000 预算".into());
                    }
                } else {
                    for child in arr {
                        count_coords(child, count)?;
                    }
                }
            }
            Ok(())
        }

        if geometry.is_null() {
            return Ok(());
        }
        let mut count = 0;
        count_coords(&geometry["coordinates"], &mut count)?;
        self.total += count;
        if self.total > MAX_TOTAL_COORDINATES {
            return Err("累计坐标超过 2000000 预算".into());
        }
        Ok(())
    }
}

struct DetectedColumns {
    mode: ExcelGeometryMode,
    wkt_index: Option<usize>,
    x_index: Option<usize>,
    y_index: Option<usize>,
}

fn read_checked_excel_bytes(path: &Path) -> Result<(Vec<u8>, bool), String> {
    let canonical = fs::canonicalize(path).map_err(|_| "Excel 文件不存在或不可访问".to_string())?;
    if !canonical.is_file() {
        return Err("仅支持读取 Excel 文件，不支持目录".into());
    }
    if canonical.components().any(|c| {
        c.as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case("_credentials")
    }) {
        return Err("不能读取凭据目录中的文件".into());
    }
    let ext = canonical
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(ext.as_str(), "xlsx" | "xls" | "ods" | "xlsm" | "xlsb") {
        return Err("仅支持 .xlsx、.xls、.ods 电子表格文件".into());
    }

    let mut file = fs::File::open(&canonical).map_err(|e| format!("无法打开 Excel 文件：{e}"))?;
    let metadata = file
        .metadata()
        .map_err(|_| "无法读取 Excel 文件元数据".to_string())?;
    if !metadata.is_file() || metadata.len() > MAX_EXCEL_FILE_BYTES {
        return Err("Excel 文件大小不能超过 100 MiB".into());
    }

    let mut bytes = Vec::with_capacity((metadata.len() as usize).min(1024 * 1024));
    let mut chunk = [0u8; 64 * 1024];
    loop {
        crate::analysis_runtime::checkpoint()?;
        let n = file
            .read(&mut chunk)
            .map_err(|e| format!("读取 Excel 文件失败：{e}"))?;
        if n == 0 {
            break;
        }
        if bytes.len() as u64 + n as u64 > MAX_EXCEL_FILE_BYTES {
            return Err("Excel 文件大小不能超过 100 MiB".into());
        }
        bytes.extend_from_slice(&chunk[..n]);
    }

    let is_zip_container = matches!(ext.as_str(), "xlsx" | "ods" | "xlsm" | "xlsb")
        || bytes.starts_with(b"PK\x03\x04");
    Ok((bytes, is_zip_container))
}

type ExactIntMap = HashMap<(u32, u32), String>;

struct OpenedWorkbook {
    sheets: Sheets<Cursor<Vec<u8>>>,
    exact_large_ints: HashMap<String, ExactIntMap>,
}

fn validate_dims_budget(sheet_name: &str, rows: usize, cols: usize) -> Result<(usize, usize), String> {
    if rows > MAX_SHEET_ROWS {
        return Err(format!(
            "工作表「{sheet_name}」行数 ({rows}) 超过上限 {MAX_SHEET_ROWS}"
        ));
    }
    if cols > MAX_SHEET_COLS {
        return Err(format!(
            "工作表「{sheet_name}」列数 ({cols}) 超过上限 {MAX_SHEET_COLS}"
        ));
    }
    let total_cells = rows
        .checked_mul(cols)
        .ok_or_else(|| format!("工作表「{sheet_name}」单元格总数溢出"))?;
    if total_cells > MAX_SHEET_CELLS {
        return Err(format!(
            "工作表「{sheet_name}」单元格总数 ({total_cells}) 超过上限 {MAX_SHEET_CELLS}"
        ));
    }
    Ok((rows, cols))
}

fn parse_a1_ref(raw: &str) -> Option<(u32, u32)> {
    let bytes = raw.trim().as_bytes();
    let mut i = 0usize;
    if bytes.get(i) == Some(&b'$') {
        i += 1;
    }
    let col_start = i;
    let mut col_1based: u64 = 0;
    while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
        let digit = (bytes[i].to_ascii_uppercase() - b'A') as u64 + 1;
        col_1based = col_1based.checked_mul(26)?.checked_add(digit)?;
        i += 1;
    }
    if i == col_start {
        return None;
    }
    if bytes.get(i) == Some(&b'$') {
        i += 1;
    }
    let row_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == row_start || i != bytes.len() {
        return None;
    }
    let row_1based: u64 = std::str::from_utf8(&bytes[row_start..i]).ok()?.parse().ok()?;
    if col_1based == 0 || row_1based == 0 {
        return None;
    }
    let row_0 = u32::try_from(row_1based - 1).ok()?;
    let col_0 = u32::try_from(col_1based - 1).ok()?;
    Some((row_0, col_0))
}

fn parse_exact_large_integer(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (negative, rest) = if let Some(s) = trimmed.strip_prefix('-') {
        (true, s)
    } else if let Some(s) = trimmed.strip_prefix('+') {
        (false, s)
    } else {
        (false, trimmed)
    };
    if rest.len() < 16 || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let digits = rest.trim_start_matches('0');
    if digits.len() < 16 {
        return None;
    }
    if digits.len() == 16 {
        let val = digits.parse::<u64>().ok()?;
        if val <= MAX_SAFE_JS_INT as u64 {
            return None;
        }
    }
    Some(if negative {
        format!("-{digits}")
    } else {
        digits.to_string()
    })
}

fn xml_unescape(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp + 1..];
        let Some(semi) = rest.find(';') else {
            out.push('&');
            break;
        };
        let entity = &rest[..semi];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                if let Some(ch) = u32::from_str_radix(&entity[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
                {
                    out.push(ch);
                } else {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            _ if entity.starts_with('#') => {
                if let Some(ch) = entity[1..].parse::<u32>().ok().and_then(char::from_u32) {
                    out.push(ch);
                } else {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            _ => {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
        }
        rest = &rest[semi + 1..];
    }
    out.push_str(rest);
    out
}

fn xml_local_name(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(_, local)| local)
}

fn xml_find_attr<'a>(attrs: &'a str, target_local: &str) -> Option<&'a str> {
    let bytes = attrs.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        if i == name_start {
            i += 1;
            continue;
        }
        let attr_name = &attrs[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let quote = bytes[i];
        if quote != b'"' && quote != b'\'' {
            continue;
        }
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let val = &attrs[val_start..i];
        i += 1;
        if xml_local_name(attr_name) == target_local {
            return Some(val);
        }
    }
    None
}

enum XmlTagKind {
    Open,
    Close,
    Empty,
}

fn scan_xml_tags(
    xml: &str,
    mut on_tag: impl FnMut(XmlTagKind, &str, &str, usize, usize) -> Result<(), String>,
) -> Result<(), String> {
    let bytes = xml.as_bytes();
    let mut i = 0usize;
    let mut tag_count = 0usize;
    while i < bytes.len() {
        let Some(rel_lt) = xml[i..].find('<') else {
            break;
        };
        let tag_start = i + rel_lt;
        let rest = &xml[tag_start..];
        if rest.starts_with("<!--") {
            if let Some(end) = rest.find("-->") {
                i = tag_start + end + 3;
                continue;
            }
            break;
        }
        if rest.starts_with("<![CDATA[") {
            if let Some(end) = rest.find("]]>") {
                i = tag_start + end + 3;
                continue;
            }
            break;
        }
        if rest.starts_with("<?") {
            if let Some(end) = rest.find("?>") {
                i = tag_start + end + 2;
                continue;
            }
            break;
        }
        if rest.starts_with("<!") {
            if let Some(end) = rest.find('>') {
                i = tag_start + end + 1;
                continue;
            }
            break;
        }

        // 查找闭合 `>`，跳过引号内属性值
        let mut j = tag_start + 1;
        let mut quote: Option<u8> = None;
        while j < bytes.len() {
            let b = bytes[j];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b == b'>' {
                break;
            }
            j += 1;
        }
        if j >= bytes.len() {
            break;
        }
        let tag_end = j + 1;
        i = tag_end;

        tag_count += 1;
        if tag_count & 0x0FFF == 0 {
            crate::analysis_runtime::checkpoint()?;
        }

        let inner = xml[tag_start + 1..j].trim();
        if inner.is_empty() {
            continue;
        }
        let (kind, body) = if let Some(s) = inner.strip_prefix('/') {
            (XmlTagKind::Close, s.trim())
        } else if let Some(s) = inner.strip_suffix('/') {
            (XmlTagKind::Empty, s.trim())
        } else {
            (XmlTagKind::Open, inner)
        };
        let split_at = body
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(body.len());
        let name = xml_local_name(&body[..split_at]);
        let attrs = &body[split_at..];
        on_tag(kind, name, attrs, tag_start, tag_end)?;
    }
    Ok(())
}

fn normalize_xlsx_target(raw_target: &str) -> String {
    let cleaned = raw_target.trim().replace('\\', "/");
    let combined = if let Some(abs) = cleaned.strip_prefix('/') {
        abs.to_string()
    } else if cleaned.starts_with("xl/") {
        cleaned
    } else {
        format!("xl/{cleaned}")
    };
    let mut parts: Vec<&str> = Vec::new();
    for seg in combined.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn scan_xlsx_worksheet_xml(sheet_label: &str, xml: &str) -> Result<ExactIntMap, String> {
    let mut min_row: Option<u32> = None;
    let mut max_row: Option<u32> = None;
    let mut min_col: Option<u32> = None;
    let mut max_col: Option<u32> = None;
    let mut cur_row: Option<u32> = None;
    let mut next_col: u32 = 0;
    let mut in_numeric_cell: Option<(u32, u32)> = None;
    let mut in_value_tag = false;
    let mut value_start = 0usize;
    let mut exact_ints = ExactIntMap::new();

    scan_xml_tags(xml, |kind, name, attrs, tag_start, tag_end| {
        match (kind, name) {
            (XmlTagKind::Open | XmlTagKind::Empty, "dimension") => {
                if let Some(dim_ref) = xml_find_attr(attrs, "ref") {
                    let (start_s, end_s) = dim_ref
                        .split_once(':')
                        .unwrap_or((dim_ref, dim_ref));
                    if let (Some((sr, sc)), Some((er, ec))) =
                        (parse_a1_ref(start_s), parse_a1_ref(end_s))
                    {
                        let r0 = sr.min(er) as usize;
                        let r1 = sr.max(er) as usize;
                        let c0 = sc.min(ec) as usize;
                        let c1 = sc.max(ec) as usize;
                        validate_dims_budget(sheet_label, r1 - r0 + 1, c1 - c0 + 1)?;
                        validate_dims_budget(sheet_label, r1 + 1, c1 + 1)?;
                    }
                }
            }
            (XmlTagKind::Open | XmlTagKind::Empty, "row") => {
                cur_row = xml_find_attr(attrs, "r")
                    .and_then(|v| v.trim().parse::<u32>().ok())
                    .filter(|&r| r >= 1)
                    .map(|r| r - 1)
                    .or_else(|| Some(cur_row.map_or(0, |r| r.saturating_add(1))));
                next_col = 0;
            }
            (kind @ (XmlTagKind::Open | XmlTagKind::Empty), "c") => {
                let (r, c) = if let Some(cell_ref) = xml_find_attr(attrs, "r") {
                    if let Some((rr, cc)) = parse_a1_ref(cell_ref) {
                        next_col = cc.saturating_add(1);
                        (rr, cc)
                    } else {
                        let rr = cur_row.unwrap_or(0);
                        let cc = next_col;
                        next_col = next_col.saturating_add(1);
                        (rr, cc)
                    }
                } else {
                    let rr = cur_row.unwrap_or(0);
                    let cc = next_col;
                    next_col = next_col.saturating_add(1);
                    (rr, cc)
                };

                if r as usize >= MAX_SHEET_ROWS {
                    return Err(format!(
                        "工作表「{sheet_label}」行数 ({}) 超过上限 {MAX_SHEET_ROWS}",
                        r as usize + 1
                    ));
                }
                if c as usize >= MAX_SHEET_COLS {
                    return Err(format!(
                        "工作表「{sheet_label}」列数 ({}) 超过上限 {MAX_SHEET_COLS}",
                        c as usize + 1
                    ));
                }
                min_row = Some(min_row.map_or(r, |v| v.min(r)));
                max_row = Some(max_row.map_or(r, |v| v.max(r)));
                min_col = Some(min_col.map_or(c, |v| v.min(c)));
                max_col = Some(max_col.map_or(c, |v| v.max(c)));
                let span_rows = (max_row.unwrap() - min_row.unwrap()) as usize + 1;
                let span_cols = (max_col.unwrap() - min_col.unwrap()) as usize + 1;
                validate_dims_budget(sheet_label, span_rows, span_cols)?;

                if matches!(kind, XmlTagKind::Open) {
                    let cell_type = xml_find_attr(attrs, "t");
                    if cell_type.is_none() || cell_type == Some("n") {
                        in_numeric_cell = Some((r, c));
                    } else {
                        in_numeric_cell = None;
                    }
                    in_value_tag = false;
                } else {
                    in_numeric_cell = None;
                    in_value_tag = false;
                }
            }
            (XmlTagKind::Close, "c") => {
                in_numeric_cell = None;
                in_value_tag = false;
            }
            (XmlTagKind::Open, "v") if in_numeric_cell.is_some() => {
                in_value_tag = true;
                value_start = tag_end;
            }
            (XmlTagKind::Close, "v") if in_value_tag => {
                if let Some(coord) = in_numeric_cell {
                    let raw_val = &xml[value_start..tag_start];
                    if let Some(exact) = parse_exact_large_integer(raw_val) {
                        exact_ints.insert(coord, exact);
                    }
                }
                in_value_tag = false;
            }
            _ => {}
        }
        Ok(())
    })?;

    Ok(exact_ints)
}

fn read_zip_entry_string(
    archive: &mut zip::ZipArchive<Cursor<&[u8]>>,
    entry_name: &str,
) -> Result<Option<String>, String> {
    let mut entry = match archive.by_name(entry_name) {
        Ok(e) => e,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(e) => return Err(format!("读取电子表格 ZIP 条目失败：{e}")),
    };
    let mut text = String::new();
    entry
        .read_to_string(&mut text)
        .map_err(|e| format!("读取电子表格 XML 内容失败：{e}"))?;
    Ok(Some(text))
}

/// Single-pass ZIP bomb validation + `.xlsx`/`.xlsm` dimension preflight & >53-bit integer extraction.
/// Opens and inflates each ZIP entry at most once (except rare custom worksheet targets outside `xl/worksheets/`).
fn validate_and_preflight_zip(
    bytes: &[u8],
    max_uncompressed: u64,
) -> Result<HashMap<String, ExactIntMap>, String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|_| "电子表格 ZIP 容器损坏或格式无效".to_string())?;
    if archive.len() > MAX_ZIP_ENTRIES {
        return Err(format!(
            "电子表格 ZIP 条目数超过安全上限 ({MAX_ZIP_ENTRIES})"
        ));
    }

    let mut declared_total = 0u64;
    let mut actual_total = 0u64;
    let mut buf = [0u8; 64 * 1024];
    let mut lower_to_entry: HashMap<String, String> = HashMap::with_capacity(archive.len());
    let mut workbook_xml: Option<String> = None;
    let mut rels_xml: Option<String> = None;
    let mut scanned_worksheets: HashMap<String, ExactIntMap> = HashMap::new();

    for index in 0..archive.len() {
        crate::analysis_runtime::checkpoint()?;
        let mut entry = archive
            .by_index(index)
            .map_err(|e| format!("读取电子表格 ZIP 条目失败：{e}"))?;
        if entry.enclosed_name().is_none() {
            return Err("电子表格 ZIP 包含越界路径，已拒绝读取".into());
        }
        declared_total = declared_total
            .checked_add(entry.size())
            .ok_or_else(|| "电子表格解压体积超过 200 MiB 安全上限".to_string())?;
        if declared_total > max_uncompressed {
            return Err("电子表格解压体积超过 200 MiB 安全上限".into());
        }

        let raw_name = entry.name().to_string();
        let normalized = raw_name
            .replace('\\', "/")
            .trim_start_matches('/')
            .to_ascii_lowercase();
        let is_wb = normalized == "xl/workbook.xml";
        let is_rels = normalized == "xl/_rels/workbook.xml.rels";
        let is_ws = normalized.starts_with("xl/worksheets/") && normalized.ends_with(".xml");
        let capture = is_wb || is_rels || is_ws;
        let mut captured = if capture {
            Vec::with_capacity((entry.size() as usize).min(1024 * 1024))
        } else {
            Vec::new()
        };

        loop {
            crate::analysis_runtime::checkpoint()?;
            let n = entry
                .read(&mut buf)
                .map_err(|e| format!("校验电子表格 ZIP 解压流失败：{e}"))?;
            if n == 0 {
                break;
            }
            actual_total = actual_total
                .checked_add(n as u64)
                .ok_or_else(|| "电子表格解压体积超过 200 MiB 安全上限".to_string())?;
            if actual_total > max_uncompressed {
                return Err("电子表格解压体积超过 200 MiB 安全上限".into());
            }
            if capture {
                captured.extend_from_slice(&buf[..n]);
            }
        }

        if is_wb {
            workbook_xml = Some(
                String::from_utf8(captured)
                    .map_err(|e| format!("读取电子表格 XML 内容失败：{e}"))?,
            );
        } else if is_rels {
            rels_xml = Some(
                String::from_utf8(captured)
                    .map_err(|e| format!("读取电子表格 XML 内容失败：{e}"))?,
            );
        } else if is_ws {
            let xml = String::from_utf8(captured)
                .map_err(|e| format!("读取电子表格 XML 内容失败：{e}"))?;
            let ints = scan_xlsx_worksheet_xml(&raw_name, &xml)?;
            scanned_worksheets.insert(normalized.clone(), ints);
        }
        lower_to_entry.insert(normalized, raw_name);
    }

    let mut sheet_entries: Vec<(String, String)> = Vec::new();
    if let (Some(wb_xml), Some(rels_xml)) = (workbook_xml.as_deref(), rels_xml.as_deref()) {
        let mut rel_targets: HashMap<String, String> = HashMap::new();
        scan_xml_tags(rels_xml, |kind, name, attrs, _, _| {
            if matches!(kind, XmlTagKind::Open | XmlTagKind::Empty) && name == "Relationship" {
                if let (Some(id), Some(target)) =
                    (xml_find_attr(attrs, "Id"), xml_find_attr(attrs, "Target"))
                {
                    rel_targets.insert(id.to_string(), normalize_xlsx_target(target));
                }
            }
            Ok(())
        })?;

        scan_xml_tags(wb_xml, |kind, name, attrs, _, _| {
            if matches!(kind, XmlTagKind::Open | XmlTagKind::Empty) && name == "sheet" {
                if let (Some(sheet_name), Some(rel_id)) =
                    (xml_find_attr(attrs, "name"), xml_find_attr(attrs, "id"))
                {
                    if let Some(target) = rel_targets.get(rel_id) {
                        sheet_entries.push((xml_unescape(sheet_name), target.to_ascii_lowercase()));
                    }
                }
            }
            Ok(())
        })?;
    }

    let mut exact_large_ints: HashMap<String, ExactIntMap> = HashMap::new();
    for (sheet_name, target_lower) in sheet_entries {
        if let Some(ints) = scanned_worksheets.get(&target_lower) {
            if !ints.is_empty() {
                exact_large_ints.insert(sheet_name, ints.clone());
            }
        } else if let Some(actual_entry) = lower_to_entry.get(&target_lower) {
            // Rare fallback for custom worksheet paths outside `xl/worksheets/`.
            crate::analysis_runtime::checkpoint()?;
            if let Some(xml) = read_zip_entry_string(&mut archive, actual_entry)? {
                let ints = scan_xlsx_worksheet_xml(&sheet_name, &xml)?;
                if !ints.is_empty() {
                    exact_large_ints.insert(sheet_name, ints);
                }
            }
        }
    }

    Ok(exact_large_ints)
}

fn open_workbook(path: &Path) -> Result<OpenedWorkbook, String> {
    let (bytes, is_zip_container) = read_checked_excel_bytes(path)?;
    let exact_large_ints = if is_zip_container {
        validate_and_preflight_zip(&bytes, MAX_ZIP_UNCOMPRESSED_BYTES)?
    } else {
        HashMap::new()
    };
    let sheets = open_workbook_auto_from_rs(Cursor::new(bytes))
        .map_err(|e| format!("无法解析电子表格文件：{e}"))?;
    Ok(OpenedWorkbook {
        sheets,
        exact_large_ints,
    })
}

fn validate_range_budget(sheet_name: &str, range: &Range<Data>) -> Result<(usize, usize), String> {
    let (rows, cols) = range.get_size();
    validate_dims_budget(sheet_name, rows, cols)
}

fn col_index_to_letter(mut col: usize) -> String {
    let mut letters = Vec::new();
    loop {
        letters.push((b'A' + (col % 26) as u8) as char);
        if col < 26 {
            break;
        }
        col = col / 26 - 1;
    }
    letters.into_iter().rev().collect()
}

fn format_excel_datetime(dt: &ExcelDateTime) -> String {
    if dt.is_duration() {
        let total_ms = (dt.as_f64() * 86_400_000.0).round();
        let sign = if total_ms < 0.0 { "-" } else { "" };
        let abs_ms = total_ms.abs() as u64;
        let hours = abs_ms / 3_600_000;
        let minutes = (abs_ms % 3_600_000) / 60_000;
        let seconds = (abs_ms % 60_000) / 1_000;
        let millis = abs_ms % 1_000;
        if millis > 0 {
            format!("{sign}PT{hours}H{minutes}M{seconds}.{millis:03}S")
        } else {
            format!("{sign}PT{hours}H{minutes}M{seconds}S")
        }
    } else {
        let (year, month, day, hour, minute, second, milli) = dt.to_ymd_hms_milli();
        if hour == 0 && minute == 0 && second == 0 && milli == 0 {
            format!("{year:04}-{month:02}-{day:02}")
        } else if milli == 0 {
            format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}")
        } else {
            format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{milli:03}")
        }
    }
}

fn cell_to_json(
    cell: &Data,
    sheet: &str,
    row_1based: usize,
    col_name: &str,
    exact_large_int: Option<&str>,
) -> Result<Value, String> {
    match cell {
        Data::Int(i) => {
            if let Some(exact) = exact_large_int {
                return Ok(Value::String(exact.to_string()));
            }
            if i.unsigned_abs() <= MAX_SAFE_JS_INT as u64 {
                Ok(Value::from(*i))
            } else {
                Ok(Value::String(i.to_string()))
            }
        }
        Data::Float(f) => {
            if !f.is_finite() {
                return Err(format!(
                    "工作表「{sheet}」第 {row_1based} 行「{col_name}」列包含非有限数值"
                ));
            }
            if let Some(exact) = exact_large_int {
                return Ok(Value::String(exact.to_string()));
            }
            if f.fract() == 0.0 && f.abs() > MAX_SAFE_JS_INT as f64 {
                let text = if *f >= i128::MIN as f64 && *f <= i128::MAX as f64 {
                    format!("{f:.0}")
                } else {
                    f.to_string()
                };
                return Ok(Value::String(text));
            }
            Number::from_f64(*f).map(Value::Number).ok_or_else(|| {
                format!("工作表「{sheet}」第 {row_1based} 行「{col_name}」列数值无法表示为 JSON")
            })
        }
        Data::String(s) => {
            if s.len() > MAX_CELL_TEXT_BYTES {
                return Err(format!(
                    "工作表「{sheet}」第 {row_1based} 行「{col_name}」列文本超过 64 KiB 上限"
                ));
            }
            Ok(Value::String(s.clone()))
        }
        Data::Bool(b) => Ok(Value::Bool(*b)),
        Data::DateTime(dt) => Ok(Value::String(format_excel_datetime(dt))),
        Data::DateTimeIso(s) | Data::DurationIso(s) => {
            if s.len() > MAX_CELL_TEXT_BYTES {
                return Err(format!(
                    "工作表「{sheet}」第 {row_1based} 行「{col_name}」列时间文本超过 64 KiB 上限"
                ));
            }
            Ok(Value::String(s.clone()))
        }
        Data::Empty => Ok(Value::Null),
        Data::Error(e) => Err(format!(
            "工作表「{sheet}」第 {row_1based} 行「{col_name}」列包含公式错误：{e}"
        )),
    }
}

fn extract_headers(
    header_cells: &[Data],
    sheet_name: &str,
    header_row_1based: usize,
) -> Result<Vec<String>, String> {
    let mut columns = Vec::with_capacity(header_cells.len());
    let mut seen = HashSet::new();

    for (idx, cell) in header_cells.iter().enumerate() {
        let col_letter = col_index_to_letter(idx);
        let raw = match cell {
            Data::Empty => String::new(),
            Data::String(s) => {
                if s.len() > MAX_CELL_TEXT_BYTES {
                    return Err(format!(
                        "工作表「{sheet_name}」第 {header_row_1based} 行 {col_letter} 列表头文本超过 64 KiB 上限"
                    ));
                }
                s.trim().to_string()
            }
            Data::Int(i) => i.to_string(),
            Data::Float(f) => {
                if !f.is_finite() {
                    return Err(format!(
                        "工作表「{sheet_name}」第 {header_row_1based} 行 {col_letter} 列表头包含非有限数值"
                    ));
                }
                if f.fract() == 0.0 && f.abs() <= MAX_SAFE_JS_INT as f64 {
                    format!("{f:.0}")
                } else {
                    f.to_string()
                }
            }
            Data::Bool(b) => b.to_string(),
            Data::DateTime(dt) => format_excel_datetime(dt),
            Data::DateTimeIso(s) | Data::DurationIso(s) => s.trim().to_string(),
            Data::Error(e) => {
                return Err(format!(
                    "工作表「{sheet_name}」第 {header_row_1based} 行 {col_letter} 列表头包含公式错误：{e}"
                ));
            }
        };

        let base = if raw.is_empty() {
            format!("col_{}", idx + 1)
        } else {
            raw
        };

        let mut unique = base.clone();
        let mut suffix = 2usize;
        while !seen.insert(unique.clone()) {
            unique = format!("{base}_{suffix}");
            suffix += 1;
        }
        columns.push(unique);
    }

    Ok(columns)
}

fn find_header_index(columns: &[String], candidates: &[&str]) -> Option<usize> {
    columns.iter().position(|col| {
        let normalized = col.trim().to_lowercase();
        candidates.iter().any(|cand| normalized == *cand)
    })
}

fn detect_geometry_columns(columns: &[String]) -> DetectedColumns {
    let wkt_index = find_header_index(columns, WKT_HEADER_CANDIDATES);
    let x_index = find_header_index(columns, X_HEADER_CANDIDATES);
    let y_index = find_header_index(columns, Y_HEADER_CANDIDATES);

    let mode = if wkt_index.is_some() {
        ExcelGeometryMode::Wkt
    } else if x_index.is_some() && y_index.is_some() && x_index != y_index {
        ExcelGeometryMode::Xy
    } else {
        ExcelGeometryMode::None
    };

    DetectedColumns {
        mode,
        wkt_index,
        x_index,
        y_index,
    }
}

fn is_empty_row(row: &[Data]) -> bool {
    row.iter().all(|cell| matches!(cell, Data::Empty))
}

fn wkt_to_geojson(g: &wkt::Wkt<f64>) -> Result<Value, String> {
    fn coord(c: &wkt::types::Coord<f64>) -> Result<Value, String> {
        if c.m.is_some() {
            return Err("不支持 WKT M/ZM 坐标".into());
        }
        if !c.x.is_finite() || !c.y.is_finite() {
            return Err("WKT 坐标包含非有限数值".into());
        }
        if let Some(z) = c.z {
            if !z.is_finite() {
                return Err("WKT 高程坐标包含非有限数值".into());
            }
            Ok(json!([c.x, c.y, z]))
        } else {
            Ok(json!([c.x, c.y]))
        }
    }

    fn point(p: &wkt::types::Point<f64>) -> Result<Value, String> {
        coord(p.coord().ok_or("不支持空 WKT 点")?)
    }

    fn line(l: &wkt::types::LineString<f64>) -> Result<Value, String> {
        Ok(Value::Array(
            l.coords()
                .iter()
                .map(coord)
                .collect::<Result<Vec<_>, _>>()?,
        ))
    }

    fn polygon(p: &wkt::types::Polygon<f64>) -> Result<Value, String> {
        Ok(Value::Array(
            p.rings().iter().map(line).collect::<Result<Vec<_>, _>>()?,
        ))
    }

    let (kind, coordinates) = match g {
        wkt::Wkt::Point(p) => ("Point", point(p)?),
        wkt::Wkt::LineString(l) => ("LineString", line(l)?),
        wkt::Wkt::Polygon(p) => ("Polygon", polygon(p)?),
        wkt::Wkt::MultiPoint(p) => (
            "MultiPoint",
            Value::Array(
                p.points()
                    .iter()
                    .map(point)
                    .collect::<Result<Vec<_>, _>>()?,
            ),
        ),
        wkt::Wkt::MultiLineString(l) => (
            "MultiLineString",
            Value::Array(
                l.line_strings()
                    .iter()
                    .map(line)
                    .collect::<Result<Vec<_>, _>>()?,
            ),
        ),
        wkt::Wkt::MultiPolygon(p) => (
            "MultiPolygon",
            Value::Array(
                p.polygons()
                    .iter()
                    .map(polygon)
                    .collect::<Result<Vec<_>, _>>()?,
            ),
        ),
        _ => return Err("暂不支持 WKT GeometryCollection".into()),
    };
    Ok(json!({ "type": kind, "coordinates": coordinates }))
}

fn cell_to_coord(
    cell: &Data,
    sheet: &str,
    row_1based: usize,
    col_name: &str,
) -> Result<Option<f64>, String> {
    match cell {
        Data::Empty => Ok(None),
        Data::Float(f) => {
            if f.is_finite() {
                Ok(Some(*f))
            } else {
                Err(format!(
                    "工作表「{sheet}」第 {row_1based} 行「{col_name}」列坐标为非有限数值"
                ))
            }
        }
        Data::Int(i) => Ok(Some(*i as f64)),
        Data::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            let parsed = trimmed.parse::<f64>().map_err(|_| {
                format!("工作表「{sheet}」第 {row_1based} 行「{col_name}」列无法解析为坐标数值：{trimmed}")
            })?;
            if !parsed.is_finite() {
                return Err(format!(
                    "工作表「{sheet}」第 {row_1based} 行「{col_name}」列坐标为非有限数值"
                ));
            }
            Ok(Some(parsed))
        }
        Data::Error(e) => Err(format!(
            "工作表「{sheet}」第 {row_1based} 行「{col_name}」列包含公式错误：{e}"
        )),
        _ => Err(format!(
            "工作表「{sheet}」第 {row_1based} 行「{col_name}」列坐标类型无效"
        )),
    }
}

fn transform_epsg_3857_to_wgs84(features: &mut [Value]) -> Result<(), String> {
    fn walk(v: &mut Value) -> Result<(), String> {
        crate::analysis_runtime::checkpoint()?;
        let arr = v.as_array_mut().ok_or("坐标必须为数组")?;
        if arr.first().is_some_and(Value::is_number) {
            if ![2, 3].contains(&arr.len()) {
                return Err("仅支持二维或带高程 XYZ 坐标，不支持 M/ZM".into());
            }
            if arr
                .iter()
                .any(|item| !item.as_f64().is_some_and(f64::is_finite))
            {
                return Err("坐标分量必须为有限数值".into());
            }
            let x = arr[0].as_f64().ok_or("无效 X 坐标")?;
            let y = arr[1].as_f64().ok_or("无效 Y 坐标")?;
            arr[0] = json!(x / 6378137.0 * 180.0 / std::f64::consts::PI);
            arr[1] = json!(
                (2.0 * (y / 6378137.0).exp().atan() - std::f64::consts::FRAC_PI_2) * 180.0
                    / std::f64::consts::PI
            );
        } else {
            for child in arr {
                walk(child)?;
            }
        }
        Ok(())
    }

    for feature in features {
        let geometry = feature.get_mut("geometry").ok_or("Feature 缺少 geometry")?;
        if !geometry.is_null() {
            walk(
                geometry
                    .get_mut("coordinates")
                    .ok_or("几何缺少 coordinates")?,
            )?;
        }
    }
    Ok(())
}

/// 枚举工作簿中的所有工作表及其维度信息。
#[allow(dead_code)]
pub fn inspect_sheets(path: &Path) -> Result<Vec<ExcelSheetInfo>, String> {
    let mut opened = open_workbook(path)?;
    let sheet_names = opened.sheets.sheet_names().to_vec();
    let mut sheets = Vec::with_capacity(sheet_names.len());
    for name in sheet_names {
        crate::analysis_runtime::checkpoint()?;
        let range = opened
            .sheets
            .worksheet_range(&name)
            .map_err(|e| format!("读取工作表「{name}」失败：{e}"))?;
        let (rows, cols) = validate_range_budget(&name, &range)?;
        sheets.push(ExcelSheetInfo { name, rows, cols });
    }
    Ok(sheets)
}

/// 预览工作表列名、前 20 条样例数据及自动识别的几何列配置。
pub fn preview_excel(path: &Path, sheet: Option<&str>) -> Result<ExcelPreview, String> {
    let mut opened = open_workbook(path)?;
    let sheet_names = opened.sheets.sheet_names().to_vec();
    if sheet_names.is_empty() {
        return Err("电子表格不包含任何工作表".into());
    }

    let mut sheets = Vec::with_capacity(sheet_names.len());
    for name in &sheet_names {
        crate::analysis_runtime::checkpoint()?;
        let range = opened
            .sheets
            .worksheet_range(name)
            .map_err(|e| format!("读取工作表「{name}」失败：{e}"))?;
        let (rows, cols) = validate_range_budget(name, &range)?;
        sheets.push(ExcelSheetInfo {
            name: name.clone(),
            rows,
            cols,
        });
    }

    let active_sheet = match sheet {
        Some(requested) => {
            if !sheet_names.iter().any(|name| name == requested) {
                return Err(format!("工作表「{requested}」不存在"));
            }
            requested.to_string()
        }
        None => sheet_names[0].clone(),
    };

    let range = opened
        .sheets
        .worksheet_range(&active_sheet)
        .map_err(|e| format!("读取工作表「{active_sheet}」失败：{e}"))?;
    validate_range_budget(&active_sheet, &range)?;
    let exact_ints = opened.exact_large_ints.get(&active_sheet);

    let mut rows_iter = range.rows();
    let Some(header_row) = rows_iter.next() else {
        return Ok(ExcelPreview {
            sheets,
            active_sheet,
            columns: Vec::new(),
            sample_rows: Vec::new(),
            detected_mode: ExcelGeometryMode::None.as_str().to_string(),
            detected_wkt_field: None,
            detected_x_field: None,
            detected_y_field: None,
            total_rows: 0,
        });
    };

    let (start_row, start_col) = range
        .start()
        .map(|(r, c)| (r as usize, c as usize))
        .unwrap_or((0, 0));
    let columns = extract_headers(header_row, &active_sheet, start_row + 1)?;
    let detected = detect_geometry_columns(&columns);

    let mut sample_rows = Vec::new();
    let mut total_rows = 0usize;
    for (offset, row) in rows_iter.enumerate() {
        crate::analysis_runtime::checkpoint()?;
        if is_empty_row(row) {
            continue;
        }
        total_rows += 1;
        if sample_rows.len() < PREVIEW_SAMPLE_ROWS {
            let row_0based = start_row + offset + 1;
            let row_1based = row_0based + 1;
            let mut obj = Map::with_capacity(columns.len());
            for (col_idx, col_name) in columns.iter().enumerate() {
                let cell = row.get(col_idx).unwrap_or(&Data::Empty);
                let col_0based = start_col + col_idx;
                let exact = exact_ints
                    .and_then(|m| m.get(&(row_0based as u32, col_0based as u32)))
                    .map(String::as_str);
                obj.insert(
                    col_name.clone(),
                    cell_to_json(cell, &active_sheet, row_1based, col_name, exact)?,
                );
            }
            sample_rows.push(Value::Object(obj));
        }
    }

    Ok(ExcelPreview {
        sheets,
        active_sheet,
        detected_mode: detected.mode.as_str().to_string(),
        detected_wkt_field: detected.wkt_index.map(|i| columns[i].clone()),
        detected_x_field: detected.x_index.map(|i| columns[i].clone()),
        detected_y_field: detected.y_index.map(|i| columns[i].clone()),
        columns,
        sample_rows,
        total_rows,
    })
}

/// 加载工作表为 GeoJSON Features（支持 WKT / XY / 无几何纯属性表，默认内置 4326/4490/3857）。
pub fn load_excel(path: &Path, options: &Value) -> Result<ExcelLoadResult, String> {
    load_excel_with_transform(path, options, None::<ReprojectHook>)
}

/// 加载工作表为 GeoJSON Features，并允许传入外部 PROJ 重投影钩子以支持任意投影坐标系。
pub fn load_excel_with_transform<F>(
    path: &Path,
    options: &Value,
    reproject: Option<F>,
) -> Result<ExcelLoadResult, String>
where
    F: FnOnce(&[Value], &str, &str) -> Result<Vec<Value>, String>,
{
    if !options.is_object() && !options.is_null() {
        return Err("options 必须为 JSON 对象".into());
    }

    let mut opened = open_workbook(path)?;
    let sheet_names = opened.sheets.sheet_names().to_vec();
    if sheet_names.is_empty() {
        return Err("电子表格不包含任何工作表".into());
    }

    let sheet_name = match options["sheet"].as_str() {
        Some(requested) => {
            if !sheet_names.iter().any(|name| name == requested) {
                return Err(format!("工作表「{requested}」不存在"));
            }
            requested.to_string()
        }
        None => sheet_names[0].clone(),
    };

    let header_row_index = match options.get("headerRow") {
        None | Some(Value::Null) => 0usize,
        Some(v) => v
            .as_u64()
            .ok_or_else(|| "headerRow 必须为非负整数".to_string())? as usize,
    };

    let requested_mode = match options["geometryMode"].as_str() {
        Some(raw) => ExcelGeometryMode::parse(raw)?,
        None => ExcelGeometryMode::Auto,
    };

    let explicit_wkt = options["wktField"].as_str();
    let explicit_x = options["xField"].as_str();
    let explicit_y = options["yField"].as_str();

    if explicit_wkt.is_some() && (explicit_x.is_some() || explicit_y.is_some()) {
        return Err("wktField 不能与 xField/yField 同时指定".into());
    }

    let source_crs = options["crs"]
        .as_str()
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "EPSG:4326".to_string());

    let range = opened
        .sheets
        .worksheet_range(&sheet_name)
        .map_err(|e| format!("读取工作表「{sheet_name}」失败：{e}"))?;
    let (rows, _) = validate_range_budget(&sheet_name, &range)?;
    let exact_ints = opened.exact_large_ints.get(&sheet_name);

    if rows == 0 {
        return Ok(ExcelLoadResult {
            sheet: sheet_name,
            features: Vec::new(),
            source_crs,
            working_crs: "EPSG:4326".to_string(),
            geometry_mode: ExcelGeometryMode::None.as_str().to_string(),
            fields: Vec::new(),
        });
    }

    if header_row_index >= rows {
        return Err(format!(
            "指定的表头行 headerRow ({header_row_index}) 超出工作表「{sheet_name}」总行数 ({rows})"
        ));
    }

    let (start_row, start_col) = range
        .start()
        .map(|(r, c)| (r as usize, c as usize))
        .unwrap_or((0, 0));
    let mut rows_iter = range.rows().skip(header_row_index);
    let header_row = rows_iter
        .next()
        .ok_or_else(|| format!("工作表「{sheet_name}」缺少表头行"))?;
    let columns = extract_headers(header_row, &sheet_name, start_row + header_row_index + 1)?;

    let resolve_explicit = |label: &str, name: Option<&str>| -> Result<Option<usize>, String> {
        match name {
            Some(target) => columns
                .iter()
                .position(|c| c == target)
                .map(Some)
                .ok_or_else(|| format!("指定的 {label} 列「{target}」不存在")),
            None => Ok(None),
        }
    };

    let explicit_wkt_idx = resolve_explicit("wktField", explicit_wkt)?;
    let explicit_x_idx = resolve_explicit("xField", explicit_x)?;
    let explicit_y_idx = resolve_explicit("yField", explicit_y)?;
    let detected = detect_geometry_columns(&columns);

    let effective_mode = match requested_mode {
        ExcelGeometryMode::Auto => {
            if explicit_wkt_idx.is_some() {
                ExcelGeometryMode::Wkt
            } else if explicit_x_idx.is_some() || explicit_y_idx.is_some() {
                ExcelGeometryMode::Xy
            } else {
                detected.mode
            }
        }
        other => other,
    };

    let (wkt_idx, x_idx, y_idx) = match effective_mode {
        ExcelGeometryMode::Wkt => {
            let idx = explicit_wkt_idx
                .or(detected.wkt_index)
                .ok_or_else(|| "未找到 WKT 几何列，请显式指定 wktField".to_string())?;
            (Some(idx), None, None)
        }
        ExcelGeometryMode::Xy => {
            let xi = explicit_x_idx
                .or(detected.x_index)
                .ok_or_else(|| "未找到 X/经度列，请显式指定 xField".to_string())?;
            let yi = explicit_y_idx
                .or(detected.y_index)
                .ok_or_else(|| "未找到 Y/纬度列，请显式指定 yField".to_string())?;
            if xi == yi {
                return Err("xField 与 yField 不能指向同一列".into());
            }
            (None, Some(xi), Some(yi))
        }
        ExcelGeometryMode::None | ExcelGeometryMode::Auto => (None, None, None),
    };

    let output_fields: Vec<String> = columns
        .iter()
        .enumerate()
        .filter(|(idx, _)| Some(*idx) != wkt_idx)
        .map(|(_, name)| name.clone())
        .collect();

    let mut features = Vec::new();
    let mut coord_budget = CoordinateBudget::default();

    for (offset, row) in rows_iter.enumerate() {
        crate::analysis_runtime::checkpoint()?;
        if is_empty_row(row) {
            continue;
        }
        if features.len() >= MAX_SHEET_ROWS {
            return Err(format!("要素数量超过上限 {MAX_SHEET_ROWS}"));
        }
        let row_0based = start_row + header_row_index + offset + 1;
        let row_1based = row_0based + 1;

        let geometry = match effective_mode {
            ExcelGeometryMode::Wkt => {
                let idx = wkt_idx.expect("wkt index resolved");
                let col_name = &columns[idx];
                match row.get(idx).unwrap_or(&Data::Empty) {
                    Data::Empty => Value::Null,
                    Data::String(s) => {
                        if s.len() > MAX_CELL_TEXT_BYTES {
                            return Err(format!(
                                "工作表「{sheet_name}」第 {row_1based} 行「{col_name}」列 WKT 文本超过 64 KiB 上限"
                            ));
                        }
                        let trimmed = s.trim();
                        if trimmed.is_empty() {
                            Value::Null
                        } else {
                            let parsed: wkt::Wkt<f64> = trimmed.parse().map_err(|_| {
                                format!(
                                    "工作表「{sheet_name}」第 {row_1based} 行「{col_name}」列 WKT 解析失败"
                                )
                            })?;
                            wkt_to_geojson(&parsed).map_err(|e| {
                                format!(
                                    "工作表「{sheet_name}」第 {row_1based} 行「{col_name}」列几何无效：{e}"
                                )
                            })?
                        }
                    }
                    Data::Error(e) => {
                        return Err(format!(
                            "工作表「{sheet_name}」第 {row_1based} 行「{col_name}」列包含公式错误：{e}"
                        ));
                    }
                    _ => {
                        return Err(format!(
                            "工作表「{sheet_name}」第 {row_1based} 行「{col_name}」列 WKT 值必须为文本"
                        ));
                    }
                }
            }
            ExcelGeometryMode::Xy => {
                let xi = x_idx.expect("x index resolved");
                let yi = y_idx.expect("y index resolved");
                let x_val = cell_to_coord(
                    row.get(xi).unwrap_or(&Data::Empty),
                    &sheet_name,
                    row_1based,
                    &columns[xi],
                )?;
                let y_val = cell_to_coord(
                    row.get(yi).unwrap_or(&Data::Empty),
                    &sheet_name,
                    row_1based,
                    &columns[yi],
                )?;
                match (x_val, y_val) {
                    (Some(x), Some(y)) => json!({ "type": "Point", "coordinates": [x, y] }),
                    (None, None) => Value::Null,
                    _ => {
                        return Err(format!(
                            "工作表「{sheet_name}」第 {row_1based} 行 X/Y 坐标不完整（仅一列有值）"
                        ));
                    }
                }
            }
            ExcelGeometryMode::None | ExcelGeometryMode::Auto => Value::Null,
        };

        let mut props = Map::with_capacity(output_fields.len());
        for (col_idx, col_name) in columns.iter().enumerate() {
            if Some(col_idx) == wkt_idx {
                continue;
            }
            let cell = row.get(col_idx).unwrap_or(&Data::Empty);
            let col_0based = start_col + col_idx;
            let exact = exact_ints
                .and_then(|m| m.get(&(row_0based as u32, col_0based as u32)))
                .map(String::as_str);
            let value = cell_to_json(cell, &sheet_name, row_1based, col_name, exact)?;
            props.insert(col_name.clone(), value);
        }

        coord_budget.add(&geometry)?;
        features.push(json!({
            "type": "Feature",
            "geometry": geometry,
            "properties": props,
        }));
    }

    if effective_mode != ExcelGeometryMode::None && !features.is_empty() {
        match source_crs.as_str() {
            "EPSG:4326" | "EPSG:4490" => {}
            "EPSG:3857" => transform_epsg_3857_to_wgs84(&mut features)?,
            other => {
                if let Some(hook) = reproject {
                    features = hook(&features, other, "EPSG:4326")?;
                } else {
                    return Err(format!(
                        "当前内置仅支持 EPSG:4326/4490/3857，不支持坐标系 {other}（请通过 PROJ 转换服务处理）"
                    ));
                }
            }
        }
        for feature in &features {
            crate::vector_files::validate_geometry(&feature["geometry"])?;
        }
    }

    Ok(ExcelLoadResult {
        sheet: sheet_name,
        features,
        source_crs,
        working_crs: "EPSG:4326".to_string(),
        geometry_mode: effective_mode.as_str().to_string(),
        fields: output_fields,
    })
}

#[tauri::command]
pub async fn gis_excel_preview(
    path: String,
    sheet: Option<String>,
) -> Result<ExcelPreview, String> {
    tauri::async_runtime::spawn_blocking(move || preview_excel(Path::new(&path), sheet.as_deref()))
        .await
        .map_err(|e| format!("Excel 预览任务异常：{e}"))?
}

#[tauri::command]
pub async fn gis_excel_import(path: String, options: Value) -> Result<ExcelLoadResult, String> {
    tauri::async_runtime::spawn_blocking(move || load_excel(Path::new(&path), &options))
        .await
        .map_err(|e| format!("Excel 导入任务异常：{e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    enum TestCell<'a> {
        Str(&'a str),
        Num(&'a str),
        Bool(bool),
        DateIso(&'a str),
        Err(&'a str),
        Empty,
    }

    fn xml_escape(text: &str) -> String {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;")
    }

    fn build_minimal_xlsx(sheet_name: &str, rows: &[Vec<TestCell<'_>>]) -> Vec<u8> {
        let mut sheet_data = String::new();
        for (r_idx, row) in rows.iter().enumerate() {
            let r_num = r_idx + 1;
            sheet_data.push_str(&format!("<row r=\"{r_num}\">"));
            for (c_idx, cell) in row.iter().enumerate() {
                let col_ref = format!("{}{}", col_index_to_letter(c_idx), r_num);
                match cell {
                    TestCell::Str(s) => {
                        sheet_data.push_str(&format!(
                            "<c r=\"{col_ref}\" t=\"inlineStr\"><is><t>{}</t></is></c>",
                            xml_escape(s)
                        ));
                    }
                    TestCell::Num(n) => {
                        sheet_data.push_str(&format!("<c r=\"{col_ref}\"><v>{n}</v></c>"));
                    }
                    TestCell::Bool(b) => {
                        let v = if *b { "1" } else { "0" };
                        sheet_data.push_str(&format!("<c r=\"{col_ref}\" t=\"b\"><v>{v}</v></c>"));
                    }
                    TestCell::DateIso(d) => {
                        sheet_data.push_str(&format!(
                            "<c r=\"{col_ref}\" t=\"d\"><v>{}</v></c>",
                            xml_escape(d)
                        ));
                    }
                    TestCell::Err(code) => {
                        sheet_data.push_str(&format!(
                            "<c r=\"{col_ref}\" t=\"e\"><v>{}</v></c>",
                            xml_escape(code)
                        ));
                    }
                    TestCell::Empty => {}
                }
            }
            sheet_data.push_str("</row>");
        }

        let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
</Types>"#;

        let rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#;

        let workbook = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets>
    <sheet name="{}" sheetId="1" r:id="rId1"/>
  </sheets>
</workbook>"#,
            xml_escape(sheet_name)
        );

        let workbook_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
</Relationships>"#;

        let sheet_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>{sheet_data}</sheetData>
</worksheet>"#
        );

        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (path, body) in [
            ("[Content_Types].xml", content_types.as_bytes()),
            ("_rels/.rels", rels.as_bytes()),
            ("xl/workbook.xml", workbook.as_bytes()),
            ("xl/_rels/workbook.xml.rels", workbook_rels.as_bytes()),
            ("xl/worksheets/sheet1.xml", sheet_xml.as_bytes()),
        ] {
            writer.start_file(path, opts).unwrap();
            writer.write_all(body).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn loads_xy_coordinate_table_and_transforms_3857() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("points.xlsx");
        let bytes = build_minimal_xlsx(
            "站点",
            &[
                vec![
                    TestCell::Str("名称"),
                    TestCell::Str("经度"),
                    TestCell::Str("纬度"),
                    TestCell::Str("启用"),
                    TestCell::Str("日期"),
                ],
                vec![
                    TestCell::Str("北京"),
                    TestCell::Num("116.4"),
                    TestCell::Num("39.9"),
                    TestCell::Bool(true),
                    TestCell::DateIso("2026-04-15"),
                ],
                vec![
                    TestCell::Str("上海"),
                    TestCell::Num("121.47"),
                    TestCell::Num("31.23"),
                    TestCell::Bool(false),
                    TestCell::Empty,
                ],
            ],
        );
        fs::write(&path, bytes).unwrap();

        let sheets = inspect_sheets(&path).unwrap();
        assert_eq!(sheets.len(), 1);
        assert_eq!(sheets[0].name, "站点");
        assert_eq!(sheets[0].rows, 3);
        assert_eq!(sheets[0].cols, 5);

        let preview = preview_excel(&path, None).unwrap();
        assert_eq!(preview.detected_mode, "xy");
        assert_eq!(preview.detected_x_field.as_deref(), Some("经度"));
        assert_eq!(preview.detected_y_field.as_deref(), Some("纬度"));
        assert_eq!(preview.total_rows, 2);

        let loaded = load_excel(&path, &json!({})).unwrap();
        assert_eq!(loaded.geometry_mode, "xy");
        assert_eq!(loaded.source_crs, "EPSG:4326");
        assert_eq!(loaded.working_crs, "EPSG:4326");
        assert_eq!(loaded.features.len(), 2);
        assert_eq!(loaded.features[0]["geometry"]["type"], "Point");
        assert_eq!(
            loaded.features[0]["geometry"]["coordinates"][0].as_f64(),
            Some(116.4)
        );
        assert_eq!(
            loaded.features[0]["geometry"]["coordinates"][1].as_f64(),
            Some(39.9)
        );
        assert_eq!(loaded.features[0]["properties"]["名称"], "北京");
        assert_eq!(loaded.features[0]["properties"]["启用"], true);
        assert_eq!(loaded.features[0]["properties"]["日期"], "2026-04-15");
        assert_eq!(loaded.features[1]["properties"]["日期"], Value::Null);

        // 验证 EPSG:3857 坐标转换
        let mercator_path = dir.path().join("mercator.xlsx");
        let mercator_bytes = build_minimal_xlsx(
            "Sheet1",
            &[
                vec![TestCell::Str("x"), TestCell::Str("y")],
                vec![TestCell::Num("111319.49079327357"), TestCell::Num("0")],
            ],
        );
        fs::write(&mercator_path, mercator_bytes).unwrap();
        let merc = load_excel(&mercator_path, &json!({ "crs": "EPSG:3857" })).unwrap();
        let lon = merc.features[0]["geometry"]["coordinates"][0]
            .as_f64()
            .unwrap();
        let lat = merc.features[0]["geometry"]["coordinates"][1]
            .as_f64()
            .unwrap();
        assert!((lon - 1.0).abs() < 1e-6);
        assert!(lat.abs() < 1e-6);
    }

    #[test]
    fn loads_wkt_table_and_preserves_z() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wkt.xlsx");
        let bytes = build_minimal_xlsx(
            "Roads",
            &[
                vec![TestCell::Str("id"), TestCell::Str("wkt")],
                vec![
                    TestCell::Num("1"),
                    TestCell::Str("LINESTRING Z (116.0 39.0 12.5, 116.5 39.5 15.0)"),
                ],
                vec![TestCell::Num("2"), TestCell::Empty],
            ],
        );
        fs::write(&path, bytes).unwrap();

        let preview = preview_excel(&path, None).unwrap();
        assert_eq!(preview.detected_mode, "wkt");
        assert_eq!(preview.detected_wkt_field.as_deref(), Some("wkt"));

        let loaded = load_excel(&path, &json!({})).unwrap();
        assert_eq!(loaded.geometry_mode, "wkt");
        assert_eq!(loaded.fields, vec!["id"]);
        assert_eq!(loaded.features[0]["geometry"]["type"], "LineString");
        assert_eq!(
            loaded.features[0]["geometry"]["coordinates"][0][2].as_f64(),
            Some(12.5)
        );
        assert!(loaded.features[0]["properties"].get("wkt").is_none());
        assert_eq!(loaded.features[1]["geometry"], Value::Null);
    }

    #[test]
    fn loads_attribute_only_table_without_geometry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("attr.xlsx");
        let bytes = build_minimal_xlsx(
            "Census",
            &[
                vec![TestCell::Str("code"), TestCell::Str("population")],
                vec![TestCell::Str("110101"), TestCell::Num("708829")],
                vec![TestCell::Str("110102"), TestCell::Num("1106214")],
            ],
        );
        fs::write(&path, bytes).unwrap();

        let preview = preview_excel(&path, None).unwrap();
        assert_eq!(preview.detected_mode, "none");

        let loaded = load_excel(&path, &json!({})).unwrap();
        assert_eq!(loaded.geometry_mode, "none");
        assert_eq!(loaded.features.len(), 2);
        assert_eq!(loaded.features[0]["geometry"], Value::Null);
        assert_eq!(loaded.features[0]["properties"]["code"], "110101");
        assert_eq!(
            loaded.features[0]["properties"]["population"].as_f64(),
            Some(708829.0)
        );

        // 即使存在 lon/lat 列，显式 geometryMode=none 也必须保留纯属性表且 geometry=null
        let xy_path = dir.path().join("force_none.xlsx");
        let xy_bytes = build_minimal_xlsx(
            "Sheet1",
            &[
                vec![TestCell::Str("lon"), TestCell::Str("lat")],
                vec![TestCell::Num("116.4"), TestCell::Num("39.9")],
            ],
        );
        fs::write(&xy_path, xy_bytes).unwrap();
        let forced = load_excel(&xy_path, &json!({ "geometryMode": "none" })).unwrap();
        assert_eq!(forced.geometry_mode, "none");
        assert_eq!(forced.features[0]["geometry"], Value::Null);
        assert_eq!(
            forced.features[0]["properties"]["lon"].as_f64(),
            Some(116.4)
        );
    }

    #[test]
    fn preserves_large_integers_as_strings_and_rejects_formula_errors() {
        // 精确测试 Data::Int 安全边界
        assert_eq!(
            cell_to_json(&Data::Int(MAX_SAFE_JS_INT), "S1", 2, "id", None).unwrap(),
            json!(MAX_SAFE_JS_INT)
        );
        assert_eq!(
            cell_to_json(&Data::Int(MAX_SAFE_JS_INT + 2), "S1", 2, "id", None).unwrap(),
            json!("9007199254740993")
        );
        assert_eq!(
            cell_to_json(&Data::Int(-(MAX_SAFE_JS_INT + 2)), "S1", 2, "id", None).unwrap(),
            json!("-9007199254740993")
        );

        // 端到端 .xlsx 测试超过 53-bit 精度的整数无损转字符串（9007199254740993 不得被 f64 舍入为 ...992）
        let dir = tempfile::tempdir().unwrap();
        let big_path = dir.path().join("bigint.xlsx");
        let big_bytes = build_minimal_xlsx(
            "BigInt",
            &[
                vec![
                    TestCell::Str("snowflake_id"),
                    TestCell::Str("odd_53bit"),
                    TestCell::Str("neg_odd_53bit"),
                    TestCell::Str("safe_max"),
                ],
                vec![
                    TestCell::Num("10000000000000000"),
                    TestCell::Num("9007199254740993"),
                    TestCell::Num("-9007199254740993"),
                    TestCell::Num("9007199254740991"),
                ],
            ],
        );
        fs::write(&big_path, big_bytes).unwrap();
        let preview = preview_excel(&big_path, None).unwrap();
        assert_eq!(
            preview.sample_rows[0]["odd_53bit"],
            Value::String("9007199254740993".into())
        );
        assert_eq!(
            preview.sample_rows[0]["neg_odd_53bit"],
            Value::String("-9007199254740993".into())
        );
        let loaded = load_excel(&big_path, &json!({})).unwrap();
        assert_eq!(
            loaded.features[0]["properties"]["snowflake_id"],
            Value::String("10000000000000000".into())
        );
        assert_eq!(
            loaded.features[0]["properties"]["odd_53bit"],
            Value::String("9007199254740993".into())
        );
        assert_eq!(
            loaded.features[0]["properties"]["neg_odd_53bit"],
            Value::String("-9007199254740993".into())
        );
        assert_eq!(
            loaded.features[0]["properties"]["safe_max"].as_f64(),
            Some(9007199254740991.0)
        );

        // 端到端 .xlsx 测试公式错误单元格显式报错并包含表名、行号和列名
        let err_path = dir.path().join("formula_err.xlsx");
        let err_bytes = build_minimal_xlsx(
            "营收表",
            &[
                vec![TestCell::Str("地区"), TestCell::Str("单价")],
                vec![TestCell::Str("北京"), TestCell::Err("#DIV/0!")],
            ],
        );
        fs::write(&err_path, err_bytes).unwrap();
        let err = load_excel(&err_path, &json!({})).unwrap_err();
        assert!(err.contains("营收表"), "unexpected error: {err}");
        assert!(err.contains("第 2 行"), "unexpected error: {err}");
        assert!(err.contains("单价"), "unexpected error: {err}");
        assert!(err.contains("DIV/0"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_invalid_paths_credentials_and_zip_bomb() {
        let dir = tempfile::tempdir().unwrap();

        // 不存在的文件
        assert!(load_excel(&dir.path().join("missing.xlsx"), &json!({})).is_err());

        // 非支持后缀
        let txt = dir.path().join("data.txt");
        fs::write(&txt, b"hello").unwrap();
        assert!(load_excel(&txt, &json!({})).unwrap_err().contains(".xlsx"));

        // _credentials 凭据目录拒绝
        let creds = dir.path().join("_credentials");
        fs::create_dir(&creds).unwrap();
        let secret = creds.join("secret.xlsx");
        fs::write(
            &secret,
            build_minimal_xlsx("S1", &[vec![TestCell::Str("a")]]),
        )
        .unwrap();
        assert!(load_excel(&secret, &json!({}))
            .unwrap_err()
            .contains("凭据"));

        // ZIP 炸弹（压缩体积极小但解压体积超过 200 MiB）
        let bomb_path = dir.path().join("bomb.xlsx");
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        writer.start_file("xl/worksheets/sheet1.xml", opts).unwrap();
        let zeros = vec![0u8; 1024 * 1024];
        for _ in 0..201 {
            writer.write_all(&zeros).unwrap();
        }
        let bomb_bytes = writer.finish().unwrap().into_inner();
        assert!(
            (bomb_bytes.len() as u64) < 2 * 1024 * 1024,
            "compressed bomb should be compact"
        );
        fs::write(&bomb_path, bomb_bytes).unwrap();
        let bomb_err = load_excel(&bomb_path, &json!({})).unwrap_err();
        assert!(bomb_err.contains("200 MiB"), "unexpected error: {bomb_err}");
    }

    fn build_raw_sheet_xlsx(sheet_name: &str, sheet_xml: &str) -> Vec<u8> {
        let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
</Types>"#;
        let rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#;
        let workbook = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets>
    <sheet name="{}" sheetId="1" r:id="rId1"/>
  </sheets>
</workbook>"#,
            xml_escape(sheet_name)
        );
        let workbook_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
</Relationships>"#;

        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (path, body) in [
            ("[Content_Types].xml", content_types.as_bytes()),
            ("_rels/.rels", rels.as_bytes()),
            ("xl/workbook.xml", workbook.as_bytes()),
            ("xl/_rels/workbook.xml.rels", workbook_rels.as_bytes()),
            ("xl/worksheets/sheet1.xml", sheet_xml.as_bytes()),
        ] {
            writer.start_file(path, opts).unwrap();
            writer.write_all(body).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn rejects_sparse_sheet_dense_matrix_oom_before_calamine_allocation() {
        let dir = tempfile::tempdir().unwrap();

        // 场景 A：带 <dimension ref="A1:XFD1048576"/> 的极小稀疏工作表（< 5 KiB）
        let with_dim_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <dimension ref="A1:XFD1048576"/>
  <sheetData>
    <row r="1"><c r="A1"><v>1</v></c></row>
    <row r="1048576"><c r="XFD1048576"><v>2</v></c></row>
  </sheetData>
</worksheet>"#;
        let with_dim_bytes = build_raw_sheet_xlsx("SparseDim", with_dim_xml);
        assert!(with_dim_bytes.len() < 5 * 1024);
        let with_dim_path = dir.path().join("sparse_dim.xlsx");
        fs::write(&with_dim_path, with_dim_bytes).unwrap();
        let err_preview = preview_excel(&with_dim_path, None).unwrap_err();
        assert!(err_preview.contains("超过上限"), "unexpected error: {err_preview}");
        let err_load = load_excel(&with_dim_path, &json!({})).unwrap_err();
        assert!(err_load.contains("超过上限"), "unexpected error: {err_load}");

        // 场景 B：缺少 <dimension> 标签但存在 A1 与 XFD1048576 两个稀疏单元格
        let no_dim_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1"><c r="A1"><v>1</v></c></row>
    <row r="1048576"><c r="XFD1048576"><v>2</v></c></row>
  </sheetData>
</worksheet>"#;
        let no_dim_bytes = build_raw_sheet_xlsx("SparseNoDim", no_dim_xml);
        assert!(no_dim_bytes.len() < 5 * 1024);
        let no_dim_path = dir.path().join("sparse_no_dim.xlsx");
        fs::write(&no_dim_path, no_dim_bytes).unwrap();
        let err_no_dim = load_excel(&no_dim_path, &json!({})).unwrap_err();
        assert!(err_no_dim.contains("超过上限"), "unexpected error: {err_no_dim}");
    }
}
