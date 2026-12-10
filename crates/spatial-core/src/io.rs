//! 规范化纯 Rust WKT 与 CSV（WKT / XY）序列化模块（100% WASM 兼容）。
//!
//! 作为桌面宿主与浏览器的唯一规范实现，确保导出表头去重、UTF-8 BOM、
//! 2D/3D XYZ WKT 格式及错误信息与 `split_export` 完全一致。

use serde_json::Value;
use std::borrow::Borrow;
use std::collections::HashSet;

const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];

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

/// 将 GeoJSON Geometry 转换为 OGC WKT 字符串（支持 2D 与 3D `Z`）。
pub fn geometry_to_wkt(geometry: &Value) -> Result<String, String> {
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

/// 按首次出现顺序收集要素属性表头字段集合。
pub fn collect_export_columns<T: Borrow<Value>>(features: &[T]) -> Vec<String> {
    let mut columns = Vec::new();
    let mut seen = HashSet::new();
    for feature in features {
        if let Some(obj) = feature.borrow().get("properties").and_then(Value::as_object) {
            for key in obj.keys() {
                if seen.insert(key.clone()) {
                    columns.push(key.clone());
                }
            }
        }
    }
    columns
}

/// 生成与既有列名不冲突（忽略 ASCII 大小写）的唯一附加列名。
pub fn pick_unique_column(columns: &[String], preferred: &str) -> String {
    let fallback = format!("_{preferred}");
    pick_unique_column_with_fallback(columns, preferred, &fallback)
}

/// 生成与既有列名不冲突（忽略 ASCII 大小写）的唯一附加列名，冲突时使用指定回退前缀。
pub fn pick_unique_column_with_fallback(
    columns: &[String],
    preferred: &str,
    fallback: &str,
) -> String {
    if !columns.iter().any(|c| c.eq_ignore_ascii_case(preferred)) {
        return preferred.to_string();
    }
    let mut candidate = fallback.to_string();
    let mut n = 2usize;
    while columns.iter().any(|c| c.eq_ignore_ascii_case(&candidate)) {
        candidate = format!("{fallback}_{n}");
        n += 1;
    }
    candidate
}

/// 将单个 GeoJSON 属性值格式化为 CSV 单元格文本。
pub fn format_csv_cell(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => if *b { "true" } else { "false" }.to_string(),
        Some(other) => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// 将要素列表序列化为带 UTF-8 BOM 的 CSV-WKT 字节流。
pub fn serialize_features_csv_wkt<T: Borrow<Value>>(
    features: &[T],
    checkpoint: &mut dyn FnMut() -> Result<(), String>,
) -> Result<Vec<u8>, String> {
    let prop_cols = collect_export_columns(features);
    let wkt_col = pick_unique_column_with_fallback(&prop_cols, "wkt", "_wkt");

    let mut buf = Vec::with_capacity(UTF8_BOM.len() + features.len().saturating_mul(64));
    buf.extend_from_slice(UTF8_BOM);

    let mut writer = csv::Writer::from_writer(buf);
    let mut headers = prop_cols.clone();
    headers.push(wkt_col);
    writer
        .write_record(&headers)
        .map_err(|e| format!("写入 CSV 表头失败：{e}"))?;

    for feature in features {
        checkpoint()?;
        let feat = feature.borrow();
        let props = feat.get("properties").and_then(Value::as_object);
        let mut row = Vec::with_capacity(headers.len());
        for col in &prop_cols {
            row.push(format_csv_cell(props.and_then(|m| m.get(col))));
        }
        let geom = feat.get("geometry").unwrap_or(&Value::Null);
        row.push(geometry_to_wkt(geom)?);
        writer
            .write_record(&row)
            .map_err(|e| format!("写入 CSV 数据行失败：{e}"))?;
    }
    writer
        .into_inner()
        .map_err(|e| format!("完成 CSV 缓冲失败：{e}"))
}

/// 将点要素列表序列化为带 UTF-8 BOM 的 CSV-XY（含可选 Z 列）字节流。
pub fn serialize_features_csv_xy<T: Borrow<Value>>(
    features: &[T],
    checkpoint: &mut dyn FnMut() -> Result<(), String>,
) -> Result<Vec<u8>, String> {
    let prop_cols = collect_export_columns(features);
    let mut has_z = false;
    let mut coords_list: Vec<Option<(f64, f64, Option<f64>)>> = Vec::with_capacity(features.len());

    for feature in features {
        checkpoint()?;
        let geom = feature.borrow().get("geometry").unwrap_or(&Value::Null);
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

    let x_col = pick_unique_column_with_fallback(&prop_cols, "x", "_geom_x");
    let y_col = pick_unique_column_with_fallback(&prop_cols, "y", "_geom_y");
    let z_col = has_z.then(|| pick_unique_column_with_fallback(&prop_cols, "z", "_geom_z"));

    let mut buf = Vec::with_capacity(UTF8_BOM.len() + features.len().saturating_mul(64));
    buf.extend_from_slice(UTF8_BOM);

    let mut writer = csv::Writer::from_writer(buf);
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
        checkpoint()?;
        let props = feature.borrow().get("properties").and_then(Value::as_object);
        let mut row = Vec::with_capacity(headers.len());
        for col in &prop_cols {
            row.push(format_csv_cell(props.and_then(|m| m.get(col))));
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::str::FromStr;

    fn noop() -> Result<(), String> {
        Ok(())
    }

    #[test]
    fn geometry_to_wkt_supports_2d_and_3d_all_types_and_parses_with_wkt_crate() {
        let cases = vec![
            (
                json!({"type": "Point", "coordinates": [114.3, 30.5]}),
                "POINT (114.3 30.5)",
            ),
            (
                json!({"type": "Point", "coordinates": [114.3, 30.5, 42.5]}),
                "POINT Z (114.3 30.5 42.5)",
            ),
            (
                json!({"type": "MultiPoint", "coordinates": [[1.0, 2.0], [3.0, 4.0]]}),
                "MULTIPOINT ((1 2), (3 4))",
            ),
            (
                json!({"type": "MultiPoint", "coordinates": [[1.0, 2.0, 5.0], [3.0, 4.0, 6.0]]}),
                "MULTIPOINT Z ((1 2 5), (3 4 6))",
            ),
            (
                json!({"type": "LineString", "coordinates": [[0.0, 0.0], [1.0, 1.0]]}),
                "LINESTRING (0 0, 1 1)",
            ),
            (
                json!({"type": "LineString", "coordinates": [[0.0, 0.0, 10.0], [1.0, 1.0, 20.0]]}),
                "LINESTRING Z (0 0 10, 1 1 20)",
            ),
            (
                json!({"type": "MultiLineString", "coordinates": [[[0.0, 0.0], [1.0, 1.0]], [[2.0, 2.0], [3.0, 3.0]]]}),
                "MULTILINESTRING ((0 0, 1 1), (2 2, 3 3))",
            ),
            (
                json!({"type": "Polygon", "coordinates": [[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 0.0]]]}),
                "POLYGON ((0 0, 1 0, 1 1, 0 0))",
            ),
            (
                json!({"type": "Polygon", "coordinates": [[[0.0, 0.0, 3.0], [1.0, 0.0, 3.0], [1.0, 1.0, 3.0], [0.0, 0.0, 3.0]]]}),
                "POLYGON Z ((0 0 3, 1 0 3, 1 1 3, 0 0 3))",
            ),
            (
                json!({"type": "MultiPolygon", "coordinates": [[[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 0.0]]]]}),
                "MULTIPOLYGON (((0 0, 1 0, 1 1, 0 0)))",
            ),
            (Value::Null, ""),
        ];

        for (geom, expected) in cases {
            let actual = geometry_to_wkt(&geom).unwrap();
            assert_eq!(actual, expected);
            if !actual.is_empty() {
                wkt::Wkt::<f64>::from_str(&actual)
                    .unwrap_or_else(|e| panic!("WKT crate failed to parse `{actual}`: {e}"));
            }
        }
    }

    #[test]
    fn csv_wkt_and_xy_emit_utf8_bom_unique_columns_and_honor_checkpoint() {
        let features = vec![
            json!({
                "type": "Feature",
                "geometry": { "type": "Point", "coordinates": [114.3, 30.5, 18.0] },
                "properties": { "name": "武汉,光谷", "wkt": "existing", "x": 1 }
            }),
            json!({
                "type": "Feature",
                "geometry": null,
                "properties": { "name": "空几何", "extra": true }
            }),
        ];

        let mut cp = noop;
        let wkt_bytes = serialize_features_csv_wkt(&features, &mut cp).unwrap();
        assert!(wkt_bytes.starts_with(UTF8_BOM));
        let wkt_text = std::str::from_utf8(&wkt_bytes[3..]).unwrap();
        assert!(wkt_text.contains("_wkt"));
        assert!(wkt_text.contains("\"武汉,光谷\""));
        assert!(wkt_text.contains("POINT Z (114.3 30.5 18)"));

        let xy_bytes = serialize_features_csv_xy(&features, &mut cp).unwrap();
        assert!(xy_bytes.starts_with(UTF8_BOM));
        let xy_text = std::str::from_utf8(&xy_bytes[3..]).unwrap();
        assert!(xy_text.contains("_geom_x,y,z"));
        assert!(xy_text.contains("114.3,30.5,18"));

        // 非点几何拒绝 csv_xy
        let line = vec![json!({
            "type": "Feature",
            "geometry": { "type": "LineString", "coordinates": [[0.0, 0.0], [1.0, 1.0]] },
            "properties": {}
        })];
        assert!(serialize_features_csv_xy(&line, &mut cp)
            .unwrap_err()
            .contains("csv_xy 格式仅支持 Point"));

        // 取消钩子立即生效
        let mut cancel = || Err("已取消".to_string());
        assert_eq!(
            serialize_features_csv_wkt(&features, &mut cancel).unwrap_err(),
            "已取消"
        );
    }

    #[test]
    fn pick_unique_column_handles_case_insensitive_collisions() {
        let cols = vec!["WKT".into(), "_wkt".into(), "_WKT_2".into()];
        assert_eq!(pick_unique_column(&cols, "wkt"), "_wkt_3");
        assert_eq!(pick_unique_column(&cols, "geom"), "geom");
    }
}
