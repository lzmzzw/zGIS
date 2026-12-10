//! 只读矢量加载；文件访问授权由调用方负责，输出统一为 WGS84 GeoJSON，保留 XYZ 高程。
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    io::{BufReader, Cursor, Read},
    path::Path,
};
const MAX_BYTES: u64 = 100 * 1024 * 1024;
const MAX_FEATURE_COORDINATES: usize = 1_000_000;
const MAX_TOTAL_COORDINATES: usize = 2_000_000;

#[derive(Default)]
struct CoordinateBudget { total: usize }
impl CoordinateBudget {
    fn add(&mut self, geometry: &Value) -> Result<(), String> {
        fn coordinates(v: &Value, count: &mut usize) -> Result<(), String> {
            crate::analysis_runtime::checkpoint()?;
            if let Some(a) = v.as_array() {
                if a.first().is_some_and(Value::is_number) {
                    *count += 1;
                    if *count > MAX_FEATURE_COORDINATES { return Err("单要素坐标超过1000000预算".into()); }
                } else { for child in a { coordinates(child, count)?; } }
            }
            Ok(())
        }
        fn geometry_count(g: &Value, count: &mut usize) -> Result<(), String> {
            coordinates(&g["coordinates"], count)?;
            if let Some(a) = g["geometries"].as_array() { for g in a { geometry_count(g, count)?; } }
            Ok(())
        }
        let mut count = 0;
        geometry_count(geometry, &mut count)?;
        self.total += count;
        if self.total > MAX_TOTAL_COORDINATES { return Err("累计坐标超过2000000预算".into()); }
        Ok(())
    }
}

/// features 逐项解析并立即检查预算；不保留原始文件字节或复制整个 features 数组。
fn read_geojson(path: &Path) -> Result<Value, String> {
    use serde::de::{DeserializeSeed, MapAccess, SeqAccess, Visitor, Error};
    struct Features;
    impl<'de> DeserializeSeed<'de> for Features {
        type Value = Value;
        fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
            struct Items;
            impl<'de> Visitor<'de> for Items {
                type Value = Value;
                fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { f.write_str("features array") }
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
                    let mut out = Vec::new();
                    let mut budget = CoordinateBudget::default();
                    while let Some(mut feature) = seq.next_element::<Value>()? {
                        crate::analysis_runtime::checkpoint().map_err(A::Error::custom)?;
                        if out.len() >= 100_000 { return Err(A::Error::custom("最多100000要素")); }
                        budget.add(&feature["geometry"]).map_err(A::Error::custom)?;
                        preserve_property_numbers(&mut feature);
                        out.push(feature);
                    }
                    Ok(Value::Array(out))
                }
            }
            deserializer.deserialize_seq(Items)
        }
    }
    struct Document;
    impl<'de> Visitor<'de> for Document {
        type Value = Value;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { f.write_str("GeoJSON object") }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
            let mut object = serde_json::Map::new();
            while let Some(key) = map.next_key::<String>()? {
                if object.contains_key(&key) { return Err(A::Error::custom("GeoJSON含重复字段")); }
                let value = if key == "features" && object.get("type").and_then(Value::as_str) == Some("FeatureCollection") { map.next_value_seed(Features)? } else { map.next_value::<Value>()? };
                object.insert(key, value);
            }
            Ok(Value::Object(object))
        }
    }
    struct CheckedReader<R> { reader: R, bytes: u64 }
    impl<R: Read> Read for CheckedReader<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            crate::analysis_runtime::checkpoint().map_err(std::io::Error::other)?;
            let n = self.reader.read(buf)?;
            self.bytes += n as u64;
            if self.bytes > MAX_BYTES { return Err(std::io::Error::other("文件必须小于100MB")); }
            Ok(n)
        }
    }
    let file = fs::File::open(path).map_err(|e| e.to_string())?;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if !metadata.is_file() || metadata.len() > MAX_BYTES { return Err("文件必须小于100MB".into()); }
    let mut de = serde_json::Deserializer::from_reader(BufReader::new(CheckedReader { reader: file, bytes: 0 }));
    let value = serde::Deserializer::deserialize_map(&mut de, Document).map_err(|e| {
        let message = e.to_string();
        if ["ANALYSIS_", "预算", "最多100000要素", "100MB"].iter().any(|s| message.contains(s)) { message } else { "无效GeoJSON".to_owned() }
    })?;
    de.end().map_err(|_| "无效GeoJSON")?;
    Ok(value)
}
fn wkt_geometry(g: &wkt::Wkt<f64>) -> Result<Value, String> {
    fn coord(c: &wkt::types::Coord<f64>) -> Result<Value, String> {
        if c.m.is_some() { return Err("不支持 WKT M/ZM".into()); }
        Ok(if let Some(z) = c.z { json!([c.x,c.y,z]) } else { json!([c.x,c.y]) })
    }
    fn point(p: &wkt::types::Point<f64>) -> Result<Value,String> { coord(p.coord().ok_or("不支持空WKT")?) }
    fn line(l: &wkt::types::LineString<f64>) -> Result<Value,String> { Ok(Value::Array(l.coords().iter().map(coord).collect::<Result<_,_>>()?)) }
    fn polygon(p: &wkt::types::Polygon<f64>) -> Result<Value,String> { Ok(Value::Array(p.rings().iter().map(line).collect::<Result<_,_>>()?)) }
    let (kind, coordinates) = match g {
        wkt::Wkt::Point(p) => ("Point",point(p)?),
        wkt::Wkt::LineString(l) => ("LineString",line(l)?),
        wkt::Wkt::Polygon(p) => ("Polygon",polygon(p)?),
        wkt::Wkt::MultiPoint(p) => ("MultiPoint",Value::Array(p.points().iter().map(point).collect::<Result<_,_>>()?)),
        wkt::Wkt::MultiLineString(l) => ("MultiLineString",Value::Array(l.line_strings().iter().map(line).collect::<Result<_,_>>()?)),
        wkt::Wkt::MultiPolygon(p) => ("MultiPolygon",Value::Array(p.polygons().iter().map(polygon).collect::<Result<_,_>>()?)),
        _ => return Err("不支持WKT几何集合".into()),
    };
    Ok(json!({"type":kind,"coordinates":coordinates}))
}

fn preserve_property_numbers(v: &mut Value) {
    fn walk(v: &mut Value) {
        match v {
            Value::Number(n) => {
                let text = n.to_string();
                let digits = text
                    .split(['e', 'E'])
                    .next()
                    .unwrap_or("")
                    .chars()
                    .filter(|c| c.is_ascii_digit())
                    .collect::<String>();
                let unsafe_integer = n
                    .as_i64()
                    .is_some_and(|i| i.unsigned_abs() > 9_007_199_254_740_991)
                    || n.as_u64().is_some_and(|i| i > 9_007_199_254_740_991);
                let scientific_large = n
                    .as_f64()
                    .is_some_and(|x| x.fract() == 0.0 && x.abs() > 9_007_199_254_740_991.0);
                if unsafe_integer || scientific_large || digits.trim_start_matches('0').len() > 15 {
                    *v = Value::String(text);
                }
            }
            Value::Array(a) => {
                for v in a {
                    walk(v)
                }
            }
            Value::Object(o) => {
                for v in o.values_mut() {
                    walk(v)
                }
            }
            _ => {}
        }
    }
    if v["type"] == "FeatureCollection" {
        if let Some(a) = v["features"].as_array_mut() {
            for f in a {
                if let Some(properties) = f.get_mut("properties") {
                    walk(properties);
                }
                if let Some(id) = f.get_mut("id") {
                    walk(id);
                }
            }
        }
    } else if v["type"] == "Feature" {
        if let Some(properties) = v.get_mut("properties") {
            walk(properties);
        }
        if let Some(id) = v.get_mut("id") {
            walk(id);
        }
    }
}
pub(crate) fn identify_prj(prj: &str) -> Result<&'static str, String> {
    let p = prj
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_uppercase();
    let known="GEOGCS[\"WGS84\",DATUM[\"WGS_1984\",SPHEROID[\"WGS84\",6378137,298.257223563]],PRIMEM[\"GREENWICH\",0],UNIT[\"DEGREE\",0.0174532925199433]]";
    if p == known {
        return Ok("EPSG:4326");
    }
    if p.starts_with("GEOGCS[")
        && (p.contains("DATUM[\"CHINA_2000\",") || p.contains("DATUM[\"D_CHINA_2000\","))
        && p.contains("298.257222101")
        && p.contains("PRIMEM[\"GREENWICH\",0")
        && (p.ends_with("AUTHORITY[\"EPSG\",\"4490\"]]") || !p.contains("AUTHORITY[")) {
        return Ok("EPSG:4490");
    }
    // 只接受顶层 authority；内嵌地理坐标系的4326不能代表投影坐标系。
    let authority = if p.ends_with("AUTHORITY[\"EPSG\",\"4326\"]]") {
        Some("EPSG:4326")
    } else if p.ends_with("AUTHORITY[\"EPSG\",\"3857\"]]") {
        Some("EPSG:3857")
    } else {
        None
    };
    let wgs = p.contains("DATUM[\"WGS_1984\",")
        || p.contains("DATUM[\"WGS84\",")
        || p.contains("DATUM[\"WORLDGEODETICSYSTEM1984\",");
    if wgs {
        if let Some(code) = authority {
            if (code == "EPSG:4326" && p.starts_with("GEOGCS["))
                || (code == "EPSG:3857" && p.starts_with("PROJCS["))
            {
                return Ok(code);
            }
        }
    }
    Err("PRJ无法严格识别为EPSG:4326/4490/3857，请明确指定已核实的crs或预先转换".into())
}
fn read(path: &Path) -> Result<Vec<u8>, String> {
    let mut file = fs::File::open(path).map_err(|e| e.to_string())?;
    let metadata = file.metadata().map_err(|_| "读取元数据失败")?;
    if !metadata.is_file() || metadata.len() > MAX_BYTES {
        return Err("文件必须小于100MB".into());
    }
    let mut bytes = Vec::new();
    let mut block = [0u8; 64 * 1024];
    loop {
        crate::analysis_runtime::checkpoint()?;
        let n = file.read(&mut block).map_err(|e| e.to_string())?;
        if n == 0 { break; }
        if bytes.len() as u64 + n as u64 > MAX_BYTES { return Err("文件必须小于100MB".into()); }
        bytes.extend_from_slice(&block[..n]);
    }
    Ok(bytes)
}
/// 来源坐标系与工作几何分离，不占用或覆盖用户属性及 GeoJSON foreign members。
#[derive(Debug)]
pub struct LoadedVector {
    pub features: Vec<Value>,
    pub source_crs: String,
    pub working_crs: &'static str,
}

pub fn load(path: &str, args: &Value) -> Result<Vec<Value>, String> {
    Ok(load_with_metadata(path, args)?.features)
}

fn declared_geojson_crs(v: &Value) -> Result<Option<&'static str>, String> {
    let Some(crs) = v.get("crs") else { return Ok(None); };
    let name = if crs["type"] == "name" { crs["properties"]["name"].as_str() } else { None };
    let name = name.ok_or("GeoJSON坐标系标记无效或不支持")?.to_ascii_uppercase();
    let code = name.strip_prefix("EPSG:")
        .or_else(|| name.strip_prefix("URN:OGC:DEF:CRS:EPSG:").and_then(|tail| tail.split_once(':').filter(|(_, code)| !code.contains(':')).map(|(_, code)| code)))
        .or_else(|| name.strip_prefix("HTTP://WWW.OPENGIS.NET/DEF/CRS/EPSG/0/"))
        .or_else(|| name.strip_prefix("HTTPS://WWW.OPENGIS.NET/DEF/CRS/EPSG/0/"));
    Ok(Some(match code {
        Some("4326") => "EPSG:4326", Some("4490") => "EPSG:4490", Some("3857") => "EPSG:3857",
        _ if name == "URN:OGC:DEF:CRS:OGC:1.3:CRS84" || name == "OGC:CRS84" => "EPSG:4326",
        _ => return Err("GeoJSON坐标系标记无效或不支持".into()),
    }))
}

/// 只遍历 GeoJSON 语义节点，业务 properties 和其他 foreign members 必须原样保留。
fn normalize_geojson_metadata(v: &mut Value, source_crs: &str) -> Result<(), String> {
    if let Some(declared) = declared_geojson_crs(v)? {
        if declared != source_crs { return Err("GeoJSON嵌套crs标记与来源坐标系冲突，不支持混合坐标系".into()); }
    }
    match v["type"].as_str() {
        Some("FeatureCollection") => {
            if let Some(features) = v.get_mut("features").and_then(Value::as_array_mut) {
                for feature in features { normalize_geojson_metadata(feature, source_crs)?; }
            }
        }
        Some("Feature") => {
            if let Some(geometry) = v.get_mut("geometry") { normalize_geojson_metadata(geometry, source_crs)?; }
        }
        Some("GeometryCollection") => {
            if let Some(geometries) = v.get_mut("geometries").and_then(Value::as_array_mut) {
                for geometry in geometries { normalize_geojson_metadata(geometry, source_crs)?; }
            }
        }
        _ => {}
    }
    if let Some(object) = v.as_object_mut() {
        object.remove("bbox");
        object.remove("crs");
    }
    Ok(())
}

pub fn load_with_metadata(path: &str, args: &Value) -> Result<LoadedVector, String> {
    crate::reject_credentials_path(Path::new(path))?;
    // 解析实际文件位置，使 SHP 符号链接仍能找到目标文件组的配套文件。
    let p = Path::new(path).canonicalize().map_err(|_| "文件不存在或不可访问")?;
    crate::reject_credentials_path(&p)?;
    crate::analysis_runtime::checkpoint()?;
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let bytes = if matches!(ext.as_str(), "json" | "geojson") { Vec::new() } else { read(&p)? };
    let mut source_crs = args["crs"].as_str().unwrap_or("EPSG:4326").to_owned();
    let mut features = match p
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "json" | "geojson" => {
            let mut v = read_geojson(&p)?;
            preserve_property_numbers(&mut v);
            let declared = declared_geojson_crs(&v)?;
            if let (Some(explicit), Some(declared)) = (args["crs"].as_str(), declared) {
                if explicit != declared { return Err("指定坐标系与GeoJSON crs标记冲突".into()); }
            }
            let crs = args["crs"].as_str().or(declared).unwrap_or("EPSG:4326");
            let crs = crs.to_owned();
            source_crs = crs.clone();
            normalize_geojson_metadata(&mut v, &crs)?;
            let mut out = match v["type"].as_str() {
                Some("FeatureCollection") => {
                    let features = v["features"].as_array().ok_or("缺少features")?;
                    if features.len() > 100_000 {
                        return Err("最多100000要素".into());
                    }
                    match v["features"].take() {
                        Value::Array(features) => features,
                        _ => unreachable!(),
                    }
                }
                Some("Feature") => vec![v],
                _ => return Err("需要Feature或FeatureCollection".into()),
            };
            let mut budget = CoordinateBudget::default();
            for feature in &out { budget.add(&feature["geometry"])?; }
            transform(&mut out, &crs)?;
            out
        }
        "csv" => csv_features(&bytes, args)?,
        "shp" => {
            let mut parts = HashMap::new();
            let mut total = bytes.len() as u64;
            if total > MAX_BYTES {
                return Err("SHP文件组大小超过100MB".into());
            }
            parts.insert("shp".into(), bytes);
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            if let Some(dir) = p.parent() {
                if let Ok(entries) = std::fs::read_dir(dir) {
                    for entry in entries.flatten() {
                        let q = entry.path();
                        if !q.is_file() {
                            continue;
                        }
                        let Some(entry_stem) = q.file_stem().and_then(|s| s.to_str()) else {
                            continue;
                        };
                        if !entry_stem.eq_ignore_ascii_case(stem) {
                            continue;
                        }
                        let Some(ext) = q.extension().and_then(|s| s.to_str()) else {
                            continue;
                        };
                        let ext = ext.to_ascii_lowercase();
                        if !matches!(ext.as_str(), "shx" | "dbf" | "prj" | "cpg")
                            || parts.contains_key(&ext)
                        {
                            continue;
                        }
                        let part = read(&q)?;
                        total += part.len() as u64;
                        if total > MAX_BYTES {
                            return Err("SHP文件组大小超过100MB".into());
                        }
                        parts.insert(ext, part);
                    }
                }
            }
            let loaded = shp_features(parts, args)?;
            source_crs = loaded.source_crs;
            loaded.features
        }
        "zip" => {
            let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| "无效ZIP")?;
            let mut parts = HashMap::new();
            let mut stem = None;
            let mut total = 0u64;
            for i in 0..zip.len() {
                crate::analysis_runtime::checkpoint()?;
                let mut f = zip.by_index(i).map_err(|e| e.to_string())?;
                let Some(q) = f.enclosed_name() else {
                    return Err("ZIP含越界路径".into());
                };
                let ext = q
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if ["shp", "shx", "dbf", "prj", "cpg"].contains(&ext.as_str()) {
                    let key = q.with_extension("");
                    if let Some(s) = &stem {
                        if *s != key {
                            return Err("ZIP只能包含一组SHP".into());
                        }
                    } else {
                        stem = Some(key)
                    }
                    total = total.checked_add(f.size()).ok_or("解压大小超过100MB")?;
                    if total > MAX_BYTES {
                        return Err("解压大小超过100MB".into());
                    }
                    let mut b = Vec::new();
                    f.by_ref()
                        .take(MAX_BYTES + 1)
                        .read_to_end(&mut b)
                        .map_err(|e| e.to_string())?;
                    if b.len() as u64 > MAX_BYTES {
                        return Err("解压大小超过100MB".into());
                    }
                    if parts.insert(ext, b).is_some() {
                        return Err("ZIP包含重复配套文件".into());
                    }
                }
            }
            let loaded = shp_features(parts, args)?;
            source_crs = loaded.source_crs;
            loaded.features
        }
        _ => return Err("仅支持GeoJSON、CSV、SHP及SHP ZIP".into()),
    };
    if features.len() > 100_000 {
        return Err("最多100000要素".into());
    }
    let mut budget = CoordinateBudget::default();
    for f in &mut features {
        crate::analysis_runtime::checkpoint()?;
        budget.add(&f["geometry"])?;
        if f["type"] != "Feature" {
            return Err("无效Feature".into());
        }
        if f.get("geometry").is_none() {
            return Err("Feature缺少geometry".into());
        }
        if !f
            .get("properties")
            .is_some_and(|p| p.is_null() || p.is_object())
        {
            return Err("Feature属性必须为对象或null".into());
        }
        validate_geometry(&f["geometry"])?;
    }
    Ok(LoadedVector { features, source_crs, working_crs: "EPSG:4326" })
}
fn csv_features(bytes: &[u8], args: &Value) -> Result<Vec<Value>, String> {
    let mut r = csv::Reader::from_reader(bytes);
    let headers = r.headers().map_err(|e| e.to_string())?.clone();
    let mut names = std::collections::HashSet::new();
    for h in &headers {
        if h.is_empty() || !names.insert(h) {
            return Err("CSV列名为空或重复，无法可靠映射".into());
        }
    }
    for key in ["wktField", "xField", "yField"] {
        if let Some(name) = args[key].as_str() {
            if !headers.iter().any(|h| h == name) {
                return Err(format!("指定的{key}列不存在"));
            }
        }
    }
    if args["wktField"].is_string() && (args["xField"].is_string() || args["yField"].is_string()) {
        return Err("wktField不能与xField/yField同时指定".into());
    }
    let find = |key: &str, names: &[&str]| {
        args[key]
            .as_str()
            .and_then(|n| headers.iter().position(|h| h == n))
            .or_else(|| {
                headers
                    .iter()
                    .position(|h| names.contains(&h.to_ascii_lowercase().as_str()))
            })
    };
    let w = if args["xField"].is_string() || args["yField"].is_string() {
        None
    } else {
        find("wktField", &["wkt", "geometry"])
    };
    let x = find("xField", &["x", "lon", "longitude"]);
    let y = find("yField", &["y", "lat", "latitude"]);
    let mut out = Vec::new();
    let mut budget = CoordinateBudget::default();
    for row in r.records() {
        crate::analysis_runtime::checkpoint()?;
        let row = row.map_err(|e| e.to_string())?;
        let g = if let Some(i) = w {
            let parsed: wkt::Wkt<f64> = row[i].parse().map_err(|_| "无效WKT")?;
            wkt_geometry(&parsed)?
        } else {
            let (i, j) = (
                x.ok_or("CSV缺少xField或wktField")?,
                y.ok_or("CSV缺少yField")?,
            );
            json!({"type":"Point","coordinates":[row[i].parse::<f64>().map_err(|_|"无效X")?,row[j].parse::<f64>().map_err(|_|"无效Y")?]})
        };
        let props: serde_json::Map<String, Value> = headers
            .iter()
            .zip(row.iter())
            .filter(|(h, _)| Some(*h) != w.map(|i| &headers[i]))
            .map(|(h, v)| (h.into(), json!(v)))
            .collect();
        budget.add(&g)?;
        out.push(json!({"type":"Feature","geometry":g,"properties":props}));
        if out.len() > 100_000 {
            return Err("最多100000要素".into());
        }
    }
    transform(&mut out, args["crs"].as_str().unwrap_or("EPSG:4326"))?;
    Ok(out)
}
fn shp_features(mut parts: HashMap<String, Vec<u8>>, args: &Value) -> Result<LoadedVector, String> {
    let crs = if let Some(c) = args["crs"].as_str() {
        c.to_string()
    } else {
        let prj = String::from_utf8(parts.remove("prj").ok_or("SHP缺少PRJ，请明确提供crs")?)
            .map_err(|_| "无效PRJ")?;
        identify_prj(&prj)?.into()
    };
    let shp = parts.remove("shp").ok_or("缺少SHP")?;
    let dbf = parts.remove("dbf").ok_or("缺少DBF")?;
    reject_lossy_dbf_numbers(&dbf)?;
    let cpg = parts
        .remove("cpg")
        .map(|b| String::from_utf8_lossy(&b).trim().to_ascii_uppercase());
    let encoding = match cpg.as_deref() {
        Some("UTF-8" | "UTF8" | "65001") => Some(dbase::encoding_rs::UTF_8),
        Some("GBK" | "936" | "GB2312" | "GB18030") => Some(dbase::encoding_rs::GBK),
        Some(_) => return Err("不支持的CPG编码".into()),
        None => None,
    };
    let d = if let Some(e) = encoding {
        dbase::Reader::new_with_encoding(Cursor::new(dbf), dbase::encoding::EncodingRs::from(e))
    } else {
        dbase::Reader::new(Cursor::new(dbf))
    }
    .map_err(|e| e.to_string())?;
    let mut r = shapefile::Reader::new(
        shapefile::ShapeReader::new(Cursor::new(shp)).map_err(|e| e.to_string())?,
        d,
    );
    let mut out = Vec::new();
    let mut budget = CoordinateBudget::default();
    for record in r.iter_shapes_and_records() {
        crate::analysis_runtime::checkpoint()?;
        let (s, props) = record.map_err(|e| e.to_string())?;
        if props
            .as_ref()
            .values()
            .any(|v| matches!(v, dbase::FieldValue::DateTime(_)))
        {
            return Err("暂不支持DBF DateTime字段，请先转换".into());
        }
        if !matches!(
            s,
            shapefile::Shape::NullShape
                | shapefile::Shape::Point(_)
                | shapefile::Shape::Polyline(_)
                | shapefile::Shape::Polygon(_)
                | shapefile::Shape::Multipoint(_)
        ) {
            return Err("不支持Z/M或特殊几何".into());
        }
        let geom = if matches!(s, shapefile::Shape::NullShape) {
            Value::Null
        } else {
            let g: geo::Geometry<f64> = s.try_into().map_err(|_| "几何转换失败")?;
            serde_json::to_value(geojson::Geometry::new(geojson::Value::from(&g)))
                .map_err(|e| e.to_string())?
        };
        let properties: serde_json::Map<String, Value> = props
            .into_iter()
            .map(|(k, v)| {
                use dbase::FieldValue::*;
                let value = match v {
                    Character(v) => json!(v),
                    Numeric(v) => json!(v),
                    Logical(v) => json!(v),
                    Float(v) => json!(v),
                    Integer(v) => json!(v),
                    Currency(v) | Double(v) => json!(v),
                    Date(v) => v.map(|d| json!(d.to_string())).unwrap_or(Value::Null),
                    Memo(v) => json!(v),
                    DateTime(v) => json!(format!("{v:?}")),
                };
                (k, value)
            })
            .collect();
        budget.add(&geom)?;
        out.push(json!({"type":"Feature","geometry":geom,"properties":properties}));
        if out.len() > 100_000 {
            return Err("最多100000要素".into());
        }
    }
    transform(&mut out, &crs)?;
    Ok(LoadedVector { features: out, source_crs: crs, working_crs: "EPSG:4326" })
}
fn reject_lossy_dbf_numbers(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < 32 {
        return Err("DBF头不完整".into());
    }
    let header = u16::from_le_bytes([bytes[8], bytes[9]]) as usize;
    let record = u16::from_le_bytes([bytes[10], bytes[11]]) as usize;
    if header > bytes.len() || record == 0 {
        return Err("无效DBF头".into());
    }
    let mut offset = 1;
    let mut fields = vec![];
    let mut pos = 32;
    while pos + 32 <= header && bytes[pos] != 0x0d {
        let length = bytes[pos + 16] as usize;
        if matches!(bytes[pos + 11], b'N' | b'F') {
            fields.push((offset, length));
        }
        offset += length;
        pos += 32;
    }
    for row in bytes[header..].chunks(record) {
        if row.len() != record {
            break;
        }
        for (o, len) in &fields {
            let raw = row.get(*o..o + len).ok_or("无效DBF字段长度")?;
            let text = std::str::from_utf8(raw).map_err(|_| "无效数值字段")?.trim();
            if text.is_empty() || text.chars().all(|c| c == '*') {
                continue;
            }
            let mantissa = text.split(['e', 'E']).next().unwrap_or("");
            let significant = if mantissa.contains('.') {
                mantissa.trim_end_matches('0')
            } else {
                mantissa
            }
            .chars()
            .filter(|c| c.is_ascii_digit())
            .collect::<String>();
            if significant.trim_start_matches('0').len() > 15
                || text
                    .parse::<f64>()
                    .ok()
                    .is_some_and(|n| n.fract() == 0.0 && n.abs() > 9_007_199_254_740_991.0)
            {
                return Err("DBF包含超出安全精度的数值，请将该字段转换为文本再加载".into());
            }
        }
    }
    Ok(())
}
fn transform(features: &mut [Value], crs: &str) -> Result<(), String> {
    if !["EPSG:4326", "EPSG:4490", "EPSG:3857"].contains(&crs) {
        return Err("仅支持EPSG:4326/4490/3857".into());
    }
    if crs == "EPSG:3857" {
        fn walk(v: &mut Value) -> Result<(), String> {
            crate::analysis_runtime::checkpoint()?;
            let a = v.as_array_mut().ok_or("坐标必须为数组")?;
            if a.first().is_some_and(Value::is_number) {
                if ![2, 3].contains(&a.len()) {
                    return Err("仅支持二维或带高程XYZ坐标，不支持M/ZM".into());
                }
                if a.iter().any(|v| !v.as_f64().is_some_and(f64::is_finite)) {
                    return Err("坐标分量必须为有限数值".into());
                }
                let x = a[0].as_f64().ok_or("无效X")?;
                let y = a[1].as_f64().ok_or("无效Y")?;
                a[0] = json!(x / 6378137.0 * 180.0 / std::f64::consts::PI);
                a[1] = json!(
                    (2.0 * (y / 6378137.0).exp().atan() - std::f64::consts::FRAC_PI_2) * 180.0
                        / std::f64::consts::PI
                );
            } else {
                for child in a {
                    walk(child)?;
                }
            }
            Ok(())
        }
        for f in features {
            let geometry = f.get_mut("geometry").ok_or("Feature缺少geometry")?;
            if !geometry.is_null() {
                walk(
                    geometry
                        .get_mut("coordinates")
                        .ok_or("几何缺少coordinates")?,
                )?;
            }
        }
    }
    Ok(())
}
pub fn validate_geometry(g: &Value) -> Result<(), String> {
    if g.is_null() {
        return Ok(());
    }
    let kind = g
        .get("type")
        .and_then(Value::as_str)
        .ok_or("无效几何")?;
    if kind == "GeometryCollection" {
        return Err("暂不支持GeometryCollection".into());
    }
    fn check_pos(v: &Value) -> Result<(), String> {
        crate::analysis_runtime::checkpoint()?;
        let a = v.as_array().ok_or("坐标必须为数组")?;
        if ![2, 3].contains(&a.len()) {
            return Err("仅支持二维或带高程XYZ坐标，不支持M/ZM".into());
        }
        if a.iter().any(|v| !v.as_f64().is_some_and(f64::is_finite)) {
            return Err("坐标分量必须为有限数值".into());
        }
        let x = a[0].as_f64().ok_or("无效坐标")?;
        let y = a[1].as_f64().ok_or("无效坐标")?;
        if !x.is_finite() || !y.is_finite() || x.abs() > 180.0 || y.abs() > 90.0 {
            return Err("坐标超出WGS84范围".into());
        }
        Ok(())
    }
    fn check_depth(v: &Value, depth: usize) -> Result<(), String> {
        if depth == 0 {
            return check_pos(v);
        }
        let a = v.as_array().ok_or("坐标必须为数组")?;
        for item in a {
            check_depth(item, depth - 1)?;
        }
        Ok(())
    }
    let coords = g.get("coordinates").ok_or("无效几何")?;
    match kind {
        "Point" => check_pos(coords),
        "MultiPoint" | "LineString" => check_depth(coords, 1),
        "MultiLineString" | "Polygon" => check_depth(coords, 2),
        "MultiPolygon" => check_depth(coords, 3),
        _ => Err("无效几何".into()),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn loading_coordinate_budgets_reject_single_and_accumulated_geometry() {
        let point = json!([0, 0]);
        let geometry = json!({"type":"MultiPoint", "coordinates":vec![point.clone();MAX_FEATURE_COORDINATES]});
        let mut budget = CoordinateBudget::default();
        for _ in 0..2 { budget.add(&geometry).unwrap(); }
        assert!(budget.add(&json!({"type":"Point","coordinates":point})).unwrap_err().contains("累计"));
        let oversized = json!({"type":"MultiPoint", "coordinates":vec![json!([0,0]);MAX_FEATURE_COORDINATES+1]});
        assert!(CoordinateBudget::default().add(&oversized).unwrap_err().contains("单要素"));
    }

    #[test]
    fn reader_preserves_unordered_metadata_foreign_members_and_precise_properties() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stream.geojson");
        // 顶层 type 允许在 features 后面，来源 CRS 也允许后置。
        fs::write(&path, r#"{"features":[{"type":"Feature","geometry":{"type":"Point","coordinates":[0,0,3]},"properties":{"large":9007199254740993},"custom":{"crs":"keep"}}],"crs":{"type":"name","properties":{"name":"EPSG:3857"}},"type":"FeatureCollection"}"#).unwrap();
        let loaded = load_with_metadata(path.to_str().unwrap(), &json!({})).unwrap();
        assert_eq!(loaded.source_crs, "EPSG:3857");
        assert_eq!(loaded.features[0]["properties"]["large"], "9007199254740993");
        assert_eq!(loaded.features[0]["custom"]["crs"], "keep");
        assert_eq!(loaded.features[0]["geometry"]["coordinates"][2], 3);
        fs::write(&path, r#"{"type":"Feature","features":{"foreign":true},"geometry":null,"properties":{}}"#).unwrap();
        assert_eq!(load(path.to_str().unwrap(), &json!({})).unwrap()[0]["features"]["foreign"], true);
        fs::write(&path, r#"{"type":"FeatureCollection","features":[]} trailing"#).unwrap();
        assert!(load(path.to_str().unwrap(), &json!({})).is_err());
    }

    fn zip_entries(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in entries {
            archive.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            archive.write_all(bytes).unwrap();
        }
        archive.finish().unwrap().into_inner()
    }

    fn write_shp_group(dir: &Path) -> std::path::PathBuf {
        let feature = json!({"type":"Feature","geometry":{"type":"Point","coordinates":[116.4,39.9]},"properties":{"name":"北京","value":12.125}});
        let bytes = crate::shapefile_export::build_zip(&[feature], "points").unwrap();
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        for ext in ["shp", "shx", "dbf", "prj", "cpg"] {
            let name = format!("points.{ext}");
            let mut bytes = Vec::new();
            archive.by_name(&name).unwrap().read_to_end(&mut bytes).unwrap();
            fs::write(dir.join(name), bytes).unwrap();
        }
        dir.join("points.shp")
    }

    #[test]
    fn normalizes_geojson_spatial_metadata_without_touching_business_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("metadata.geojson");
        for crs in ["EPSG:3857", "EPSG:4326", "EPSG:4490"] {
            let declared = json!({"type":"name","properties":{"name":crs}});
            let x = if crs == "EPSG:3857" { 111319.49079327357 } else { 1.0 };
            let properties = json!({"crs":"business-crs","bbox":[8,9],"sourceCrs":"customer-value","nested":{"type":"Point","crs":"opaque","bbox":[0]}});
            let feature = json!({"type":"Feature","id":"point-1","crs":declared,"bbox":[x,0,3,x,0,3],"geometry":{"type":"Point","coordinates":[x,0,3],"bbox":[x,0,3,x,0,3],"crs":declared},"properties":properties,"sourceCrs":"foreign-member"});
            for collection in [false, true] {
                let document = if collection { json!({"type":"FeatureCollection","bbox":[x,0,x,0],"crs":declared,"features":[feature]}) } else { feature.clone() };
                fs::write(&path, document.to_string()).unwrap();
                let loaded = load_with_metadata(path.to_str().unwrap(), &json!({})).unwrap();
                assert_eq!(loaded.source_crs, crs);
                assert_eq!(loaded.working_crs, "EPSG:4326");
                let out = &loaded.features[0];
                assert!(out.get("crs").is_none());
                assert!(out.get("bbox").is_none());
                assert!(out["geometry"].get("crs").is_none());
                assert!(out["geometry"].get("bbox").is_none());
                assert!((out["geometry"]["coordinates"][0].as_f64().unwrap() - 1.0).abs() < 1e-8);
                assert_eq!(out["geometry"]["coordinates"][2], 3);
                assert_eq!(out["properties"], properties);
                assert_eq!(out["sourceCrs"], "foreign-member");
                assert_eq!(out["id"], "point-1");
                // 归一化产物再次读入时不再被旧投影标记转换第二次。
                fs::write(&path, out.to_string()).unwrap();
                assert_eq!(load(path.to_str().unwrap(), &json!({})).unwrap(), loaded.features);
            }
        }
    }

    #[test]
    fn rejects_conflicting_nested_crs_and_preserves_inheritance() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mixed.geojson");
        let projected = json!({"type":"name","properties":{"name":"EPSG:3857"}});
        let geographic = json!({"type":"name","properties":{"name":"EPSG:4326"}});
        let feature = json!({"type":"Feature","geometry":{"type":"Point","coordinates":[111319.49079327357,0,7]},"properties":{}});
        let mut inherited = json!({"type":"FeatureCollection","crs":projected,"features":[feature.clone()]});
        fs::write(&path, inherited.to_string()).unwrap();
        let out = load_with_metadata(path.to_str().unwrap(), &json!({})).unwrap();
        assert_eq!(out.source_crs, "EPSG:3857");
        assert!((out.features[0]["geometry"]["coordinates"][0].as_f64().unwrap() - 1.0).abs() < 1e-8);
        for geometry_level in [false, true] {
            let node = if geometry_level { &mut inherited["features"][0]["geometry"] } else { &mut inherited["features"][0] };
            node["crs"] = geographic.clone();
            fs::write(&path, inherited.to_string()).unwrap();
            assert!(load(path.to_str().unwrap(), &json!({})).unwrap_err().contains("混合坐标系"));
            inherited["features"][0] = feature.clone();
        }
        // 无顶层声明时默认 WGS84；不能从任一子节点猜测整个集合的 CRS。
        inherited.as_object_mut().unwrap().remove("crs");
        inherited["features"][0]["geometry"]["crs"] = projected;
        fs::write(&path, inherited.to_string()).unwrap();
        assert!(load(path.to_str().unwrap(), &json!({})).is_err());
        assert!(load(path.to_str().unwrap(), &json!({"crs":"EPSG:3857"})).is_ok());
        inherited["features"][0]["geometry"]["crs"] = json!({"type":"name","properties":{"name":"EPSG:9999"}});
        fs::write(&path, inherited.to_string()).unwrap();
        assert!(load(path.to_str().unwrap(), &json!({"crs":"EPSG:3857"})).is_err());
    }

    #[test]
    fn metadata_cleanup_handles_collection_nodes_but_not_property_objects() {
        let mut document = json!({"type":"FeatureCollection","bbox":[0],"features":[{"type":"Feature","bbox":[0],"geometry":{"type":"GeometryCollection","bbox":[0],"geometries":[{"type":"Point","bbox":[0],"coordinates":[1,2]}]},"properties":{"bbox":[5]}}]});
        normalize_geojson_metadata(&mut document, "EPSG:4326").unwrap();
        assert!(document.get("bbox").is_none());
        assert!(document["features"][0].get("bbox").is_none());
        let geometry = &document["features"][0]["geometry"];
        assert!(geometry.get("bbox").is_none());
        assert!(geometry["geometries"][0].get("bbox").is_none());
        assert_eq!(document["features"][0]["properties"], json!({"bbox":[5]}));
        // 元数据清理不扩大支持的几何类型。
        assert!(validate_geometry(geometry).is_err());
    }

    #[test]
    fn geojson_crs_metadata_and_override() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("point.geojson");
        for crs in ["EPSG:4326", "EPSG:4490", "EPSG:3857"] {
            let xy = if crs == "EPSG:3857" { json!([111319.49079327357,0]) } else { json!([1,0]) };
            let mut document = json!({"type":"Feature","geometry":{"type":"Point","coordinates":xy},"properties":{},"crs":{"type":"name","properties":{"name":format!("urn:ogc:def:crs:EPSG::{}", &crs[5..])}}});
            fs::write(&path, document.to_string()).unwrap();
            let out = load(path.to_str().unwrap(), &json!({})).unwrap();
            assert!((out[0]["geometry"]["coordinates"][0].as_f64().unwrap() - 1.0).abs() < 1e-8);
            if crs != "EPSG:4326" { assert!(load(path.to_str().unwrap(), &json!({"crs":"EPSG:4326"})).is_err()); }
            document.as_object_mut().unwrap().remove("crs");
            fs::write(&path, document.to_string()).unwrap();
            assert!((load(path.to_str().unwrap(), &json!({"crs":crs})).unwrap()[0]["geometry"]["coordinates"][0].as_f64().unwrap() - 1.0).abs() < 1e-8);
        }
        fs::write(&path, r#"{"type":"FeatureCollection","features":[],"crs":{"type":"name","properties":{"name":"EPSG:9999"}}}"#).unwrap();
        assert!(load(path.to_str().unwrap(), &json!({})).is_err());
    }
    #[test]
    fn projected_geojson_rejects_malformed_coordinates_without_panicking() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projected.geojson");
        for coordinates in [
            json!([1, "invalid"]),
            json!([1]),
            json!([1, 2, null]),
            json!([1, 2, 3, 4]),
            serde_json::from_str("[1,1e999]").unwrap(),
        ] {
            let feature = json!({"type":"Feature","geometry":{"type":"Point","coordinates":coordinates},"properties":{}});
            fs::write(&path, feature.to_string()).unwrap();
            assert!(load(path.to_str().unwrap(), &json!({"crs":"EPSG:3857"})).is_err());
        }
        let feature = json!({"type":"Feature","geometry":null,"properties":{}});
        fs::write(&path, feature.to_string()).unwrap();
        assert_eq!(
            load(path.to_str().unwrap(), &json!({"crs":"EPSG:3857"})).unwrap(),
            vec![feature]
        );
        for document in [
            json!({"type":"FeatureCollection","features":[1]}),
            json!({"type":"Feature","geometry":"invalid","properties":{}}),
            json!({"type":"Feature","properties":{}}),
            json!({"type":"Feature","geometry":null,"properties":1}),
        ] {
            fs::write(&path, document.to_string()).unwrap();
            for crs in ["EPSG:4326", "EPSG:3857"] {
                assert!(load(path.to_str().unwrap(), &json!({"crs":crs})).is_err());
            }
        }
    }
    #[test]
    fn rejects_combined_oversized_shapefile_group() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large.shp");
        fs::File::create(&path)
            .unwrap()
            .set_len(MAX_BYTES / 2 + 1)
            .unwrap();
        fs::File::create(path.with_extension("shx"))
            .unwrap()
            .set_len(MAX_BYTES / 2)
            .unwrap();
        assert_eq!(
            load(path.to_str().unwrap(), &json!({})).unwrap_err(),
            "SHP文件组大小超过100MB"
        );
    }
    #[test]
    fn three_crs_shapefile_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let feature = json!({"type":"Feature","geometry":{"type":"Point","coordinates":[116.4,39.9]},"properties":{"name":"北京"}});
        for crs in ["EPSG:4326", "EPSG:4490", "EPSG:3857"] {
            let bytes = crate::shapefile_export::build_zip_crs(&[feature.clone()], "points", crs).unwrap();
            let mut archive = zip::ZipArchive::new(std::io::Cursor::new(&bytes)).unwrap();
            let mut prj = String::new();
            archive.by_name("points.prj").unwrap().read_to_string(&mut prj).unwrap();
            assert_eq!(identify_prj(&prj).unwrap(), crs);
            let mut shape_bytes = Vec::new();
            archive.by_name("points.shp").unwrap().read_to_end(&mut shape_bytes).unwrap();
            let shapes = shapefile::ShapeReader::new(std::io::Cursor::new(shape_bytes)).unwrap().read().unwrap();
            if let shapefile::Shape::Point(point) = &shapes[0] {
                if crs == "EPSG:3857" {
                    assert!((point.x - 12957588.728337).abs() < 0.001);
                    assert!((point.y - 4851421.175183).abs() < 0.001);
                } else { assert_eq!((point.x, point.y), (116.4, 39.9)); }
            } else { panic!("Expected point"); }
            let path = dir.path().join("points.zip");
            fs::write(&path, bytes).unwrap();
            let out = load_with_metadata(path.to_str().unwrap(), &json!({})).unwrap();
            assert_eq!(out.source_crs, crs);
            assert_eq!(out.working_crs, "EPSG:4326");
            let xy = &out.features[0]["geometry"]["coordinates"];
            assert!((xy[0].as_f64().unwrap() - 116.4).abs() < 1e-8);
            assert!((xy[1].as_f64().unwrap() - 39.9).abs() < 1e-8);
        }
        assert!(crate::shapefile_export::build_zip_crs(&[feature], "points", "EPSG:9999").is_err());
        let polar = json!({"type":"Feature","geometry":{"type":"Point","coordinates":[0,90]},"properties":{}});
        assert!(crate::shapefile_export::build_zip_crs(&[polar], "points", "EPSG:3857").is_err());
        assert_eq!(csv_features(b"x,y\n116.4,39.9", &json!({"crs":"EPSG:4490"})).unwrap()[0]["geometry"]["coordinates"], json!([116.4,39.9]));
    }
    #[test]
    fn rejects_ambiguous_prj_csv_and_geojson_crs() {
        assert!(identify_prj(
            "GEOGCS[\"custom3857\",DATUM[\"NAD83\",SPHEROID[\"GRS80\",6378137,298.257222101]]]"
        )
        .is_err());
        assert!(identify_prj("PROJCS[\"custom\",GEOGCS[\"WGS 84\",DATUM[\"WGS_1984\",SPHEROID[\"WGS84\",6378137,298.257223563]],AUTHORITY[\"EPSG\",\"4326\"]]]").is_err());
        assert!(csv_features(b"x,y,x\n1,2,3", &json!({})).is_err());
        assert!(csv_features(b"x,y\n1,2", &json!({"xField":"missing"})).is_err());
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("f.geojson");
        fs::write(&p, r#"{"type":"FeatureCollection","features":[]}"#).unwrap();
        assert!(load(
            p.to_str().unwrap(),
            &json!({"crs":"EPSG:9999"})
        )
        .is_err());
    }
    #[test]
    fn preserves_high_precision_nested_properties() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("f.geojson");
        fs::write(&p,r#"{"type":"Feature","geometry":{"type":"Point","coordinates":[1,2]},"properties":{"id":9007199254740993,"decimal":1.1234567890123456789,"nested":[9007199254740993],"normal":1.25}}"#).unwrap();
        let f = load(p.to_str().unwrap(), &json!({})).unwrap();
        assert_eq!(f[0]["properties"]["id"], "9007199254740993");
        assert_eq!(f[0]["properties"]["decimal"], "1.1234567890123456789");
        assert_eq!(f[0]["properties"]["normal"], 1.25);
    }
    #[test]
    fn loads_csv_custom_fields_and_projection() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("points.csv");
        fs::write(&p, "east,north,name\n111319.49079327357,0,北京\n").unwrap();
        let f = load(
            p.to_str().unwrap(),
            &json!({"xField":"east","yField":"north","crs":"EPSG:3857"}),
        )
        .unwrap();
        assert!((f[0]["geometry"]["coordinates"][0].as_f64().unwrap() - 1.).abs() < 1e-9);
        assert_eq!(f[0]["properties"]["name"], "北京");
        let loaded = load_with_metadata(p.to_str().unwrap(), &json!({"xField":"east","yField":"north","crs":"EPSG:3857"})).unwrap();
        assert_eq!(loaded.source_crs, "EPSG:3857");
        assert_eq!(loaded.working_crs, "EPSG:4326");
        assert_eq!(loaded.features, f);
    }
    #[test]
    fn reads_chinese_shp_zip() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("points.zip");
        let f = json!({"type":"Feature","geometry":{"type":"Point","coordinates":[116.4,39.9]},"properties":{"name":"北京","value":12.125}});
        let bytes = crate::shapefile_export::build_zip(&[f], "points").unwrap();
        fs::write(&p, bytes).unwrap();
        let out = load(p.to_str().unwrap(), &json!({})).unwrap();
        assert_eq!(out[0]["properties"]["name"], "北京");
        assert_eq!(out[0]["properties"]["value"], 12.125);
        assert_eq!(out[0]["geometry"]["coordinates"], json!([116.4, 39.9]));
    }
    #[test]
    fn loads_external_geojson_and_rejects_credentials_dir() {
        let dir = tempfile::tempdir().unwrap();
        let feature = json!({"type":"Feature","geometry":{"type":"Point","coordinates":[1,2]},"properties":{"name":"external"}});
        let p = dir.path().join("a.geojson");
        fs::write(&p, feature.to_string()).unwrap();
        assert_eq!(load(p.to_str().unwrap(), &json!({})).unwrap(), vec![feature.clone()]);
        let named_dir = dir.path().join("_credentials");
        fs::create_dir(&named_dir).unwrap();
        let p = named_dir.join("a.geojson");
        fs::write(&p, feature.to_string()).unwrap();
        assert!(load(p.to_str().unwrap(), &json!({})).is_err());
    }
    #[test]
    fn loads_external_wkt_csv_without_grants() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("points.csv");
        fs::write(&path, "label,shape\norigin,POINT Z (1 2 3)\n").unwrap();
        let out = load(path.to_str().unwrap(), &json!({"wktField":"shape"})).unwrap();
        assert_eq!(out[0]["geometry"]["coordinates"], json!([1.0, 2.0, 3.0]));
        assert_eq!(out[0]["properties"], json!({"label":"origin"}));
    }
    #[test]
    fn loads_external_shp_file_group_without_grants() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_shp_group(dir.path());
        let out = load(path.to_str().unwrap(), &json!({})).unwrap();
        assert_eq!(out[0]["geometry"]["coordinates"], json!([116.4, 39.9]));
        assert_eq!(out[0]["properties"]["name"], "北京");
        assert_eq!(out[0]["properties"]["value"], 12.125);
        fs::remove_file(path.with_extension("dbf")).unwrap();
        assert_eq!(load(path.to_str().unwrap(), &json!({})).unwrap_err(), "缺少DBF");
    }
    #[cfg(any(windows, unix))]
    #[test]
    fn symbolic_links_load_external_geojson_and_shp_file_group() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("data.geojson");
        let feature = json!({"type":"Feature","geometry":{"type":"Point","coordinates":[1,2]},"properties":{}});
        fs::write(&target, feature.to_string()).unwrap();
        let link = dir.path().join("data.geojson");
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&target, &link);
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&target, &link);
        if let Err(error) = linked {
            eprintln!("当前环境不能创建符号链接，跳过此用例：{error}");
            return;
        }
        assert_eq!(load(link.to_str().unwrap(), &json!({})).unwrap(), vec![feature]);

        let target = write_shp_group(outside.path());
        let link = dir.path().join("linked.shp");
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(&target, &link).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let out = load(link.to_str().unwrap(), &json!({})).unwrap();
        assert_eq!(out[0]["geometry"]["coordinates"], json!([116.4, 39.9]));
        assert_eq!(out[0]["properties"]["name"], "北京");
    }
    #[test]
    fn rejects_unsupported_invalid_and_oversized_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.txt");
        fs::write(&path, "{}").unwrap();
        assert_eq!(load(path.to_str().unwrap(), &json!({})).unwrap_err(), "仅支持GeoJSON、CSV、SHP及SHP ZIP");
        let path = dir.path().join("invalid.geojson");
        fs::write(&path, "not json").unwrap();
        assert_eq!(load(path.to_str().unwrap(), &json!({})).unwrap_err(), "无效GeoJSON");
        let path = dir.path().join("oversized.geojson");
        fs::File::create(&path).unwrap().set_len(MAX_BYTES + 1).unwrap();
        assert_eq!(load(path.to_str().unwrap(), &json!({})).unwrap_err(), "文件必须小于100MB");
    }
    #[test]
    fn loads_shp_zip_with_policy_neutral_directory_names() {
        let dir = tempfile::tempdir().unwrap();
        let feature = json!({"type":"Feature","geometry":{"type":"Point","coordinates":[116.4,39.9]},"properties":{"name":"北京"}});
        let source = crate::shapefile_export::build_zip(&[feature], "points").unwrap();
        let mut source = zip::ZipArchive::new(Cursor::new(source)).unwrap();
        let mut entries = Vec::new();
        for ext in ["shp", "shx", "dbf", "prj", "cpg"] {
            let mut bytes = Vec::new();
            source.by_name(&format!("points.{ext}")).unwrap().read_to_end(&mut bytes).unwrap();
            entries.push((format!("_credentials/points.{ext}"), bytes));
        }
        let entries: Vec<_> = entries.iter().map(|(name, bytes)| (name.as_str(), bytes.as_slice())).collect();
        let path = dir.path().join("points.zip");
        fs::write(&path, zip_entries(&entries)).unwrap();
        let out = load(path.to_str().unwrap(), &json!({})).unwrap();
        assert_eq!(out[0]["geometry"]["coordinates"], json!([116.4, 39.9]));
        assert_eq!(out[0]["properties"]["name"], "北京");
    }
    #[test]
    fn rejects_zip_traversal_and_oversized_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("unsafe.zip");
        fs::write(&path, zip_entries(&[("../points.shp", b"untrusted")])).unwrap();
        assert_eq!(load(path.to_str().unwrap(), &json!({})).unwrap_err(), "ZIP含越界路径");

        let mut bytes = zip_entries(&[("points.shp", b"untrusted")]);
        let central = bytes.windows(4).position(|part| part == b"PK\x01\x02").unwrap();
        // 在 ZIP 目录中声明超限解压大小，确认读取内容前就会拒绝。
        bytes[central + 24..central + 28].copy_from_slice(&((MAX_BYTES + 1) as u32).to_le_bytes());
        fs::write(&path, bytes).unwrap();
        assert_eq!(load(path.to_str().unwrap(), &json!({})).unwrap_err(), "解压大小超过100MB");
    }
    #[test]
    fn accepts_z_rejects_extra_and_outside() {
        let z: wkt::Wkt<f64> = "LINESTRING Z (1 2 5,3 4 7)".parse().unwrap();
        assert_eq!(wkt_geometry(&z).unwrap()["coordinates"], json!([[1.0,2.0,5.0],[3.0,4.0,7.0]]));
        let m: wkt::Wkt<f64> = "POINT M (1 2 7)".parse().unwrap();
        assert!(wkt_geometry(&m).is_err());
        assert!(validate_geometry(&json!({"type":"Point","coordinates":[1,2,3]})).is_ok());
        assert!(validate_geometry(&json!({"type":"Point","coordinates":[1,2,3,4]})).is_err());
        assert!(validate_geometry(&json!({"type":"Point","coordinates":[181,2]})).is_err());
    }

    #[test]
    fn rejects_credentials_ads_and_unc_paths_in_vector_loader() {
        let dir = tempfile::tempdir().unwrap();
        let cred = dir.path().join("_credentials");
        fs::create_dir(&cred).unwrap();
        let f = cred.join("p.geojson");
        fs::write(&f, r#"{"type":"Feature","geometry":{"type":"Point","coordinates":[1,2]},"properties":{}}"#).unwrap();
        assert!(load_with_metadata(f.to_str().unwrap(), &json!({})).is_err());
        assert!(load_with_metadata(r"\\attacker\share\p.geojson", &json!({})).is_err());
        assert!(load_with_metadata(r"C:\tmp\p.geojson:stream", &json!({})).is_err());
        assert!(load_with_metadata(&dir.path().join("_CREDE~1").join("p.geojson").to_string_lossy(), &json!({})).is_err());
    }

    mod vector_proptests {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(36))]
            #[test]
            fn geojson_crs_normalization_is_idempotent_and_preserves_properties_and_xyz(
                lon in -179.5f64..179.5f64,
                lat in -84.0f64..84.0f64,
                z in -1000.0f64..8848.0f64,
                crs_idx in 0usize..3,
                prop_label in "[a-zA-Z0-9_中文]{1,16}",
                prop_num in -1_000_000i64..1_000_000i64,
            ) {
                const CRS_LIST: [&str; 3] = ["EPSG:4326", "EPSG:4490", "EPSG:3857"];
                let crs = CRS_LIST[crs_idx];
                // Normalize signed zero so JSON formatting is canonical.
                let lon = if lon == 0.0 { 0.0 } else { (lon * 1e6).round() / 1e6 };
                let lat = if lat == 0.0 { 0.0 } else { (lat * 1e6).round() / 1e6 };
                let z = if z == 0.0 { 0.0 } else { (z * 1e3).round() / 1e3 };

                let (in_x, in_y) = if crs == "EPSG:3857" {
                    let x = lon * std::f64::consts::PI / 180.0 * 6378137.0;
                    let lat_rad = lat * std::f64::consts::PI / 180.0;
                    let y = ((std::f64::consts::FRAC_PI_4 + lat_rad / 2.0).tan().ln()) * 6378137.0;
                    (x, y)
                } else {
                    (lon, lat)
                };

                let props = json!({
                    "label": prop_label,
                    "count": prop_num,
                    "crs": "business-crs-field",
                    "bbox": [1, 2, 3, 4]
                });
                let doc = json!({
                    "type": "FeatureCollection",
                    "crs": {"type": "name", "properties": {"name": crs}},
                    "bbox": [in_x, in_y, in_x, in_y],
                    "features": [{
                        "type": "Feature",
                        "id": "f-1",
                        "crs": {"type": "name", "properties": {"name": crs}},
                        "bbox": [in_x, in_y, z, in_x, in_y, z],
                        "geometry": {
                            "type": "Point",
                            "crs": {"type": "name", "properties": {"name": crs}},
                            "bbox": [in_x, in_y, z, in_x, in_y, z],
                            "coordinates": [in_x, in_y, z]
                        },
                        "properties": props
                    }]
                });

                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("prop.geojson");
                fs::write(&path, doc.to_string()).unwrap();

                let first = load_with_metadata(path.to_str().unwrap(), &json!({})).unwrap();
                prop_assert_eq!(first.source_crs.as_str(), crs);
                prop_assert_eq!(first.working_crs, "EPSG:4326");
                let f1 = &first.features[0];
                prop_assert!(f1.get("crs").is_none());
                prop_assert!(f1.get("bbox").is_none());
                prop_assert!(f1["geometry"].get("crs").is_none());
                prop_assert!(f1["geometry"].get("bbox").is_none());
                prop_assert_eq!(&f1["properties"], &props);

                let out_x = f1["geometry"]["coordinates"][0].as_f64().unwrap();
                let out_y = f1["geometry"]["coordinates"][1].as_f64().unwrap();
                let out_z = f1["geometry"]["coordinates"][2].as_f64().unwrap();
                prop_assert_eq!(out_z.to_bits(), z.to_bits());
                if crs == "EPSG:3857" {
                    prop_assert!((out_x - lon).abs() < 1e-7);
                    prop_assert!((out_y - lat).abs() < 1e-7);
                } else {
                    prop_assert_eq!(out_x.to_bits(), lon.to_bits());
                    prop_assert_eq!(out_y.to_bits(), lat.to_bits());
                }

                // Second load of normalized output is bit-for-bit idempotent
                let normalized_doc = json!({"type": "FeatureCollection", "features": first.features});
                fs::write(&path, normalized_doc.to_string()).unwrap();
                let second = load_with_metadata(path.to_str().unwrap(), &json!({})).unwrap();
                prop_assert_eq!(second.source_crs.as_str(), "EPSG:4326");
                prop_assert_eq!(&second.features, &first.features);
                let c2 = second.features[0]["geometry"]["coordinates"].as_array().unwrap();
                prop_assert_eq!(c2[0].as_f64().unwrap().to_bits(), out_x.to_bits());
                prop_assert_eq!(c2[1].as_f64().unwrap().to_bits(), out_y.to_bits());
                prop_assert_eq!(c2[2].as_f64().unwrap().to_bits(), out_z.to_bits());
            }
        }
    }
}
