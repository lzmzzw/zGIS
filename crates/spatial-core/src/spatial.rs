//! Bounded planar spatial operations with XY/XYZ data preservation. Relations use longitude/latitude
//! coordinates; metric operations use local approximations except point nearest distances,
//! which use the WGS84 ellipsoid.
#[cfg(test)]
use crate::analyze;
use crate::registry::Operation;
use geo::{
    Area, BooleanOps, BoundingRect, Buffer, Centroid, ConvexHull, CoordsIter, Euclidean, Geometry,
    InteriorPoint, Intersects, Length, MultiPolygon, Relate, Simplify, Validation,
};
use rstar::{PointDistance, RTree, RTreeObject, AABB};
use serde_json::{json, Value};

use crate::input::MAX_ANALYSIS_FEATURES as MAX_FEATURES;
const MAX_VERTICES: usize = 1_000_000;
const MAX_PAIRS: usize = 1_000_000;
const MAX_METRIC_WORK_VERTICES: usize = 10_000_000;
const MAX_OUTPUT_BYTES: usize = 100 * 1024 * 1024;
#[cfg(not(target_arch = "wasm32"))]
const PAR_THRESHOLD: usize = 256;
#[cfg(not(target_arch = "wasm32"))]
const PAR_CHUNK_SIZE: usize = 256;

#[cfg(all(test, not(target_arch = "wasm32")))]
thread_local! {
    static FORCE_SEQUENTIAL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(not(target_arch = "wasm32"))]
fn use_parallel(len: usize) -> bool {
    if len < PAR_THRESHOLD {
        return false;
    }
    #[cfg(test)]
    if FORCE_SEQUENTIAL.with(std::cell::Cell::get) {
        return false;
    }
    true
}

#[cfg(not(target_arch = "wasm32"))]
enum ParOutcome<T> {
    Ok(T),
    Err(String),
    Aborted,
}

#[cfg(not(target_arch = "wasm32"))]
fn par_map_chunk<T, F>(range: std::ops::Range<usize>, f: F) -> Result<Vec<T>, String>
where
    T: Send,
    F: Fn(usize, &std::sync::atomic::AtomicBool) -> ParOutcome<T> + Sync,
{
    use rayon::prelude::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    let stop = AtomicBool::new(false);
    let outcomes: Vec<ParOutcome<T>> = range
        .into_par_iter()
        .map(|i| {
            if stop.load(Ordering::Relaxed) {
                return ParOutcome::Aborted;
            }
            match f(i, &stop) {
                ParOutcome::Ok(v) => ParOutcome::Ok(v),
                ParOutcome::Err(e) => {
                    stop.store(true, Ordering::Relaxed);
                    ParOutcome::Err(e)
                }
                ParOutcome::Aborted => ParOutcome::Aborted,
            }
        })
        .collect();
    let mut results = Vec::with_capacity(outcomes.len());
    let mut saw_aborted = false;
    for outcome in outcomes {
        match outcome {
            ParOutcome::Ok(v) => {
                if !saw_aborted {
                    results.push(v);
                }
            }
            ParOutcome::Err(e) => return Err(e),
            ParOutcome::Aborted => {
                saw_aborted = true;
            }
        }
    }
    if saw_aborted {
        return Err("几何引擎拒绝此数据，分析未完成；请先检查几何有效性".into());
    }
    Ok(results)
}

// Only overlapping envelopes consume the expensive relation/overlay budget.
struct IndexedBounds {
    id: usize,
    envelope: AABB<[f64; 2]>,
}
impl RTreeObject for IndexedBounds {
    type Envelope = AABB<[f64; 2]>;
    fn envelope(&self) -> Self::Envelope {
        self.envelope
    }
}
struct PairBudget(usize);
impl PairBudget {
    fn consume(&mut self) -> Result<(), String> {
        crate::checkpoint()?;
        self.0 += 1;
        if self.0 > MAX_PAIRS {
            return Err("实际空间候选对超过 1000000，请缩小输入范围；未返回截断结果".into());
        }
        Ok(())
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn consume_many(&mut self, count: usize) -> Result<(), String> {
        crate::checkpoint()?;
        self.0 = self.0.saturating_add(count);
        if self.0 > MAX_PAIRS {
            return Err("实际空间候选对超过 1000000，请缩小输入范围；未返回截断结果".into());
        }
        Ok(())
    }
}
struct SpatialIndex(RTree<IndexedBounds>);
impl SpatialIndex {
    fn new(bounds: &[Option<geo::Rect<f64>>]) -> Self {
        Self(RTree::bulk_load(
            bounds
                .iter()
                .enumerate()
                .filter_map(|(id, r)| {
                    r.map(|r| IndexedBounds {
                        id,
                        envelope: Self::envelope(r),
                    })
                })
                .collect(),
        ))
    }
    fn envelope(r: geo::Rect<f64>) -> AABB<[f64; 2]> {
        AABB::from_corners([r.min().x, r.min().y], [r.max().x, r.max().y])
    }
    fn candidates(
        &self,
        bounds: Option<geo::Rect<f64>>,
        budget: &mut PairBudget,
    ) -> Result<Vec<usize>, String> {
        self.query(bounds, None, budget)
    }
    fn candidates_after(
        &self,
        bounds: Option<geo::Rect<f64>>,
        after: usize,
        budget: &mut PairBudget,
    ) -> Result<Vec<usize>, String> {
        self.query(bounds, Some(after), budget)
    }
    // 存在性查询不需要稳定目标顺序；命中后立即停止，避免构造和排序完整候选集。
    fn any_candidate(
        &self,
        bounds: Option<geo::Rect<f64>>,
        budget: &mut PairBudget,
        mut matches: impl FnMut(usize) -> Result<bool, String>,
    ) -> Result<bool, String> {
        if let Some(r) = bounds {
            for entry in self.0.locate_in_envelope_intersecting(&Self::envelope(r)) {
                budget.consume()?;
                if matches(entry.id)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
    fn query(
        &self,
        bounds: Option<geo::Rect<f64>>,
        after: Option<usize>,
        budget: &mut PairBudget,
    ) -> Result<Vec<usize>, String> {
        let mut result = Vec::new();
        if let Some(r) = bounds {
            for entry in self.0.locate_in_envelope_intersecting(&Self::envelope(r)) {
                if after.is_some_and(|i| entry.id <= i) {
                    continue;
                }
                budget.consume()?;
                result.push(entry.id);
            }
        }
        // Keep target ordering independent of the R-tree implementation.
        result.sort_unstable();
        Ok(result)
    }
}

fn clean_geometries(source: &[Value], output_limit: usize) -> Result<Value, String> {
    if source.len() > MAX_FEATURES {
        return Err("图层超过 100000 个要素，请先缩小范围".into());
    }
    topology_preflight(source, MAX_VERTICES)?;
    let mut out = Vec::new();
    let mut budget = OutputBudget::new(output_limit);
    let mut removed = Vec::new();
    let mut removed_count = 0;
    for (i, f) in source.iter().enumerate() {
        crate::checkpoint()?;
        match decode(std::slice::from_ref(f), false) {
            Ok(_) => push_bounded(&mut out, &mut budget, f.clone())?,
            Err(reason) => {
                crate::checkpoint()?;
                if reason.contains("跨日期变更线") {
                    return Err(format!("要素 {i}: {reason}；属于能力限制，未清理任何要素"));
                }
                removed_count += 1;
                if removed.len() < 100 {
                    removed.push(json!({"featureIndex":i,"reason":reason}));
                }
            }
        }
    }
    let mut result = collection(out, false);
    result["analysis"] = json!({"inputCount":source.len(),"retainedCount":source.len()-removed_count,"removedCount":removed_count,"removed":removed,"removedPreviewLimit":100,"removedTruncated":removed_count>100,"policy":"remove_empty_or_invalid; preserve_valid_features"});
    Ok(result)
}

struct OutputBudget {
    vertices: usize,
    bytes: usize,
    limit: usize,
}
impl OutputBudget {
    fn new(limit: usize) -> Self {
        // Reserve more than the collection wrapper and optional metric metadata need.
        Self {
            vertices: 0,
            bytes: 256,
            limit,
        }
    }
    fn repeated_properties(&self, source: &Value, count: usize) -> Result<(), String> {
        let remaining = self.limit.saturating_sub(self.bytes);
        let bytes = json_size(&source["properties"], remaining)?;
        if bytes.saturating_mul(count) > remaining {
            return Err("结果超过 100 MiB；重复属性未复制，未返回截断结果".into());
        }
        Ok(())
    }
}
// Count serialized UTF-8 bytes without allocating a second copy of large properties.
fn json_size(value: &Value, limit: usize) -> Result<usize, String> {
    struct Counter {
        bytes: usize,
        limit: usize,
    }
    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let next = self.bytes.saturating_add(bytes.len());
            if next > self.limit {
                return Err(std::io::Error::other("结果超过 100 MiB"));
            }
            self.bytes = next;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter { bytes: 0, limit };
    serde_json::to_writer(&mut counter, value).map_err(|_| "结果超过 100 MiB；未返回截断结果")?;
    Ok(counter.bytes)
}
fn coordinate_count(v: &Value) -> usize {
    v.as_array()
        .map(|a| {
            if !a.is_empty() && a.iter().all(|v| !v.is_array()) {
                1
            } else {
                a.iter()
                    .map(coordinate_count)
                    .fold(0usize, usize::saturating_add)
            }
        })
        .unwrap_or(0)
}

fn parse_coord(
    v: &Value,
    dimension: &mut Option<usize>,
    vertices: &mut usize,
    min_x: &mut f64,
    max_x: &mut f64,
) -> Result<(geo::Coord<f64>, Option<f64>), String> {
    crate::checkpoint()?;
    let a = v.as_array().ok_or("坐标必须为 XY 或 XYZ 数组")?;
    if !matches!(a.len(), 2 | 3) {
        return Err("仅支持 XY/XYZ 坐标，不支持 M/ZM".into());
    }
    let z = if a.len() == 3 {
        let z = a[2]
            .as_f64()
            .filter(|n| n.is_finite())
            .ok_or("高程 Z 必须为有限数值")?;
        Some(z)
    } else {
        None
    };
    if dimension.is_some_and(|d| d != a.len()) {
        return Err("同一几何不能混合 XY 与 XYZ 坐标".into());
    }
    *dimension = Some(a.len());
    let x = a[0].as_f64().ok_or("非法坐标")?;
    let y = a[1].as_f64().ok_or("非法坐标")?;
    if !x.is_finite() || !y.is_finite() || x.abs() > 180.0 || y.abs() > 90.0 {
        return Err("坐标必须是有效 WGS84 经纬度".into());
    }
    *vertices = vertices.saturating_add(1);
    if *vertices > MAX_VERTICES {
        return Err("顶点总数超过 1000000".into());
    }
    if x < *min_x {
        *min_x = x;
    }
    if x > *max_x {
        *max_x = x;
    }
    Ok((geo::Coord { x, y }, z))
}

fn parse_ring(
    v: &Value,
    dimension: &mut Option<usize>,
    vertices: &mut usize,
    min_x: &mut f64,
    max_x: &mut f64,
) -> Result<geo::LineString<f64>, String> {
    let points = v.as_array().ok_or("面环坐标必须为数组")?;
    let mut coords = Vec::with_capacity(points.len());
    let mut first_z = None;
    let mut last_z = None;
    for (idx, p) in points.iter().enumerate() {
        let (c, z) = parse_coord(p, dimension, vertices, min_x, max_x)?;
        if idx == 0 {
            first_z = z;
        }
        last_z = z;
        coords.push(c);
    }
    if coords.len() < 4 || coords.first() != coords.last() || first_z != last_z {
        return Err("面环至少需要四个坐标且首尾必须相等".into());
    }
    Ok(geo::LineString(coords))
}

fn parse_polygon(
    v: &Value,
    dimension: &mut Option<usize>,
    vertices: &mut usize,
    min_x: &mut f64,
    max_x: &mut f64,
) -> Result<geo::Polygon<f64>, String> {
    let rings = v.as_array().ok_or("面坐标必须为数组")?;
    if rings.is_empty() {
        return Err("面缺少外环".into());
    }
    let mut iter = rings.iter();
    let exterior = parse_ring(iter.next().unwrap(), dimension, vertices, min_x, max_x)?;
    let mut interiors = Vec::with_capacity(rings.len().saturating_sub(1));
    for ring in iter {
        interiors.push(parse_ring(ring, dimension, vertices, min_x, max_x)?);
    }
    Ok(geo::Polygon::new(exterior, interiors))
}

fn decode(features: &[Value], allow_invalid: bool) -> Result<Vec<Geometry<f64>>, String> {
    if features.len() > MAX_FEATURES {
        return Err("图层超过 100000 个要素，请先缩小范围".into());
    }
    let mut vertices = 0usize;
    let mut out = Vec::with_capacity(features.len());
    for (i, f) in features.iter().enumerate() {
        crate::checkpoint()?;
        let value = f
            .get("geometry")
            .ok_or_else(|| format!("要素 {i} 缺少 geometry"))?;
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("要素 {i}: 缺少有效的 geometry.type"))?;
        if kind == "GeometryCollection" {
            return Err("不支持 GeometryCollection".into());
        }
        let coords_val = value.get("coordinates").unwrap_or(&Value::Null);
        let mut dim = None;
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let before_vertices = vertices;
        let geometry = match kind {
            "Point" => {
                let a = coords_val.as_array().ok_or("坐标必须为 XY 或 XYZ 数组")?;
                if a.is_empty() {
                    return Err(format!("要素 {i} 为空几何"));
                }
                let (c, _) = parse_coord(coords_val, &mut dim, &mut vertices, &mut min_x, &mut max_x)?;
                Geometry::Point(geo::Point(c))
            }
            "MultiPoint" => {
                let a = coords_val.as_array().ok_or("坐标必须为 XY 或 XYZ 数组")?;
                let mut pts = Vec::with_capacity(a.len());
                for item in a {
                    let (c, _) = parse_coord(item, &mut dim, &mut vertices, &mut min_x, &mut max_x)?;
                    pts.push(geo::Point(c));
                }
                Geometry::MultiPoint(geo::MultiPoint(pts))
            }
            "LineString" => {
                let a = coords_val.as_array().ok_or("坐标必须为 XY 或 XYZ 数组")?;
                let mut cs = Vec::with_capacity(a.len());
                for item in a {
                    let (c, _) = parse_coord(item, &mut dim, &mut vertices, &mut min_x, &mut max_x)?;
                    cs.push(c);
                }
                Geometry::LineString(geo::LineString(cs))
            }
            "MultiLineString" => {
                let lines = coords_val.as_array().ok_or("坐标必须为 XY 或 XYZ 数组")?;
                let mut out_lines = Vec::with_capacity(lines.len());
                for line in lines {
                    let a = line.as_array().ok_or("坐标必须为 XY 或 XYZ 数组")?;
                    let mut cs = Vec::with_capacity(a.len());
                    for item in a {
                        let (c, _) =
                            parse_coord(item, &mut dim, &mut vertices, &mut min_x, &mut max_x)?;
                        cs.push(c);
                    }
                    out_lines.push(geo::LineString(cs));
                }
                Geometry::MultiLineString(geo::MultiLineString(out_lines))
            }
            "Polygon" => Geometry::Polygon(parse_polygon(
                coords_val,
                &mut dim,
                &mut vertices,
                &mut min_x,
                &mut max_x,
            )?),
            "MultiPolygon" => {
                let polys = coords_val.as_array().ok_or("多面坐标必须为数组")?;
                let mut out_polys = Vec::with_capacity(polys.len());
                for poly in polys {
                    out_polys.push(parse_polygon(
                        poly,
                        &mut dim,
                        &mut vertices,
                        &mut min_x,
                        &mut max_x,
                    )?);
                }
                Geometry::MultiPolygon(MultiPolygon(out_polys))
            }
            other => return Err(format!("要素 {i}: 不支持的几何类型 {other}")),
        };
        if vertices == before_vertices {
            return Err(format!("要素 {i} 为空几何"));
        }
        if max_x - min_x > 180.0 {
            return Err("不支持跨日期变更线或跨度超过 180 度的几何".into());
        }
        if !allow_invalid && !geometry.is_valid() {
            return Err(format!("要素 {i} 几何无效，请先执行 topology_check"));
        }
        out.push(geometry);
    }
    Ok(out)
}
fn collection(features: Vec<Value>, metric: bool) -> Value {
    let mut v = json!({"type":"FeatureCollection","features":features});
    if metric {
        v["analysis"] = json!({"distanceModel":"local_equirectangular_approximation","units":"meters","geodesic":false});
    }
    v
}
fn feature(geometry: &Geometry<f64>, properties: Value) -> Value {
    json!({"type":"Feature","geometry":geojson::Geometry::new(geojson::Value::from(geometry)),"properties":properties})
}
fn derived_feature(source: &Value, geometry: Option<&Geometry<f64>>, properties: Value) -> Value {
    let elevations = geometry.map(|_| Elevations::from_geometry(&source["geometry"]));
    derived_with_elevations(source, geometry, properties, elevations.as_ref())
}
fn derived_with_elevations(
    source: &Value,
    geometry: Option<&Geometry<f64>>,
    properties: Value,
    elevations: Option<&Elevations>,
) -> Value {
    // Splitting a large source must not clone its entire geometry for each output.
    let mut result = Value::Object(
        source
            .as_object()
            .map(|o| {
                o.iter()
                    .filter(|(k, _)| {
                        k.as_str() != "properties"
                            && (geometry.is_none() || !matches!(k.as_str(), "geometry" | "bbox"))
                    })
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .unwrap_or_default(),
    );
    result["type"] = json!("Feature");
    result["properties"] = properties;
    if let Some(geometry) = geometry {
        result["geometry"] = json!(geojson::Geometry::new(geojson::Value::from(geometry)));
        if let Some(elevations) = elevations {
            elevations.apply(&mut result["geometry"]);
        }
        // An old feature bbox no longer describes the transformed geometry.
        if let Some(object) = result.as_object_mut() {
            object.remove("bbox");
        }
    }
    result
}

// Indexed by exact XY within this output's sources, never by unrelated layer features.
// Conflicting elevations at the same XY have no unique answer and become zero.
#[derive(Default)]
struct Elevations {
    xyz: bool,
    values: std::collections::HashMap<(u64, u64), Option<Value>>,
}
fn xy_key(x: f64, y: f64) -> (u64, u64) {
    // Treat negative and positive zero as the same horizontal coordinate.
    (
        (if x == 0.0 { 0.0 } else { x }).to_bits(),
        (if y == 0.0 { 0.0 } else { y }).to_bits(),
    )
}
fn promote_xyz(coordinates: &mut Value) {
    if let Some(a) = coordinates.as_array_mut() {
        if a.first().is_some_and(Value::is_number) {
            if a.len() == 2 {
                a.push(json!(0));
            }
        } else {
            for item in a {
                promote_xyz(item);
            }
        }
    }
}
impl Elevations {
    fn for_overlay(
        source: &Value,
        target: Option<&Value>,
        a: &MultiPolygon<f64>,
        b: &MultiPolygon<f64>,
    ) -> Self {
        match target {
            Some(t) => Self::for_overlay_targets(source, std::slice::from_ref(&t), a, b),
            None => Self::for_overlay_targets(source, &[], a, b),
        }
    }
    fn for_overlay_targets(
        source: &Value,
        targets: &[&Value],
        a: &MultiPolygon<f64>,
        b: &MultiPolygon<f64>,
    ) -> Self {
        let mut result = Self::from_geometry(&source["geometry"]);
        if !targets.is_empty() {
            let mut target_elev = Self::default();
            for t in targets {
                if Self::has_z(&t["geometry"]["coordinates"]) {
                    target_elev.add(&t["geometry"]["coordinates"]);
                }
            }
            if target_elev.xyz {
                result.xyz = true;
                for (key, z) in target_elev.values {
                    result.values.entry(key).or_insert(z);
                }
            }
        }
        if result.xyz {
            result.quantize(a, b);
        }
        result
    }
    fn for_line_overlay(
        source: &Value,
        line: &geo::MultiLineString<f64>,
        mask: &MultiPolygon<f64>,
    ) -> Self {
        let mut result = Self::from_geometry(&source["geometry"]);
        if result.xyz {
            let points: Vec<_> = line
                .coords_iter()
                .chain(mask.coords_iter())
                .map(|c| [c.x, c.y])
                .collect();
            if !points.is_empty() {
                let adapter = i_float::adapter::FloatPointAdapter::<[f64; 2], f64>::with_iter(
                    points.iter(),
                );
                let originals: Vec<_> = result.values.iter().map(|(&k, v)| (k, v.clone())).collect();
                for ((x, y), z) in originals {
                    let raw = [f64::from_bits(x), f64::from_bits(y)];
                    let xy = adapter.int_to_float(&adapter.float_to_int(&raw));
                    let qkey = xy_key(xy[0], xy[1]);
                    if qkey != (x, y) {
                        result
                            .values
                            .entry(qkey)
                            .and_modify(|v| {
                                if v.as_ref().and_then(Value::as_f64)
                                    != z.as_ref().and_then(Value::as_f64)
                                {
                                    *v = None;
                                }
                            })
                            .or_insert(z);
                    }
                }
            }
        }
        result
    }
    fn quantize(&mut self, a: &MultiPolygon<f64>, b: &MultiPolygon<f64>) {
        // Use the same pinned i_float adapter as geo's BooleanOps. Original
        // vertices may move to its integer grid; no arbitrary nearest-point Z lookup.
        let points: Vec<_> = a
            .coords_iter()
            .chain(b.coords_iter())
            .map(|c| [c.x, c.y])
            .collect();
        if points.is_empty() {
            return;
        }
        let adapter =
            i_float::adapter::FloatPointAdapter::<[f64; 2], f64>::with_iter(points.iter());
        let prior = std::mem::take(&mut self.values);
        for ((x, y), z) in prior {
            let raw = [f64::from_bits(x), f64::from_bits(y)];
            let xy = adapter.int_to_float(&adapter.float_to_int(&raw));
            self.values
                .entry(xy_key(xy[0], xy[1]))
                .and_modify(|v| {
                    if v.as_ref().and_then(Value::as_f64) != z.as_ref().and_then(Value::as_f64) {
                        *v = None;
                    }
                })
                .or_insert(z);
        }
    }
    fn has_z(v: &Value) -> bool {
        v.as_array().is_some_and(|a| {
            if a.first().is_some_and(Value::is_number) {
                a.len() == 3
            } else {
                a.iter().any(Self::has_z)
            }
        })
    }
    fn from_geometry(geometry: &Value) -> Self {
        let mut result = Self::default();
        if Self::has_z(&geometry["coordinates"]) {
            result.add(&geometry["coordinates"]);
        }
        result
    }
    fn add(&mut self, coordinates: &Value) {
        let Some(a) = coordinates.as_array() else {
            return;
        };
        if a.first().is_some_and(Value::is_number) {
            self.xyz |= a.len() == 3;
            if let (Some(x), Some(y)) = (a[0].as_f64(), a[1].as_f64()) {
                let z = a.get(2).cloned().unwrap_or(json!(0));
                self.values
                    .entry(xy_key(x, y))
                    .and_modify(|prior| {
                        if prior.as_ref().and_then(Value::as_f64) != z.as_f64() {
                            *prior = None;
                        }
                    })
                    .or_insert(Some(z));
            }
        } else {
            for item in a {
                self.add(item);
            }
        }
    }
    fn apply(&self, geometry: &mut Value) {
        if self.xyz {
            self.apply_coordinates(&mut geometry["coordinates"]);
        }
    }
    fn apply_coordinates(&self, coordinates: &mut Value) {
        let Some(a) = coordinates.as_array_mut() else {
            return;
        };
        if a.first().is_some_and(Value::is_number) {
            let z = self
                .values
                .get(&xy_key(a[0].as_f64().unwrap(), a[1].as_f64().unwrap()))
                .and_then(Option::as_ref)
                .cloned()
                .unwrap_or(json!(0));
            a.truncate(2);
            a.push(z);
        } else {
            for item in a {
                self.apply_coordinates(item);
            }
        }
    }
}
fn polygon(g: &Geometry<f64>) -> Result<MultiPolygon<f64>, String> {
    match g {
        Geometry::Polygon(p) => Ok(MultiPolygon(vec![p.clone()])),
        Geometry::MultiPolygon(p) => Ok(p.clone()),
        _ => Err("此工具仅支持 Polygon/MultiPolygon".into()),
    }
}
fn relation(a: &Geometry<f64>, b: &Geometry<f64>, p: &str) -> bool {
    match p {
        "intersects" => a.intersects(b),
        "disjoint" => !a.intersects(b),
        "within" => a.relate(b).is_within(),
        "contains" => a.relate(b).is_contains(),
        "touches" => a.relate(b).is_touches(),
        _ => a.intersects(b),
    }
}
fn bounds_overlap(a: Option<geo::Rect<f64>>, b: Option<geo::Rect<f64>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => {
            a.min().x <= b.max().x
                && a.max().x >= b.min().x
                && a.min().y <= b.max().y
                && a.max().y >= b.min().y
        }
        _ => false,
    }
}
fn bounded_relation(
    a: &Geometry<f64>,
    b: &Geometry<f64>,
    p: &str,
    ab: Option<geo::Rect<f64>>,
    bb: Option<geo::Rect<f64>>,
) -> bool {
    if !bounds_overlap(ab, bb) {
        return p == "disjoint";
    }
    relation(a, b, p)
}
fn insert_unique_property(p: &mut serde_json::Map<String, Value>, key: &str, value: Value) {
    let mut k = key.to_string();
    while p.contains_key(&k) {
        k.push('_');
    }
    p.insert(k, value);
}
fn properties(f: &Value, key: &str, value: Value) -> Value {
    let mut p = f
        .get("properties")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    insert_unique_property(&mut p, key, value);
    Value::Object(p)
}

// 全层统一输出字段名，同时预留各要素原有空间关联元数据的实际字段名。
fn aggregation_fields(source: &[Value], metrics: &[crate::statistics::Metric]) -> Result<Vec<String>, String> {
    let mut occupied = std::collections::BTreeSet::new();
    for feature in source {
        crate::checkpoint()?;
        if let Some(properties) = feature["properties"].as_object() {
            occupied.extend(properties.keys().cloned());
            let mut join_key = "_zgis_join".to_string();
            while properties.contains_key(&join_key) {crate::checkpoint()?;join_key.push('_');}
            occupied.insert(join_key);
        } else {occupied.insert("_zgis_join".into());}
    }
    let mut fields=Vec::new();
    for metric in metrics {
        let mut field=metric.name.clone();
        while occupied.contains(&field) {crate::checkpoint()?;field.push('_');}
        occupied.insert(field.clone());fields.push(field);
    }
    Ok(fields)
}

fn without_id(mut f: Value) -> Value {
    if let Some(o) = f.as_object_mut() {
        o.remove("id");
    }
    f
}
// Compare numeric field values exactly across JSON spellings (1, 1.0, 1e0),
// without converting large integer identifiers through lossy f64.
fn group_key(value: &Value) -> Result<String, String> {
    Ok(match value {
        Value::Null => "null".into(),
        Value::Bool(v) => format!("bool:{v}"),
        Value::String(v) => format!("string:{}", serde_json::to_string(v).unwrap()),
        Value::Number(v) => {
            let text = v.to_string();
            let (sign, unsigned) = text
                .strip_prefix('-')
                .map(|s| ("-", s))
                .unwrap_or(("", text.as_str()));
            let mut pieces = unsigned.split(['e', 'E']);
            let coefficient = pieces.next().unwrap();
            let exponent: i64 = pieces
                .next()
                .unwrap_or("0")
                .parse()
                .map_err(|_| "分组字段数值指数超过支持范围")?;
            let decimals = coefficient
                .split_once('.')
                .map(|(_, s)| s.len())
                .unwrap_or(0);
            let digits = coefficient.replace('.', "");
            let digits = digits.trim_start_matches('0');
            if digits.is_empty() {
                "number:0".into()
            } else {
                let normalized = digits.trim_end_matches('0');
                let exponent = exponent
                    .checked_sub(decimals as i64)
                    .and_then(|e| e.checked_add((digits.len() - normalized.len()) as i64))
                    .ok_or("分组字段数值指数超过支持范围")?;
                format!("number:{sign}{normalized}e{exponent}")
            }
        }
        Value::Array(values) => format!(
            "array:{}",
            serde_json::to_string(
                &values
                    .iter()
                    .map(group_key)
                    .collect::<Result<Vec<_>, _>>()?
            )
            .unwrap()
        ),
        Value::Object(values) => format!(
            "object:{}",
            serde_json::to_string(
                &values
                    .iter()
                    .map(|(k, v)| Ok((k.clone(), group_key(v)?)))
                    .collect::<Result<std::collections::BTreeMap<_, _>, String>>()?
            )
            .unwrap()
        ),
    })
}
fn push_bounded(out: &mut Vec<Value>, budget: &mut OutputBudget, f: Value) -> Result<(), String> {
    crate::checkpoint()?;
    if out.len() >= MAX_FEATURES {
        return Err("结果超过 100000 个要素；未返回截断结果".into());
    }
    let vertices = budget
        .vertices
        .saturating_add(coordinate_count(&f["geometry"]["coordinates"]));
    if vertices > MAX_VERTICES {
        return Err("结果顶点总数超过 1000000；未返回截断结果".into());
    }
    let bytes = json_size(
        &f,
        budget.limit.saturating_sub(budget.bytes).saturating_sub(1),
    )?;
    budget.bytes = budget.bytes.saturating_add(bytes).saturating_add(1);
    budget.vertices = vertices;
    out.push(f);
    Ok(())
}
fn degenerate_hull(g: &Geometry<f64>) -> Geometry<f64> {
    let hull = g.convex_hull();
    if hull.unsigned_area() > 0.0 {
        Geometry::Polygon(hull)
    } else {
        let mut coords = hull.exterior().0.clone();
        coords.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
        coords.dedup();
        if coords.len() == 1 {
            Geometry::Point(geo::Point(coords[0]))
        } else {
            Geometry::LineString(geo::LineString(vec![coords[0], *coords.last().unwrap()]))
        }
    }
}
fn polygon_perimeter(p: &geo::Polygon<f64>) -> f64 {
    Euclidean.length(p.exterior())
        + p.interiors()
            .iter()
            .map(|r| Euclidean.length(r))
            .sum::<f64>()
}
fn perimeter(g: &Geometry<f64>) -> f64 {
    match g {
        Geometry::LineString(l) => Euclidean.length(l),
        Geometry::MultiLineString(ls) => ls.0.iter().map(|l| Euclidean.length(l)).sum(),
        Geometry::Polygon(p) => polygon_perimeter(p),
        Geometry::MultiPolygon(ps) => ps.0.iter().map(polygon_perimeter).sum(),
        _ => 0.0,
    }
}
fn unary_single_feature(
    operation: Operation,
    f: &Value,
    g: &Geometry<f64>,
    projection: Option<&Projection>,
    tolerance: Option<f64>,
) -> Result<Value, String> {
    if operation == Operation::GeometryAttributes {
        let projected = projection.unwrap().map(g, false);
        let mut p = f
            .get("properties")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        insert_unique_property(&mut p, "_zgis_area_m2", json!(projected.unsigned_area()));
        insert_unique_property(&mut p, "_zgis_length_m", json!(perimeter(&projected)));
        return Ok(derived_feature(f, None, Value::Object(p)));
    }
    let elevations = Elevations::from_geometry(&f["geometry"]);
    let part = match operation {
        Operation::Centroid => Geometry::Point(g.centroid().ok_or("无法计算质心")?),
        Operation::PointOnSurface => Geometry::Point(g.interior_point().ok_or("无法计算表面点")?),
        Operation::ConvexHull => degenerate_hull(g),
        Operation::Envelope => {
            let r = g.bounding_rect().ok_or("无法计算包络")?;
            if r.min() == r.max() {
                Geometry::Point(geo::Point(r.min()))
            } else if r.width() == 0.0 || r.height() == 0.0 {
                Geometry::LineString(geo::LineString(vec![r.min(), r.max()]))
            } else {
                Geometry::Polygon(r.to_polygon())
            }
        }
        Operation::Simplify => {
            let projection = projection.unwrap();
            let projected = projection.map(g, false);
            let tolerance = tolerance.unwrap();
            use geo::MapCoords;
            let originals: std::collections::HashMap<_, _> = g
                .coords_iter()
                .zip(projected.coords_iter())
                .map(|(raw, proj)| (xy_key(proj.x, proj.y), raw))
                .collect();
            let simplified = match projected {
                Geometry::LineString(l) => Geometry::LineString(l.simplify(tolerance)),
                Geometry::MultiLineString(l) => Geometry::MultiLineString(l.simplify(tolerance)),
                Geometry::Polygon(p) => Geometry::Polygon(p.simplify(tolerance)),
                Geometry::MultiPolygon(p) => Geometry::MultiPolygon(p.simplify(tolerance)),
                _ => return Err("简化仅支持线或面几何".into()),
            };
            simplified.map_coords(|c| originals[&xy_key(c.x, c.y)])
        }
        _ => return Err("未知单层工具".into()),
    };
    Ok(derived_with_elevations(
        f,
        Some(&part),
        f["properties"].clone(),
        Some(&elevations),
    ))
}

fn unary(
    operation: Operation,
    args: &Value,
    source: &[Value],
    geometries: &[Geometry<f64>],
    output_limit: usize,
) -> Result<Value, String> {
    let metric = matches!(
        operation,
        Operation::Simplify | Operation::GeometryAttributes
    );
    let tolerance = if operation == Operation::Simplify {
        Some(
            args["toleranceMeters"]
                .as_f64()
                .ok_or("toleranceMeters 必须 > 0 且 <= 100000")?,
        )
    } else {
        None
    };
    let projection = if metric {
        Some(Projection::new(geometries)?)
    } else {
        None
    };
    let mut out = Vec::new();
    let mut output_budget = OutputBudget::new(output_limit);
    let is_single_output_op = matches!(
        operation,
        Operation::Centroid
            | Operation::PointOnSurface
            | Operation::ConvexHull
            | Operation::Envelope
            | Operation::Simplify
            | Operation::GeometryAttributes
    );
    #[cfg(not(target_arch = "wasm32"))]
    if is_single_output_op && use_parallel(geometries.len()) {
        for chunk_start in (0..geometries.len()).step_by(PAR_CHUNK_SIZE) {
            let chunk_end = (chunk_start + PAR_CHUNK_SIZE).min(geometries.len());
            crate::checkpoint()?;
            let proj_ref = projection.as_ref();
            let chunk_out = par_map_chunk(chunk_start..chunk_end, |i, _| {
                match unary_single_feature(operation, &source[i], &geometries[i], proj_ref, tolerance)
                {
                    Ok(v) => ParOutcome::Ok(v),
                    Err(e) => ParOutcome::Err(e),
                }
            })?;
            for (offset, result) in chunk_out.into_iter().enumerate() {
                output_budget.repeated_properties(&source[chunk_start + offset], 1)?;
                push_bounded(&mut out, &mut output_budget, result)?;
            }
        }
        return Ok(collection(out, metric));
    }
    if is_single_output_op {
        for (i, g) in geometries.iter().enumerate() {
            crate::checkpoint()?;
            let f = &source[i];
            output_budget.repeated_properties(f, 1)?;
            let result = unary_single_feature(operation, f, g, projection.as_ref(), tolerance)?;
            push_bounded(&mut out, &mut output_budget, result)?;
        }
        return Ok(collection(out, metric));
    }
    for (i, g) in geometries.iter().enumerate() {
        crate::checkpoint()?;
        let f = &source[i];
        let elevations = Elevations::from_geometry(&f["geometry"]);
        let generated_count = match operation {
            Operation::MultipartToSingleparts => match g {
                Geometry::MultiPoint(p) => p.0.len(),
                Geometry::MultiLineString(p) => p.0.len(),
                Geometry::MultiPolygon(p) => p.0.len(),
                _ => 1,
            },
            Operation::ExtractVertices => match g {
                Geometry::Polygon(p) => g.coords_count().saturating_sub(1 + p.interiors().len()),
                Geometry::MultiPolygon(ps) => g
                    .coords_count()
                    .saturating_sub(ps.0.iter().map(|p| 1 + p.interiors().len()).sum()),
                _ => g.coords_count(),
            },
            _ => 1,
        };
        output_budget.repeated_properties(f, generated_count)?;
        let mut parts = Vec::new();
        match operation {
            Operation::MultipartToSingleparts => match g {
                Geometry::MultiPoint(ps) => parts.extend(ps.0.iter().copied().map(Geometry::Point)),
                Geometry::MultiLineString(ls) => {
                    parts.extend(ls.0.iter().cloned().map(Geometry::LineString))
                }
                Geometry::MultiPolygon(ps) => {
                    parts.extend(ps.0.iter().cloned().map(Geometry::Polygon))
                }
                _ => parts.push(g.clone()),
            },
            Operation::PolygonToLines => {
                let ps = polygon(g)?;
                let lines =
                    ps.0.iter()
                        .flat_map(|p| std::iter::once(p.exterior()).chain(p.interiors().iter()))
                        .cloned()
                        .collect();
                parts.push(Geometry::MultiLineString(geo::MultiLineString(lines)));
            }
            Operation::ExtractVertices => {
                let rings: Vec<(usize, Option<usize>, usize)> = match g {
                    Geometry::Polygon(p) => std::iter::once(p.exterior())
                        .chain(p.interiors().iter())
                        .enumerate()
                        .map(|(r, l)| (0, Some(r), l.0.len().saturating_sub(1)))
                        .collect(),
                    Geometry::MultiPolygon(ps) => ps
                        .0
                        .iter()
                        .enumerate()
                        .flat_map(|(part, p)| {
                            std::iter::once(p.exterior())
                                .chain(p.interiors().iter())
                                .enumerate()
                                .map(move |(r, l)| (part, Some(r), l.0.len().saturating_sub(1)))
                        })
                        .collect(),
                    Geometry::MultiLineString(ls) => {
                        ls.0.iter()
                            .enumerate()
                            .map(|(p, l)| (p, None, l.0.len()))
                            .collect()
                    }
                    Geometry::MultiPoint(ps) => {
                        (0..ps.0.len()).map(|p| (p, None, 1)).collect()
                    }
                    _ => vec![(0, None, g.coords_count())],
                };
                let raw = &f["geometry"]["coordinates"];
                let geom_type = f["geometry"]["type"].as_str().unwrap();
                let base_props = f
                    .get("properties")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                let extra_fields: Vec<(String, Value)> = f
                    .as_object()
                    .map(|o| {
                        o.iter()
                            .filter(|(k, _)| {
                                !matches!(k.as_str(), "type" | "id" | "geometry" | "properties" | "bbox")
                            })
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect()
                    })
                    .unwrap_or_default();
                for (part, ring, count) in rings {
                    for vertex in 0..count {
                        let coordinates = match geom_type {
                            "Point" => raw,
                            "MultiPoint" => &raw[part],
                            "LineString" => &raw[vertex],
                            "MultiLineString" => &raw[part][vertex],
                            "Polygon" => &raw[ring.unwrap()][vertex],
                            "MultiPolygon" => &raw[part][ring.unwrap()][vertex],
                            _ => unreachable!(),
                        };
                        let mut p = base_props.clone();
                        insert_unique_property(&mut p, "_zgis_part", json!(part));
                        insert_unique_property(&mut p, "_zgis_ring", json!(ring));
                        insert_unique_property(&mut p, "_zgis_vertex", json!(vertex));
                        let mut obj = serde_json::Map::with_capacity(3 + extra_fields.len());
                        for (k, v) in &extra_fields {
                            obj.insert(k.clone(), v.clone());
                        }
                        obj.insert("type".into(), json!("Feature"));
                        obj.insert(
                            "geometry".into(),
                            json!({"type": "Point", "coordinates": coordinates.clone()}),
                        );
                        obj.insert("properties".into(), Value::Object(p));
                        push_bounded(&mut out, &mut output_budget, Value::Object(obj))?;
                    }
                }
                continue;
            }
            _ => return Err("未知单层工具".into()),
        }
        for (part_index, part) in parts.into_iter().enumerate() {
            let mut result =
                derived_with_elevations(f, Some(&part), f["properties"].clone(), Some(&elevations));
            let raw = &f["geometry"]["coordinates"];
            if operation == Operation::MultipartToSingleparts {
                result["geometry"]["coordinates"] =
                    if f["geometry"]["type"].as_str().unwrap().starts_with("Multi") {
                        raw[part_index].clone()
                    } else {
                        raw.clone()
                    };
            } else if operation == Operation::PolygonToLines {
                result["geometry"]["coordinates"] = if f["geometry"]["type"] == "Polygon" {
                    raw.clone()
                } else {
                    Value::Array(
                        raw.as_array()
                            .unwrap()
                            .iter()
                            .flat_map(|p| p.as_array().unwrap().iter().cloned())
                            .collect(),
                    )
                };
            }
            push_bounded(
                &mut out,
                &mut output_budget,
                if operation == Operation::MultipartToSingleparts {
                    without_id(result)
                } else {
                    result
                },
            )?;
        }
    }
    Ok(collection(out, metric))
}

pub(crate) fn execute_operation(
    operation: crate::registry::Operation,
    args: &Value,
    source: &[Value],
    target: Option<&[Value]>,
) -> Result<Value, String> {
    execute_operation_inner(operation, args, source, target, false)
}

pub(crate) fn execute_operation_validated(
    operation: crate::registry::Operation,
    args: &Value,
    source: &[Value],
    target: Option<&[Value]>,
) -> Result<Value, String> {
    execute_operation_inner(operation, args, source, target, true)
}

fn preserves_validated_input_geometry(operation: Operation) -> bool {
    matches!(
        operation,
        Operation::ExtractByAttribute
            | Operation::SpatialQuery
            | Operation::SpatialJoin
            | Operation::Nearest
            | Operation::CountPoints
            | Operation::GeometryAttributes
            | Operation::CalculateField
            | Operation::TableJoin
    )
}

fn execute_operation_inner(
    operation: crate::registry::Operation,
    args: &Value,
    source: &[Value],
    target: Option<&[Value]>,
    validated_inputs: bool,
) -> Result<Value, String> {
    let name = operation.id();
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        crate::checkpoint()?;
        let result = analyze_registered(
            operation,
            args,
            source,
            target,
            MAX_OUTPUT_BYTES,
            validated_inputs,
        )?;
        crate::checkpoint()?;
        json_size(&result, MAX_OUTPUT_BYTES)?;
        let skip_post_validation = preserves_validated_input_geometry(operation)
            || (operation == Operation::FixGeometries
                && args.get("invalidPolicy").and_then(Value::as_str) == Some("keep"));
        if !skip_post_validation {
            if let Some(features) = result.get("features").and_then(Value::as_array) {
                // Validation is also inside the panic boundary: never publish unchecked output.
                decode(features, false).map_err(|e| {
                    if let Err(stop) = crate::checkpoint() {
                        return stop;
                    }
                    if name == "simplify" {
                        format!("简化结果未通过校验，请降低容差: {e}")
                    } else {
                        format!("分析结果未通过校验: {e}")
                    }
                })?;
            }
        }
        crate::checkpoint()?;
        Ok(result)
    }))
    .map_err(|_| "几何引擎拒绝此数据，分析未完成；请先检查几何有效性".to_string())?
}

#[cfg(test)]
fn analyze_inner(
    name: &str,
    args: &Value,
    source: &[Value],
    target: Option<&[Value]>,
    output_limit: usize,
) -> Result<Value, String> {
    let spec = crate::registry::find(name).ok_or("未知空间工具")?;
    spec.validate(args)?;
    analyze_registered(spec.operation, args, source, target, output_limit, false)
}

fn analyze_registered(
    operation: Operation,
    args: &Value,
    source: &[Value],
    target: Option<&[Value]>,
    output_limit: usize,
    validated_inputs: bool,
) -> Result<Value, String> {
    let predicate = match args.get("predicate") {
        Some(v) => v.as_str().ok_or("predicate 必须为字符串")?,
        None => crate::registry::DEFAULT_PREDICATE,
    };
    if operation == Operation::TopologyCheck {
        return topology(source);
    }
    if operation == Operation::CleanGeometries {
        return clean_geometries(source, output_limit);
    }
    if operation == Operation::FixGeometries {
        return fix_geometries(args, source, output_limit);
    }
    if operation == Operation::SpatialQuery && args.get("bbox").is_some() && target.is_some() {
        return Err("spatial_query 的 bbox 与 target 必须二选一".into());
    }
    if operation == Operation::FieldStatistics {
        if !validated_inputs {
            crate::input::validate_features(args, source, None)?;
        }
        decode(source, false)?;
        return crate::statistics::field_statistics(args, source);
    }
    if operation == Operation::SplitByAttribute {
        if !validated_inputs {
            crate::input::validate_features(args, source, None)?;
        }
        decode(source, false)?;
        return split_by_attribute_preview(args, source);
    }
    if operation == Operation::CalculateField {
        if !validated_inputs {
            crate::input::validate_features(args, source, None)?;
        }
        let geometries = decode(source, false)?;
        return calculate_field(args, source, &geometries, output_limit);
    }
    if operation == Operation::TableJoin {
        if !validated_inputs {
            crate::input::validate_features(args, source, target)?;
        }
        let target_features = target.ok_or("需要 target")?;
        decode(source, false)?;
        return table_join(args, source, target_features, output_limit);
    }
    if operation == Operation::ExtractByAttribute {
        if !validated_inputs {
            crate::input::validate_features(args, source, None)?;
        }
        decode(source, false)?;
        let indices = crate::attributes::matching_indices(&args["condition"], source)?;
        let mut output = Vec::new();
        let mut budget = OutputBudget::new(output_limit);
        for index in indices {
            crate::checkpoint()?;
            push_bounded(&mut output, &mut budget, source[index].clone())?;
        }
        return Ok(collection(output, false));
    }
    let s = decode(source, false)?;
    if matches!(
        operation,
        Operation::Centroid
            | Operation::PointOnSurface
            | Operation::ConvexHull
            | Operation::Envelope
            | Operation::MultipartToSingleparts
            | Operation::ExtractVertices
            | Operation::PolygonToLines
            | Operation::Simplify
            | Operation::GeometryAttributes
    ) {
        return unary(operation, args, source, &s, output_limit);
    }
    if operation == Operation::LayerSummary {
        let bounds = s.iter().filter_map(BoundingRect::bounding_rect).fold(
            None,
            |acc: Option<[f64; 4]>, r| {
                Some(match acc {
                    None => [r.min().x, r.min().y, r.max().x, r.max().y],
                    Some(a) => [
                        a[0].min(r.min().x),
                        a[1].min(r.min().y),
                        a[2].max(r.max().x),
                        a[3].max(r.max().y),
                    ],
                })
            },
        );
        let mut types = std::collections::BTreeMap::<String, usize>::new();
        let mut fields = std::collections::BTreeSet::new();
        for f in source {
            *types
                .entry(f["geometry"]["type"].as_str().unwrap_or("").into())
                .or_default() += 1;
            if let Some(p) = f["properties"].as_object() {
                fields.extend(p.keys().cloned());
            }
        }
        return Ok(
            json!({"featureCount":s.len(),"geometryTypes":types,"fields":fields,"bbox":bounds,"crs":"EPSG:4326"}),
        );
    }
    if operation == Operation::Buffer {
        let distance = args["distanceMeters"]
            .as_f64()
            .ok_or("distanceMeters 必须 > 0 且 <= 100000")?;
        let projection = Projection::new(&s)?;
        let mut work = OverlayBudget(0);
        let mut out = Vec::new();
        let mut output_budget = OutputBudget::new(output_limit);
        #[cfg(not(target_arch = "wasm32"))]
        if use_parallel(s.len()) {
            for chunk_start in (0..s.len()).step_by(PAR_CHUNK_SIZE) {
                let chunk_end = (chunk_start + PAR_CHUNK_SIZE).min(s.len());
                crate::checkpoint()?;
                for g in &s[chunk_start..chunk_end] {
                    work.vertices(g.coords_count().saturating_mul(64))?;
                }
                let chunk_out = par_map_chunk(chunk_start..chunk_end, |i, _| {
                    let projected = projection.map(&s[i], false);
                    let result = Geometry::MultiPolygon(projected.buffer(distance));
                    let feat = derived_feature(
                        &source[i],
                        Some(&projection.map(&result, true)),
                        source[i]["properties"].clone(),
                    );
                    ParOutcome::Ok(feat)
                })?;
                for feat in chunk_out {
                    push_bounded(&mut out, &mut output_budget, feat)?;
                }
            }
            return Ok(collection(out, true));
        }
        for (i, g) in s.iter().enumerate() {
            crate::checkpoint()?;
            work.vertices(g.coords_count().saturating_mul(64))?;
            let projected = projection.map(g, false);
            let result = Geometry::MultiPolygon(projected.buffer(distance));
            push_bounded(
                &mut out,
                &mut output_budget,
                derived_feature(
                    &source[i],
                    Some(&projection.map(&result, true)),
                    source[i]["properties"].clone(),
                ),
            )?;
        }
        return Ok(collection(out, true));
    }
    if operation == Operation::Dissolve {
        let group_by = match args.get("groupBy") {
            Some(v) => Some(v.as_str().ok_or("groupBy 必须是非空字符串")?),
            None => None,
        };
        let any_xyz = source
            .iter()
            .any(|f| Elevations::has_z(&f["geometry"]["coordinates"]));
        let mut groups = std::collections::BTreeMap::<
            String,
            (Value, Vec<(MultiPolygon<f64>, Elevations)>),
        >::new();
        for (i, g) in s.iter().enumerate() {
            crate::checkpoint()?;
            let value = if let Some(field) = group_by {
                source[i]["properties"]
                    .get(field)
                    .cloned()
                    .ok_or_else(|| format!("要素 {i} 缺少分组字段 {field}"))?
            } else {
                Value::Null
            };
            let key = group_key(&value)?;
            let group = groups.entry(key).or_insert_with(|| (value, Vec::new()));
            crate::checkpoint()?;
            let mut elevations = Elevations::default();
            if any_xyz {
                elevations.add(&source[i]["geometry"]["coordinates"]);
            }
            group.1.push((polygon(g)?, elevations));
        }
        let mut out = Vec::new();
        let mut output_budget = OutputBudget::new(output_limit);
        let mut work = OverlayBudget(0);
        for (_, (value, parts)) in groups {
            let count = parts.len();
            let (union, elevations) = balanced_union(parts, &mut work)?;
            if !union.0.is_empty() {
                let mut p = serde_json::Map::new();
                if let Some(field) = group_by {
                    p.insert(field.into(), value);
                }
                let mut f = feature(&Geometry::MultiPolygon(union), Value::Object(p));
                elevations.apply(&mut f["geometry"]);
                let p = properties(&f, "sourceCount", json!(count));
                push_bounded(&mut out, &mut output_budget, derived_feature(&f, None, p))?;
            }
        }
        return Ok(collection(out, false));
    }
    let aggregations = if operation == Operation::SpatialJoin {
        args.get("aggregations").map(crate::statistics::parse_metrics).transpose()?
    } else {None};
    let aggregation_fields = if let Some(metrics) = &aggregations {
        if !validated_inputs {
            crate::input::validate_features(args, source, target)?;
        }
        crate::statistics::validate_values(metrics, target.unwrap_or(&[]))?;
        aggregation_fields(source, metrics)?
    } else {
        Vec::new()
    };
    let mut t = decode(target.unwrap_or(&[]), false)?;
    if operation == Operation::Merge {
        if target.is_none() {
            return Err("需要 target".into());
        }
        if source.len().saturating_add(t.len()) > MAX_FEATURES {
            return Err("合并结果超过 100000 个要素".into());
        }
        let mut out = Vec::new();
        let mut output_budget = OutputBudget::new(output_limit);
        let xyz = source
            .iter()
            .chain(target.unwrap().iter())
            .any(|f| Elevations::from_geometry(&f["geometry"]).xyz);
        for f in source.iter().chain(target.unwrap().iter()) {
            output_budget.repeated_properties(f, 1)?;
            let mut result = without_id(f.clone());
            if xyz {
                promote_xyz(&mut result["geometry"]["coordinates"]);
            }
            push_bounded(&mut out, &mut output_budget, result)?;
        }
        return Ok(collection(out, false));
    }
    if operation == Operation::SpatialQuery {
        if let Some(b) = args.get("bbox") {
            let a = b.as_array().ok_or("bbox 必须有四个数值")?;
            let n: Vec<f64> = a
                .iter()
                .map(|v| v.as_f64().ok_or("bbox 必须为数值"))
                .collect::<Result<_, _>>()?;
            if n[0] >= n[2]
                || n[1] >= n[3]
                || n[0] < -180.0
                || n[2] > 180.0
                || n[1] < -90.0
                || n[3] > 90.0
                || n[2] - n[0] > 180.0
            {
                return Err("bbox 范围无效".into());
            }
            t.push(Geometry::Polygon(
                geo::Rect::new((n[0], n[1]), (n[2], n[3])).to_polygon(),
            ));
        }
    }
    if t.is_empty() {
        return Err("需要非空 target 或 bbox".into());
    }
    let all_points = s
        .iter()
        .chain(t.iter())
        .all(|g| matches!(g, Geometry::Point(_)));
    if ((operation == Operation::Nearest && !all_points)
        || (operation == Operation::SpatialJoin && predicate == "disjoint"))
        && s.len().saturating_mul(t.len()) > MAX_PAIRS
    {
        return Err("候选对超过 1000000，请缩小输入范围".into());
    }
    // 点最近邻只构建球面索引，不再同时保留未使用的二维包络索引。
    if operation == Operation::Nearest {
        nearest_work_preflight(&s, &t)?;
        let mut pair_budget = PairBudget(0);
        let mut out = Vec::new();
        let mut output_budget = OutputBudget::new(output_limit);
        use geo::{Distance, Geodesic};
        let point_index = all_points.then(|| {
            RTree::bulk_load(
                t.iter()
                    .enumerate()
                    .map(|(id, g)| {
                        let Geometry::Point(p) = g else {
                            unreachable!()
                        };
                        IndexedSpherePoint {
                            id,
                            xyz: unit_sphere(*p),
                        }
                    })
                    .collect(),
            )
        });
        #[cfg(not(target_arch = "wasm32"))]
        if use_parallel(s.len()) {
            use std::sync::atomic::Ordering;
            for chunk_start in (0..s.len()).step_by(PAR_CHUNK_SIZE) {
                let chunk_end = (chunk_start + PAR_CHUNK_SIZE).min(s.len());
                crate::checkpoint()?;
                let remaining_pairs = MAX_PAIRS.saturating_sub(pair_budget.0);
                let chunk_out = par_map_chunk(chunk_start..chunk_end, |i, stop| {
                    let g = &s[i];
                    let mut best: Option<(usize, f64, bool)> = None;
                    let mut local_evals = 0usize;
                    if let (Some(tree), Geometry::Point(a)) = (&point_index, g) {
                        let xyz = unit_sphere(*a);
                        for candidate in tree.nearest_neighbor_iter(&xyz) {
                            if local_evals & 63 == 0 && stop.load(Ordering::Relaxed) {
                                return ParOutcome::Aborted;
                            }
                            let lower = candidate.distance_2(&xyz).sqrt() * 6_335_000.;
                            if best.is_some_and(|(_, d, _)| lower > d + 1e-6) {
                                break;
                            }
                            local_evals += 1;
                            if local_evals > remaining_pairs {
                                return ParOutcome::Err(
                                    "实际空间候选对超过 1000000，请缩小输入范围；未返回截断结果"
                                        .into(),
                                );
                            }
                            let Geometry::Point(b) = &t[candidate.id] else {
                                unreachable!()
                            };
                            let distance = Geodesic.distance(*a, *b);
                            if best.is_none_or(|(id, d, _)| {
                                distance < d || (distance == d && candidate.id < id)
                            }) {
                                best = Some((candidate.id, distance, true));
                            }
                        }
                    } else {
                        for (j, b) in t.iter().enumerate() {
                            if local_evals & 63 == 0 && stop.load(Ordering::Relaxed) {
                                return ParOutcome::Aborted;
                            }
                            local_evals += 1;
                            if local_evals > remaining_pairs {
                                return ParOutcome::Err(
                                    "实际空间候选对超过 1000000，请缩小输入范围；未返回截断结果"
                                        .into(),
                                );
                            }
                            let (distance, geodesic) = match (g, b) {
                                (Geometry::Point(a), Geometry::Point(b)) => {
                                    (Geodesic.distance(*a, *b), true)
                                }
                                _ => {
                                    let projection =
                                        match Projection::from_geometries([g, b].into_iter()) {
                                            Ok(p) => p,
                                            Err(e) => return ParOutcome::Err(e),
                                        };
                                    (
                                        Euclidean.distance(
                                            &projection.map(g, false),
                                            &projection.map(b, false),
                                        ),
                                        false,
                                    )
                                }
                            };
                            if best.is_none_or(|(_, d, _)| distance < d) {
                                best = Some((j, distance, geodesic));
                            }
                        }
                    }
                    let Some((index, distance, geodesic)) = best else {
                        return ParOutcome::Err("目标为空".into());
                    };
                    let feat = derived_feature(
                        &source[i],
                        None,
                        properties(
                            &source[i],
                            "_zgis_nearest",
                            json!({"targetIndex":index,"distanceMeters":distance,"geodesic":geodesic,"distanceModel":if geodesic {"WGS84_ellipsoidal_geodesic"} else {"pair_local_equirectangular_approximation"}}),
                        ),
                    );
                    ParOutcome::Ok((feat, local_evals))
                })?;
                for (feat, local_evals) in chunk_out {
                    pair_budget.consume_many(local_evals)?;
                    push_bounded(&mut out, &mut output_budget, feat)?;
                }
            }
            let mut result = collection(out, false);
            result["analysis"] = json!({"distanceModel":if all_points {"WGS84_ellipsoidal_geodesic"} else {"point_geodesic_other_pair_local_approximation"},"units":"meters","geodesic":all_points,"exactDistanceEvaluations":pair_budget.0});
            return Ok(result);
        }
        for (i, g) in s.iter().enumerate() {
            crate::checkpoint()?;
            let mut best: Option<(usize, f64, bool)> = None;
            if let (Some(tree), Geometry::Point(a)) = (&point_index, g) {
                let xyz = unit_sphere(*a);
                for candidate in tree.nearest_neighbor_iter(&xyz) {
                    // Ellipsoid metric >= minimum WGS84 curvature radius times
                    // angular distance >= radius times unit-sphere chord length.
                    // 6,335,000 m is rounded DOWN from 6,335,439.327 m; the extra
                    // epsilon also prevents floating-point pruning of exact ties.
                    let lower = candidate.distance_2(&xyz).sqrt() * 6_335_000.;
                    if best.is_some_and(|(_, d, _)| lower > d + 1e-6) {
                        break;
                    }
                    pair_budget.consume()?;
                    let Geometry::Point(b) = &t[candidate.id] else {
                        unreachable!()
                    };
                    let distance = Geodesic.distance(*a, *b);
                    if best.is_none_or(|(id, d, _)| {
                        distance < d || (distance == d && candidate.id < id)
                    }) {
                        best = Some((candidate.id, distance, true));
                    }
                }
            } else {
                for (j, b) in t.iter().enumerate() {
                    pair_budget.consume()?;
                    let (distance, geodesic) = match (g, b) {
                        (Geometry::Point(a), Geometry::Point(b)) => {
                            (Geodesic.distance(*a, *b), true)
                        }
                        _ => {
                            let projection = Projection::from_geometries([g, b].into_iter())?;
                            (
                                Euclidean
                                    .distance(&projection.map(g, false), &projection.map(b, false)),
                                false,
                            )
                        }
                    };
                    if best.is_none_or(|(_, d, _)| distance < d) {
                        best = Some((j, distance, geodesic));
                    }
                }
            }
            let (index, distance, geodesic) = best.ok_or("目标为空")?;
            push_bounded(
                &mut out,
                &mut output_budget,
                derived_feature(
                    &source[i],
                    None,
                    properties(
                        &source[i],
                        "_zgis_nearest",
                        json!({"targetIndex":index,"distanceMeters":distance,"geodesic":geodesic,"distanceModel":if geodesic {"WGS84_ellipsoidal_geodesic"} else {"pair_local_equirectangular_approximation"}}),
                    ),
                ),
            )?;
        }
        let mut result = collection(out, false);
        result["analysis"] = json!({"distanceModel":if all_points {"WGS84_ellipsoidal_geodesic"} else {"point_geodesic_other_pair_local_approximation"},"units":"meters","geodesic":all_points,"exactDistanceEvaluations":pair_budget.0});
        return Ok(result);
    }
    let source_bounds: Vec<_> = s.iter().map(BoundingRect::bounding_rect).collect();
    let mut pair_budget = PairBudget(0);
    let mut relation_work = OverlayBudget(0);
    let mut out = Vec::new();
    let mut output_budget = OutputBudget::new(output_limit);
    if operation == Operation::CountPoints {
        let mut points = Vec::new();
        for g in &t {
            match g {
                Geometry::Point(p) => points.push(*p),
                Geometry::MultiPoint(ps) => points.extend(ps.0.iter().copied()),
                _ => return Err("目标图层仅支持 Point/MultiPoint".into()),
            }
        }
        let point_bounds: Vec<_> = points.iter().map(|p| Some(p.bounding_rect())).collect();
        let point_index = SpatialIndex::new(&point_bounds);
        #[cfg(not(target_arch = "wasm32"))]
        if use_parallel(s.len()) {
            use std::sync::atomic::Ordering;
            for chunk_start in (0..s.len()).step_by(PAR_CHUNK_SIZE) {
                let chunk_end = (chunk_start + PAR_CHUNK_SIZE).min(s.len());
                crate::checkpoint()?;
                let remaining_pairs = MAX_PAIRS.saturating_sub(pair_budget.0);
                let remaining_work = MAX_METRIC_WORK_VERTICES.saturating_sub(relation_work.0);
                let chunk_out = par_map_chunk(chunk_start..chunk_end, |i, stop| {
                    let g = &s[i];
                    if !matches!(g, Geometry::Polygon(_) | Geometry::MultiPolygon(_)) {
                        return ParOutcome::Err("此工具仅支持 Polygon/MultiPolygon".into());
                    }
                    let mut local_pairs = 0usize;
                    let mut local_work = 0usize;
                    let mut count = 0usize;
                    let vertices = g.coords_count();
                    if let Some(r) = source_bounds[i] {
                        for entry in point_index
                            .0
                            .locate_in_envelope_intersecting(&SpatialIndex::envelope(r))
                        {
                            if local_pairs & 63 == 0 && stop.load(Ordering::Relaxed) {
                                return ParOutcome::Aborted;
                            }
                            local_pairs += 1;
                            if local_pairs > remaining_pairs {
                                return ParOutcome::Err(
                                    "实际空间候选对超过 1000000，请缩小输入范围；未返回截断结果"
                                        .into(),
                                );
                            }
                            local_work = local_work.saturating_add(vertices.saturating_add(1));
                            if local_work > remaining_work {
                                return ParOutcome::Err(
                                    "空间计算累计处理顶点超过 10000000；未返回截断结果".into(),
                                );
                            }
                            let j = entry.id;
                            if bounds_overlap(source_bounds[i], point_bounds[j])
                                && g.intersects(&points[j])
                            {
                                count += 1;
                            }
                        }
                    }
                    let feat = derived_feature(
                        &source[i],
                        None,
                        properties(&source[i], "_zgis_point_count", json!(count)),
                    );
                    ParOutcome::Ok((feat, local_pairs, local_work))
                })?;
                for (feat, local_pairs, local_work) in chunk_out {
                    pair_budget.consume_many(local_pairs)?;
                    relation_work.vertices(local_work)?;
                    push_bounded(&mut out, &mut output_budget, feat)?;
                }
            }
            return Ok(collection(out, false));
        }
        for (i, g) in s.iter().enumerate() {
            crate::checkpoint()?;
            if !matches!(g, Geometry::Polygon(_) | Geometry::MultiPolygon(_)) {
                return Err("此工具仅支持 Polygon/MultiPolygon".into());
            }
            let candidates = point_index.candidates(source_bounds[i], &mut pair_budget)?;
            let mut count = 0;
            let vertices = g.coords_count();
            for j in candidates {
                relation_work.vertices(vertices.saturating_add(1))?;
                if bounds_overlap(source_bounds[i], point_bounds[j]) && g.intersects(&points[j]) {
                    count += 1;
                }
            }
            push_bounded(
                &mut out,
                &mut output_budget,
                derived_feature(
                    &source[i],
                    None,
                    properties(&source[i], "_zgis_point_count", json!(count)),
                ),
            )?;
        }
        return Ok(collection(out, false));
    }
    let target_bounds: Vec<_> = t.iter().map(BoundingRect::bounding_rect).collect();
    let target_index = SpatialIndex::new(&target_bounds);
    let mut overlay_budget = OverlayBudget(0);
    if matches!(
        operation,
        Operation::Intersection
            | Operation::Difference
            | Operation::SymmetricDifference
            | Operation::Union
    ) {
        let tp = t.iter().map(polygon).collect::<Result<Vec<_>, _>>()?;
        if operation == Operation::Intersection {
            let any_xyz = source
                .iter()
                .chain(target.unwrap().iter())
                .any(|f| Elevations::has_z(&f["geometry"]["coordinates"]));
            for (i, g) in s.iter().enumerate() {
                crate::checkpoint()?;
                for j in target_index.candidates(source_bounds[i], &mut pair_budget)? {
                    let b = &tp[j];
                    match g {
                        Geometry::Polygon(_) | Geometry::MultiPolygon(_) => {
                            let a = polygon(g)?;
                            overlay_budget.charge(&a, b)?;
                            let result = a.intersection(b);
                            if result.0.is_empty() {
                                continue;
                            }
                            let elevations =
                                Elevations::for_overlay(&source[i], Some(&target.unwrap()[j]), &a, b);
                            let mut f = derived_with_elevations(
                                &source[i],
                                Some(&Geometry::MultiPolygon(result)),
                                source[i]["properties"].clone(),
                                Some(&elevations),
                            );
                            if any_xyz {
                                promote_xyz(&mut f["geometry"]["coordinates"]);
                            }
                            merge_target_properties(&mut f, &target.unwrap()[j]);
                            push_bounded(&mut out, &mut output_budget, without_id(f))?;
                        }
                        Geometry::Point(_) | Geometry::MultiPoint(_) => {
                            let target_vertices = b.coords_count();
                            let kept = filter_point_geometry(&source[i], g, |pt| {
                                overlay_budget.vertices(target_vertices.saturating_add(1))?;
                                Ok(b.intersects(pt))
                            })?;
                            if let Some(mut f) = kept {
                                if any_xyz {
                                    promote_xyz(&mut f["geometry"]["coordinates"]);
                                }
                                merge_target_properties(&mut f, &target.unwrap()[j]);
                                push_bounded(&mut out, &mut output_budget, without_id(f))?;
                            }
                        }
                        Geometry::LineString(_) | Geometry::MultiLineString(_) => {
                            let mls = multi_line_string(g);
                            overlay_budget
                                .vertices(mls.coords_count().saturating_add(b.coords_count()))?;
                            let clipped = clean_clipped_lines(b.clip(&mls, false));
                            if clipped.0.is_empty() {
                                continue;
                            }
                            let out_geom = line_output_geometry(g, clipped);
                            let elevations = Elevations::for_line_overlay(&source[i], &mls, b);
                            let mut f = derived_with_elevations(
                                &source[i],
                                Some(&out_geom),
                                source[i]["properties"].clone(),
                                Some(&elevations),
                            );
                            if any_xyz {
                                promote_xyz(&mut f["geometry"]["coordinates"]);
                            }
                            merge_target_properties(&mut f, &target.unwrap()[j]);
                            push_bounded(&mut out, &mut output_budget, without_id(f))?;
                        }
                        _ => return Err("此工具仅支持点、线或面几何".into()),
                    }
                }
            }
        } else if operation == Operation::Difference {
            for (i, g) in s.iter().enumerate() {
                crate::checkpoint()?;
                let candidates = target_index.candidates(source_bounds[i], &mut pair_budget)?;
                if candidates.is_empty() {
                    push_bounded(&mut out, &mut output_budget, source[i].clone())?;
                    continue;
                }
                match g {
                    Geometry::Polygon(_) | Geometry::MultiPolygon(_) => {
                        let a = polygon(g)?;
                        let target_union = local_mask(&tp, &candidates, &mut overlay_budget)?;
                        overlay_budget.charge(&a, &target_union)?;
                        let result = a.difference(&target_union);
                        let elevations =
                            Elevations::for_overlay(&source[i], None, &a, &target_union);
                        if !result.0.is_empty() {
                            push_bounded(
                                &mut out,
                                &mut output_budget,
                                derived_with_elevations(
                                    &source[i],
                                    Some(&Geometry::MultiPolygon(result)),
                                    source[i]["properties"].clone(),
                                    Some(&elevations),
                                ),
                            )?;
                        }
                    }
                    Geometry::Point(_) | Geometry::MultiPoint(_) => {
                        let kept = filter_point_geometry(&source[i], g, |pt| {
                            let mut hit = false;
                            for &j in &candidates {
                                overlay_budget
                                    .vertices(tp[j].coords_count().saturating_add(1))?;
                                if tp[j].intersects(pt) {
                                    hit = true;
                                    break;
                                }
                            }
                            Ok(!hit)
                        })?;
                        if let Some(f) = kept {
                            push_bounded(&mut out, &mut output_budget, f)?;
                        }
                    }
                    Geometry::LineString(_) | Geometry::MultiLineString(_) => {
                        let mls = multi_line_string(g);
                        let mask = local_mask(&tp, &candidates, &mut overlay_budget)?;
                        overlay_budget
                            .vertices(mls.coords_count().saturating_add(mask.coords_count()))?;
                        let clipped = clean_clipped_lines(mask.clip(&mls, true));
                        if !clipped.0.is_empty() {
                            let out_geom = line_output_geometry(g, clipped);
                            let elevations =
                                Elevations::for_line_overlay(&source[i], &mls, &mask);
                            push_bounded(
                                &mut out,
                                &mut output_budget,
                                derived_with_elevations(
                                    &source[i],
                                    Some(&out_geom),
                                    source[i]["properties"].clone(),
                                    Some(&elevations),
                                ),
                            )?;
                        }
                    }
                    _ => return Err("此工具仅支持点、线或面几何".into()),
                }
            }
        } else {
            // SymmetricDifference or Union (Polygon x Polygon)
            let sp = s.iter().map(polygon).collect::<Result<Vec<_>, _>>()?;
            let any_xyz = matches!(operation, Operation::Union | Operation::SymmetricDifference)
                && source
                    .iter()
                    .chain(target.unwrap().iter())
                    .any(|f| Elevations::has_z(&f["geometry"]["coordinates"]));
            if operation == Operation::Union {
                // 1) A ∩ B
                for (i, a) in sp.iter().enumerate() {
                    crate::checkpoint()?;
                    for j in target_index.candidates(source_bounds[i], &mut pair_budget)? {
                        let b = &tp[j];
                        overlay_budget.charge(a, b)?;
                        let inter = a.intersection(b);
                        if inter.0.is_empty() {
                            continue;
                        }
                        let elevations =
                            Elevations::for_overlay(&source[i], Some(&target.unwrap()[j]), a, b);
                        let mut f = derived_with_elevations(
                            &source[i],
                            Some(&Geometry::MultiPolygon(inter)),
                            source[i]["properties"].clone(),
                            Some(&elevations),
                        );
                        if any_xyz {
                            promote_xyz(&mut f["geometry"]["coordinates"]);
                        }
                        merge_target_properties(&mut f, &target.unwrap()[j]);
                        push_bounded(&mut out, &mut output_budget, without_id(f))?;
                    }
                }
            }
            // 2) A \ B
            for (i, a) in sp.iter().enumerate() {
                crate::checkpoint()?;
                let candidates = target_index.candidates(source_bounds[i], &mut pair_budget)?;
                if candidates.is_empty() {
                    let mut f = source[i].clone();
                    if any_xyz {
                        promote_xyz(&mut f["geometry"]["coordinates"]);
                    }
                    push_bounded(
                        &mut out,
                        &mut output_budget,
                        if operation == Operation::Union {
                            without_id(f)
                        } else {
                            f
                        },
                    )?;
                    continue;
                }
                let target_union = local_mask(&tp, &candidates, &mut overlay_budget)?;
                overlay_budget.charge(a, &target_union)?;
                let result = a.difference(&target_union);
                let target_refs: Vec<&Value> =
                    candidates.iter().map(|&j| &target.unwrap()[j]).collect();
                let elevations =
                    Elevations::for_overlay_targets(&source[i], &target_refs, a, &target_union);
                if !result.0.is_empty() {
                    let mut f = derived_with_elevations(
                        &source[i],
                        Some(&Geometry::MultiPolygon(result)),
                        source[i]["properties"].clone(),
                        Some(&elevations),
                    );
                    if any_xyz {
                        promote_xyz(&mut f["geometry"]["coordinates"]);
                    }
                    push_bounded(
                        &mut out,
                        &mut output_budget,
                        if operation == Operation::Union {
                            without_id(f)
                        } else {
                            f
                        },
                    )?;
                }
            }
            // 3) B \ A
            let source_index = SpatialIndex::new(&source_bounds);
            for (i, b) in tp.iter().enumerate() {
                crate::checkpoint()?;
                let candidates = source_index.candidates(target_bounds[i], &mut pair_budget)?;
                if candidates.is_empty() {
                    let mut f = without_id(target.unwrap()[i].clone());
                    if any_xyz {
                        promote_xyz(&mut f["geometry"]["coordinates"]);
                    }
                    push_bounded(&mut out, &mut output_budget, f)?;
                    continue;
                }
                let source_union = local_mask(&sp, &candidates, &mut overlay_budget)?;
                overlay_budget.charge(b, &source_union)?;
                let result = b.difference(&source_union);
                let source_refs: Vec<&Value> = candidates.iter().map(|&j| &source[j]).collect();
                let elevations = Elevations::for_overlay_targets(
                    &target.unwrap()[i],
                    &source_refs,
                    b,
                    &source_union,
                );
                if !result.0.is_empty() {
                    let mut f = without_id(derived_with_elevations(
                        &target.unwrap()[i],
                        Some(&Geometry::MultiPolygon(result)),
                        target.unwrap()[i]["properties"].clone(),
                        Some(&elevations),
                    ));
                    if any_xyz {
                        promote_xyz(&mut f["geometry"]["coordinates"]);
                    }
                    push_bounded(&mut out, &mut output_budget, f)?;
                }
            }
            if operation == Operation::SymmetricDifference {
                out = out.into_iter().map(without_id).collect();
            }
        }
        return Ok(collection(out, false));
    }
    if operation == Operation::Clip {
        let tp = t.iter().map(polygon).collect::<Result<Vec<_>, _>>()?;
        let any_xyz = source
            .iter()
            .chain(target.unwrap().iter())
            .any(|f| Elevations::has_z(&f["geometry"]["coordinates"]));
        for (i, g) in s.iter().enumerate() {
            crate::checkpoint()?;
            let candidates = target_index.candidates(source_bounds[i], &mut pair_budget)?;
            if candidates.is_empty() {
                continue;
            }
            match g {
                Geometry::Polygon(_) | Geometry::MultiPolygon(_) => {
                    let input = polygon(g)?;
                    let mask = local_mask(&tp, &candidates, &mut overlay_budget)?;
                    overlay_budget.charge(&input, &mask)?;
                    let clipped = input.intersection(&mask);
                    let target_refs: Vec<&Value> =
                        candidates.iter().map(|&j| &target.unwrap()[j]).collect();
                    let elevations =
                        Elevations::for_overlay_targets(&source[i], &target_refs, &input, &mask);
                    if !clipped.0.is_empty() {
                        let mut f = derived_with_elevations(
                            &source[i],
                            Some(&Geometry::MultiPolygon(clipped)),
                            source[i]["properties"].clone(),
                            Some(&elevations),
                        );
                        if any_xyz {
                            promote_xyz(&mut f["geometry"]["coordinates"]);
                        }
                        push_bounded(&mut out, &mut output_budget, f)?;
                    }
                }
                Geometry::Point(_) | Geometry::MultiPoint(_) => {
                    let kept = filter_point_geometry(&source[i], g, |pt| {
                        for &j in &candidates {
                            overlay_budget.vertices(tp[j].coords_count().saturating_add(1))?;
                            if tp[j].intersects(pt) {
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    })?;
                    if let Some(mut f) = kept {
                        if any_xyz {
                            promote_xyz(&mut f["geometry"]["coordinates"]);
                        }
                        push_bounded(&mut out, &mut output_budget, f)?;
                    }
                }
                Geometry::LineString(_) | Geometry::MultiLineString(_) => {
                    let mls = multi_line_string(g);
                    let mask = local_mask(&tp, &candidates, &mut overlay_budget)?;
                    overlay_budget
                        .vertices(mls.coords_count().saturating_add(mask.coords_count()))?;
                    let clipped = clean_clipped_lines(mask.clip(&mls, false));
                    if !clipped.0.is_empty() {
                        let out_geom = line_output_geometry(g, clipped);
                        let elevations = Elevations::for_line_overlay(&source[i], &mls, &mask);
                        let mut f = derived_with_elevations(
                            &source[i],
                            Some(&out_geom),
                            source[i]["properties"].clone(),
                            Some(&elevations),
                        );
                        if any_xyz {
                            promote_xyz(&mut f["geometry"]["coordinates"]);
                        }
                        push_bounded(&mut out, &mut output_budget, f)?;
                    }
                }
                _ => return Err("此工具仅支持点、线或面几何".into()),
            }
        }
        return Ok(collection(out, false));
    }
    let source_vertices: Vec<_> = s.iter().map(CoordsIter::coords_count).collect();
    let target_vertices: Vec<_> = t.iter().map(CoordsIter::coords_count).collect();
    #[cfg(not(target_arch = "wasm32"))]
    if operation == Operation::SpatialQuery && use_parallel(s.len()) {
        use std::sync::atomic::Ordering;
        for chunk_start in (0..s.len()).step_by(PAR_CHUNK_SIZE) {
            let chunk_end = (chunk_start + PAR_CHUNK_SIZE).min(s.len());
            crate::checkpoint()?;
            let remaining_pairs = MAX_PAIRS.saturating_sub(pair_budget.0);
            let remaining_work = MAX_METRIC_WORK_VERTICES.saturating_sub(relation_work.0);
            let chunk_out = par_map_chunk(chunk_start..chunk_end, |i, stop| {
                let g = &s[i];
                let mut local_pairs = 0usize;
                let mut local_work = 0usize;
                let mut found = false;
                if let Some(r) = source_bounds[i] {
                    for entry in target_index
                        .0
                        .locate_in_envelope_intersecting(&SpatialIndex::envelope(r))
                    {
                        if local_pairs & 63 == 0 && stop.load(Ordering::Relaxed) {
                            return ParOutcome::Aborted;
                        }
                        local_pairs += 1;
                        if local_pairs > remaining_pairs {
                            return ParOutcome::Err(
                                "实际空间候选对超过 1000000，请缩小输入范围；未返回截断结果"
                                    .into(),
                            );
                        }
                        let j = entry.id;
                        local_work = local_work
                            .saturating_add(source_vertices[i].saturating_add(target_vertices[j]));
                        if local_work > remaining_work {
                            return ParOutcome::Err(
                                "空间计算累计处理顶点超过 10000000；未返回截断结果".into(),
                            );
                        }
                        let current = bounded_relation(
                            g,
                            &t[j],
                            predicate,
                            source_bounds[i],
                            target_bounds[j],
                        );
                        let hit = if predicate == "disjoint" {
                            !current
                        } else {
                            current
                        };
                        if hit {
                            found = true;
                            break;
                        }
                    }
                }
                let matched = if predicate == "disjoint" { !found } else { found };
                ParOutcome::Ok((matched, local_pairs, local_work))
            })?;
            for (offset, (matched, local_pairs, local_work)) in chunk_out.into_iter().enumerate() {
                pair_budget.consume_many(local_pairs)?;
                relation_work.vertices(local_work)?;
                if matched {
                    push_bounded(
                        &mut out,
                        &mut output_budget,
                        source[chunk_start + offset].clone(),
                    )?;
                }
            }
        }
        return Ok(collection(out, false));
    }
    for (i, g) in s.iter().enumerate() {
        crate::checkpoint()?;
        if operation == Operation::SpatialQuery {
            let found = target_index.any_candidate(source_bounds[i], &mut pair_budget, |j| {
                relation_work.vertices(source_vertices[i].saturating_add(target_vertices[j]))?;
                let current =
                    bounded_relation(g, &t[j], predicate, source_bounds[i], target_bounds[j]);
                Ok(if predicate == "disjoint" {
                    !current
                } else {
                    current
                })
            })?;
            let matched = if predicate == "disjoint" {
                !found
            } else {
                found
            };
            if matched {
                push_bounded(&mut out, &mut output_budget, source[i].clone())?;
            }
        } else {
            let candidates = if predicate == "disjoint" {
                (0..t.len()).collect()
            } else {
                target_index.candidates(source_bounds[i], &mut pair_budget)?
            };
            let mut matches = Vec::new();
            for j in candidates {
                relation_work.vertices(source_vertices[i].saturating_add(target_vertices[j]))?;
                if bounded_relation(g, &t[j], predicate, source_bounds[i], target_bounds[j]) {
                    matches.push(j);
                }
            }
            let mut joined_properties=properties(&source[i],"_zgis_join",json!({"count":matches.len(),"targetIndices":matches}));
            if let Some(metrics)=&aggregations {
                let mut accumulators=vec![crate::statistics::Accumulator::default();metrics.len()];
                for j in &matches {
                    for (metric,accumulator) in metrics.iter().zip(&mut accumulators) {
                        accumulator.add(metric,&target.unwrap()[*j])?;
                    }
                }
                for ((metric,accumulator),field) in metrics.iter().zip(accumulators).zip(&aggregation_fields) {
                    joined_properties[field]=accumulator.value(metric);
                }
            }
            push_bounded(&mut out,&mut output_budget,derived_feature(&source[i],None,joined_properties))?;
        }
    }
    let mut result=collection(out,false);
    if let Some(metrics)=aggregations {
        let fields:serde_json::Map<String,Value>=metrics.iter().zip(aggregation_fields).map(|(m,f)|(m.name.clone(),json!(f))).collect();
        result["analysis"]=json!({"aggregations":args["aggregations"],"aggregationFields":fields,
            "aggregationScope":"target_features_per_source","overlapPolicy":"targets_may_contribute_to_multiple_sources",
            "numericModel":"finite_f64_safe_integer_guard","numericPrecision":"approximate_non_financial"});
    }
    Ok(result)
}

// Bound repeated geometry traversal, including intermediate union growth.
struct OverlayBudget(usize);
impl OverlayBudget {
    fn vertices(&mut self, count: usize) -> Result<(), String> {
        crate::checkpoint()?;
        self.0 = self.0.saturating_add(count);
        if self.0 > MAX_METRIC_WORK_VERTICES {
            return Err("空间计算累计处理顶点超过 10000000；未返回截断结果".into());
        }
        Ok(())
    }
    fn charge(&mut self, a: &MultiPolygon<f64>, b: &MultiPolygon<f64>) -> Result<(), String> {
        self.vertices(a.coords_count().saturating_add(b.coords_count()))?;
        #[cfg(test)]
        OVERLAY_CALLS.with(|count| count.set(count.get() + 1));
        Ok(())
    }
}

struct IndexedSpherePoint {
    id: usize,
    xyz: [f64; 3],
}
impl RTreeObject for IndexedSpherePoint {
    type Envelope = AABB<[f64; 3]>;
    fn envelope(&self) -> Self::Envelope {
        AABB::from_point(self.xyz)
    }
}
impl PointDistance for IndexedSpherePoint {
    fn distance_2(&self, p: &[f64; 3]) -> f64 {
        self.xyz.iter().zip(p).map(|(a, b)| (a - b) * (a - b)).sum()
    }
}
fn unit_sphere(p: geo::Point<f64>) -> [f64; 3] {
    let (lat_sin, lat_cos) = p.y().to_radians().sin_cos();
    let (lon_sin, lon_cos) = p.x().to_radians().sin_cos();
    [lat_cos * lon_cos, lat_cos * lon_sin, lat_sin]
}

fn balanced_union(
    mut parts: Vec<(MultiPolygon<f64>, Elevations)>,
    budget: &mut OverlayBudget,
) -> Result<(MultiPolygon<f64>, Elevations), String> {
    // Nearby parts meet early. Strict envelope separation is sufficient to
    // concatenate valid polygons without changing coordinates or XYZ values.
    parts.sort_by(|(a, _), (b, _)| {
        let a = a.bounding_rect().map(|r| r.min().x).unwrap_or(0.);
        let b = b.bounding_rect().map(|r| r.min().x).unwrap_or(0.);
        a.total_cmp(&b)
    });
    while parts.len() > 1 {
        let mut next = Vec::with_capacity(parts.len().div_ceil(2));
        let mut iter = parts.into_iter();
        while let Some((mut a, mut elevations)) = iter.next() {
            crate::checkpoint()?;
            if let Some((b, other)) = iter.next() {
                budget.vertices(a.coords_count().saturating_add(b.coords_count()))?;
                elevations.xyz |= other.xyz;
                for (key, z) in other.values {
                    elevations
                        .values
                        .entry(key)
                        .and_modify(|v| {
                            if v.as_ref().and_then(Value::as_f64)
                                != z.as_ref().and_then(Value::as_f64)
                            {
                                *v = None;
                            }
                        })
                        .or_insert(z);
                }
                if bounds_overlap(a.bounding_rect(), b.bounding_rect()) {
                    if elevations.xyz {
                        elevations.quantize(&a, &b);
                    }
                    a = a.union(&b);
                } else {
                    a.0.extend(b.0);
                }
            }
            next.push((a, elevations));
        }
        parts = next;
    }
    Ok(parts
        .pop()
        .unwrap_or_else(|| (MultiPolygon(vec![]), Elevations::default())))
}
#[cfg(test)]
thread_local! { static OVERLAY_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
fn local_mask(
    pool: &[MultiPolygon<f64>],
    candidates: &[usize],
    budget: &mut OverlayBudget,
) -> Result<MultiPolygon<f64>, String> {
    if candidates.is_empty() {
        return Ok(MultiPolygon(vec![]));
    }
    if candidates.len() == 1 {
        let single = &pool[candidates[0]];
        budget.vertices(single.coords_count())?;
        return Ok(single.clone());
    }
    let parts: Vec<(MultiPolygon<f64>, Elevations)> = candidates
        .iter()
        .map(|&j| {
            budget.vertices(pool[j].coords_count())?;
            Ok((pool[j].clone(), Elevations::default()))
        })
        .collect::<Result<_, String>>()?;
    let (mask, _) = balanced_union(parts, budget)?;
    Ok(mask)
}
fn nearest_work_preflight(
    source: &[Geometry<f64>],
    target: &[Geometry<f64>],
) -> Result<(), String> {
    fn stats(gs: &[Geometry<f64>]) -> (usize, usize, usize) {
        gs.iter().fold((0, 0, 0), |(points, other, vertices), g| {
            if matches!(g, Geometry::Point(_)) {
                (points + 1, other, vertices)
            } else {
                (points, other + 1, vertices.saturating_add(g.coords_count()))
            }
        })
    }
    let (sp, sn, sv) = stats(source);
    let (tp, tn, tv) = stats(target);
    let work = sv
        .saturating_mul(target.len())
        .saturating_add(tv.saturating_mul(source.len()))
        .saturating_add(sp.saturating_mul(tn))
        .saturating_add(tp.saturating_mul(sn));
    if work > MAX_METRIC_WORK_VERTICES {
        return Err("非点最近距离累计处理顶点超过 10000000，请缩小输入范围".into());
    }
    Ok(())
}

struct Projection {
    lon: f64,
    lat: f64,
    cos: f64,
}
impl Projection {
    fn new(gs: &[Geometry<f64>]) -> Result<Self, String> {
        Self::from_geometries(gs.iter())
    }
    fn from_geometries<'a>(gs: impl Iterator<Item = &'a Geometry<f64>>) -> Result<Self, String> {
        let mut coords = gs.flat_map(CoordsIter::coords_iter);
        let Some(first) = coords.next() else {
            return Err("没有可计算坐标".into());
        };
        let (xmin, xmax, ymin, ymax) = coords.fold(
            (first.x, first.x, first.y, first.y),
            |(xmin, xmax, ymin, ymax), c| {
                (xmin.min(c.x), xmax.max(c.x), ymin.min(c.y), ymax.max(c.y))
            },
        );
        if ymin.abs() > 75.0 || ymax.abs() > 75.0 || xmax - xmin > 5.0 || ymax - ymin > 5.0 {
            return Err("米制近似仅支持纬度 ±75° 内、经纬跨度不超过 5° 的局部数据".into());
        }
        let lat = (ymin + ymax) / 2.0;
        Ok(Self {
            lon: (xmin + xmax) / 2.0,
            lat,
            cos: lat.to_radians().cos(),
        })
    }
    fn map(&self, g: &Geometry<f64>, inverse: bool) -> Geometry<f64> {
        use geo::MapCoords;
        let scale = 6371008.8 * std::f64::consts::PI / 180.0;
        g.map_coords(|c| {
            if inverse {
                geo::Coord {
                    x: c.x / (scale * self.cos) + self.lon,
                    y: c.y / scale + self.lat,
                }
            } else {
                geo::Coord {
                    x: (c.x - self.lon) * scale * self.cos,
                    y: (c.y - self.lat) * scale,
                }
            }
        })
    }
}
fn topology(source: &[Value]) -> Result<Value, String> {
    if source.len() > MAX_FEATURES {
        return Err("拓扑检查规模超过上限，请缩小输入范围".into());
    }
    topology_preflight(source, MAX_VERTICES)?;
    let mut issues = Vec::new();
    let mut geometries = Vec::new();
    for (i, f) in source.iter().enumerate() {
        crate::checkpoint()?;
        match decode(std::slice::from_ref(f), true) {
            Ok(mut gs) => {
                let g = gs.remove(0);
                if !g.is_valid() {
                    issues.push(json!({"kind":"invalid_geometry","featureIndex":i}));
                    geometries.push(None);
                } else {
                    geometries.push(Some(g));
                }
            }
            Err(e) => {
                crate::checkpoint()?;
                issues.push(json!({"kind":"invalid_geometry","featureIndex":i,"message":e}));
                geometries.push(None);
            }
        }
    }
    let bounds: Vec<_> = geometries
        .iter()
        .map(|g| g.as_ref().and_then(BoundingRect::bounding_rect))
        .collect();
    let index = SpatialIndex::new(&bounds);
    let mut budget = PairBudget(0);
    let mut work = OverlayBudget(0);
    for i in 0..source.len() {
        for j in index.candidates_after(bounds[i], i, &mut budget)? {
            work.vertices(
                geometries[i]
                    .as_ref()
                    .map_or(0, CoordsIter::coords_count)
                    .saturating_add(geometries[j].as_ref().map_or(0, CoordsIter::coords_count)),
            )?;
            if source[i]["geometry"] == source[j]["geometry"] {
                issues.push(json!({"kind":"duplicate_geometry","featureIndices":[i,j]}));
            } else if let (Some(a), Some(b)) = (&geometries[i], &geometries[j]) {
                if !bounds_overlap(bounds[i], bounds[j]) {
                    continue;
                }
                if a.relate(b).is_equal_topo() {
                    issues.push(json!({"kind":"topological_duplicate","featureIndices":[i,j]}));
                } else if let (Ok(a), Ok(b)) = (polygon(a), polygon(b)) {
                    use geo::Area;
                    work.charge(&a, &b)?;
                    if a.intersection(&b).unsigned_area() > 0.0 {
                        issues.push(json!({"kind":"polygon_overlap","featureIndices":[i,j]}));
                    }
                }
            }
            if issues.len() > 10_000 {
                return Err("拓扑问题超过 10000，请缩小输入范围；未返回截断报告".into());
            }
        }
    }
    Ok(
        json!({"featureCount":source.len(),"issues":issues,"valid":issues.is_empty(),"relationModel":"WGS84 planar","checks":["geometry_validity","exact_geometry_duplicates","topological_duplicates_xy","polygon_overlap"]}),
    )
}

fn topology_preflight(source: &[Value], vertex_limit: usize) -> Result<(), String> {
    fn dimensions(v: &Value) -> Result<(), String> {
        if let Some(a) = v.as_array() {
            if !a.is_empty() && a.iter().all(|v| !v.is_array()) {
                if a.len() > 3 {
                    return Err("仅支持 XY/XYZ 坐标，不支持 M/ZM".into());
                }
                if a.len() == 3 && !a[2].as_f64().is_some_and(f64::is_finite) {
                    return Err("高程 Z 必须为有限数值".into());
                }
            } else {
                for item in a {
                    dimensions(item)?;
                }
            }
        }
        Ok(())
    }
    let mut vertices = 0usize;
    for f in source {
        if let Some(kind) = f["geometry"]["type"].as_str() {
            if ![
                "Point",
                "MultiPoint",
                "LineString",
                "MultiLineString",
                "Polygon",
                "MultiPolygon",
            ]
            .contains(&kind)
            {
                return Err(format!("不支持几何类型 {kind}"));
            }
        }
        let coords = &f["geometry"]["coordinates"];
        vertices = vertices.saturating_add(coordinate_count(coords));
        if vertices > vertex_limit {
            return Err("拓扑检查顶点总数超过上限；未返回截断报告".into());
        }
        dimensions(coords)?;
    }
    Ok(())
}

fn merge_target_properties(dest_feature: &mut Value, target_feature: &Value) {
    if let Some(p) = target_feature["properties"]
        .as_object()
        .filter(|p| !p.is_empty())
    {
        if !dest_feature["properties"].is_object() {
            dest_feature["properties"] = json!({});
        }
        let dest = dest_feature["properties"].as_object_mut().unwrap();
        for (key, value) in p {
            let mut name = format!("target_{key}");
            while dest.contains_key(&name) {
                name.push('_');
            }
            dest.insert(name, value.clone());
        }
    }
}

fn filter_point_geometry(
    source_feat: &Value,
    geom: &Geometry<f64>,
    mut keep_point: impl FnMut(&geo::Point<f64>) -> Result<bool, String>,
) -> Result<Option<Value>, String> {
    match geom {
        Geometry::Point(p) => {
            if keep_point(p)? {
                Ok(Some(source_feat.clone()))
            } else {
                Ok(None)
            }
        }
        Geometry::MultiPoint(mp) => {
            let raw_coords = source_feat["geometry"]["coordinates"]
                .as_array()
                .ok_or("坐标必须为 XY 或 XYZ 数组")?;
            let mut kept = Vec::new();
            for (k, p) in mp.0.iter().enumerate() {
                crate::checkpoint()?;
                if keep_point(p)? {
                    if let Some(coord) = raw_coords.get(k) {
                        kept.push(coord.clone());
                    }
                }
            }
            if kept.is_empty() {
                return Ok(None);
            }
            let mut out = source_feat.clone();
            out["geometry"]["coordinates"] = Value::Array(kept);
            if let Some(obj) = out.as_object_mut() {
                obj.remove("bbox");
            }
            Ok(Some(out))
        }
        _ => Err("此工具仅支持点、线或面几何".into()),
    }
}

fn multi_line_string(geom: &Geometry<f64>) -> geo::MultiLineString<f64> {
    match geom {
        Geometry::LineString(l) => geo::MultiLineString(vec![l.clone()]),
        Geometry::MultiLineString(ls) => ls.clone(),
        _ => geo::MultiLineString(vec![]),
    }
}

fn clean_clipped_lines(clipped: geo::MultiLineString<f64>) -> geo::MultiLineString<f64> {
    let lines = clipped
        .0
        .into_iter()
        .filter(|ls| {
            ls.0.len() >= 2 && (ls.0.len() > 2 || ls.0[0] != ls.0[1])
        })
        .collect();
    geo::MultiLineString(lines)
}

fn line_output_geometry(
    original: &Geometry<f64>,
    mut clipped: geo::MultiLineString<f64>,
) -> Geometry<f64> {
    if matches!(original, Geometry::LineString(_)) && clipped.0.len() == 1 {
        Geometry::LineString(clipped.0.remove(0))
    } else {
        Geometry::MultiLineString(clipped)
    }
}

fn calculate_field(
    args: &Value,
    source: &[Value],
    geometries: &[Geometry<f64>],
    output_limit: usize,
) -> Result<Value, String> {
    let output_field = args["outputField"]
        .as_str()
        .filter(|s| !s.is_empty() && s.chars().count() <= 256)
        .ok_or("字段名称长度必须为 1 至 256")?;
    let expr_str = args["expression"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("expression 必须是非空字符串")?;
    let overwrite_existing = args
        .get("overwriteExisting")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let on_error = args
        .get("onError")
        .and_then(Value::as_str)
        .unwrap_or("fail");

    let compiled = crate::expression::CompiledExpr::compile(expr_str)?;
    if !overwrite_existing {
        for f in source {
            crate::checkpoint()?;
            if f["properties"]
                .as_object()
                .is_some_and(|p| p.contains_key(output_field))
            {
                return Err(format!("输出字段已存在，请启用覆盖开关或更换字段名: {output_field}"));
            }
        }
    }

    let mut out = Vec::with_capacity(source.len());
    let mut output_budget = OutputBudget::new(output_limit);
    let mut error_count = 0usize;
    #[cfg(not(target_arch = "wasm32"))]
    if use_parallel(source.len()) {
        for chunk_start in (0..source.len()).step_by(PAR_CHUNK_SIZE) {
            let chunk_end = (chunk_start + PAR_CHUNK_SIZE).min(source.len());
            crate::checkpoint()?;
            let chunk_out = par_map_chunk(chunk_start..chunk_end, |i, _| {
                let f = &source[i];
                let ctx = crate::expression::EvalContext {
                    feature: f,
                    geometry: geometries.get(i),
                    feature_index: i,
                };
                let (value, had_error) = match compiled.eval_json(&ctx) {
                    Ok(v) => (v, false),
                    Err(e) => {
                        if on_error == "null" {
                            (Value::Null, true)
                        } else {
                            return ParOutcome::Err(format!("要素 {i}: {e}"));
                        }
                    }
                };
                let mut props = f
                    .get("properties")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                props.insert(output_field.to_owned(), value);
                let derived = derived_feature(f, None, Value::Object(props));
                ParOutcome::Ok((derived, had_error))
            })?;
            for (derived, had_error) in chunk_out {
                if had_error {
                    error_count += 1;
                }
                push_bounded(&mut out, &mut output_budget, derived)?;
            }
        }
        let mut result = collection(out, false);
        result["analysis"] = json!({
            "outputField": output_field,
            "evaluatedCount": source.len(),
            "errorCount": error_count,
            "onError": on_error
        });
        return Ok(result);
    }
    for (i, f) in source.iter().enumerate() {
        crate::checkpoint()?;
        let ctx = crate::expression::EvalContext {
            feature: f,
            geometry: geometries.get(i),
            feature_index: i,
        };
        let value = match compiled.eval_json(&ctx) {
            Ok(v) => v,
            Err(e) => {
                crate::checkpoint()?;
                if on_error == "null" {
                    error_count += 1;
                    Value::Null
                } else {
                    return Err(format!("要素 {i}: {e}"));
                }
            }
        };
        let mut props = f
            .get("properties")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        props.insert(output_field.to_owned(), value);
        let derived = derived_feature(f, None, Value::Object(props));
        push_bounded(&mut out, &mut output_budget, derived)?;
    }

    let mut result = collection(out, false);
    result["analysis"] = json!({
        "outputField": output_field,
        "evaluatedCount": source.len(),
        "errorCount": error_count,
        "onError": on_error
    });
    Ok(result)
}

type RawPoint = (f64, f64, Option<Value>);

fn parse_raw_point(
    v: &Value,
    dim: &mut Option<usize>,
    min_x: &mut f64,
    max_x: &mut f64,
) -> Result<RawPoint, String> {
    crate::checkpoint()?;
    let a = v.as_array().ok_or("坐标必须为 XY 或 XYZ 数组")?;
    if !matches!(a.len(), 2 | 3) {
        return Err("仅支持 XY/XYZ 坐标，不支持 M/ZM".into());
    }
    let z = if a.len() == 3 {
        let z_num = a[2]
            .as_f64()
            .filter(|n| n.is_finite())
            .ok_or("高程 Z 必须为有限数值")?;
        let _ = z_num;
        Some(a[2].clone())
    } else {
        None
    };
    if dim.is_some_and(|d| d != a.len()) {
        return Err("同一几何不能混合 XY 与 XYZ 坐标".into());
    }
    *dim = Some(a.len());
    let x = a[0].as_f64().ok_or("非法坐标")?;
    let y = a[1].as_f64().ok_or("非法坐标")?;
    if !x.is_finite() || !y.is_finite() || x.abs() > 180.0 || y.abs() > 90.0 {
        return Err("坐标必须是有效 WGS84 经纬度".into());
    }
    if x < *min_x {
        *min_x = x;
    }
    if x > *max_x {
        *max_x = x;
    }
    Ok((x, y, z))
}

fn raw_point_to_json(p: &RawPoint) -> Value {
    if let Some(z) = &p.2 {
        json!([p.0, p.1, z])
    } else {
        json!([p.0, p.1])
    }
}

fn same_z(a: &Option<Value>, b: &Option<Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(va), Some(vb)) => va.as_f64() == vb.as_f64(),
        _ => false,
    }
}

fn dedup_consecutive_points(pts: Vec<RawPoint>) -> Vec<RawPoint> {
    let mut out: Vec<RawPoint> = Vec::with_capacity(pts.len());
    for pt in pts {
        if let Some(last) = out.last() {
            if last.0 == pt.0 && last.1 == pt.1 && same_z(&last.2, &pt.2) {
                continue;
            }
        }
        out.push(pt);
    }
    out
}

fn ring_signed_area(pts: &[RawPoint]) -> f64 {
    if pts.len() < 4 {
        return 0.0;
    }
    let mut sum = 0.0;
    for pair in pts.windows(2) {
        sum += pair[0].0 * pair[1].1 - pair[1].0 * pair[0].1;
    }
    0.5 * sum
}

fn clean_ring(
    raw_ring: &Value,
    dim: &mut Option<usize>,
    min_x: &mut f64,
    max_x: &mut f64,
    expect_ccw: bool,
) -> Result<Option<Vec<RawPoint>>, String> {
    let points = raw_ring.as_array().ok_or("面环坐标必须为数组")?;
    let mut parsed = Vec::with_capacity(points.len());
    for p in points {
        parsed.push(parse_raw_point(p, dim, min_x, max_x)?);
    }
    let mut deduped = dedup_consecutive_points(parsed);
    if deduped.len() >= 2 {
        let first_xy = (deduped[0].0, deduped[0].1);
        let last_xy = (deduped.last().unwrap().0, deduped.last().unwrap().1);
        if first_xy == last_xy {
            if !same_z(&deduped[0].2, &deduped.last().unwrap().2) {
                deduped.last_mut().unwrap().2 = deduped[0].2.clone();
            }
        } else if deduped.len() >= 3 {
            let first = deduped[0].clone();
            deduped.push(first);
        }
    }
    if deduped.len() < 4 {
        return Ok(None);
    }
    let area = ring_signed_area(&deduped);
    if (expect_ccw && area < 0.0) || (!expect_ccw && area > 0.0) {
        deduped.reverse();
    }
    Ok(Some(deduped))
}

fn raw_ring_to_geo(pts: &[RawPoint]) -> geo::LineString<f64> {
    geo::LineString(
        pts.iter()
            .map(|(x, y, _)| geo::Coord { x: *x, y: *y })
            .collect(),
    )
}

fn repair_single_polygon_rings(
    rings_val: &Value,
    dim: &mut Option<usize>,
    min_x: &mut f64,
    max_x: &mut f64,
) -> Result<Option<Vec<Vec<RawPoint>>>, String> {
    let rings = rings_val.as_array().ok_or("面坐标必须为数组")?;
    if rings.is_empty() {
        return Ok(None);
    }
    let Some(ext) = clean_ring(&rings[0], dim, min_x, max_x, true)? else {
        return Ok(None);
    };
    let mut out_rings = vec![ext];
    for hole in &rings[1..] {
        if let Some(clean_hole) = clean_ring(hole, dim, min_x, max_x, false)? {
            out_rings.push(clean_hole);
        }
    }
    Ok(Some(out_rings))
}

fn repair_polygon_with_union(
    raw_poly: &[Vec<RawPoint>],
    source_feat: &Value,
    overlay_budget: &mut OverlayBudget,
) -> Result<MultiPolygon<f64>, String> {
    let ext = raw_ring_to_geo(&raw_poly[0]);
    let ints: Vec<_> = raw_poly[1..].iter().map(|r| raw_ring_to_geo(r)).collect();
    let poly = geo::Polygon::new(ext, ints);
    if poly.is_valid() {
        return Ok(MultiPolygon(vec![poly]));
    }
    let _ = source_feat;
    overlay_budget.vertices(poly.coords_count())?;
    let empty = MultiPolygon::new(vec![]);
    Ok(poly.union(&empty))
}

fn build_fixed_geometry(
    f: &Value,
    overlay_budget: &mut OverlayBudget,
) -> Result<Value, String> {
    let geom = f.get("geometry").ok_or("要素缺少 geometry")?;
    if geom.is_null() {
        return Err("要素几何为空".into());
    }
    let kind = geom
        .get("type")
        .and_then(Value::as_str)
        .ok_or("缺少有效的 geometry.type")?;
    if kind == "GeometryCollection" {
        return Err("不支持 GeometryCollection".into());
    }
    let coords_val = geom.get("coordinates").unwrap_or(&Value::Null);
    let mut dim = None;
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;

    let repaired = match kind {
        "Point" => {
            let pt = parse_raw_point(coords_val, &mut dim, &mut min_x, &mut max_x)?;
            json!({"type": "Point", "coordinates": raw_point_to_json(&pt)})
        }
        "MultiPoint" => {
            let arr = coords_val.as_array().ok_or("坐标必须为 XY 或 XYZ 数组")?;
            let mut pts = Vec::with_capacity(arr.len());
            for item in arr {
                pts.push(parse_raw_point(item, &mut dim, &mut min_x, &mut max_x)?);
            }
            if pts.is_empty() {
                return Err("要素为空几何".into());
            }
            json!({
                "type": "MultiPoint",
                "coordinates": pts.iter().map(raw_point_to_json).collect::<Vec<_>>()
            })
        }
        "LineString" => {
            let arr = coords_val.as_array().ok_or("坐标必须为 XY 或 XYZ 数组")?;
            let mut pts = Vec::with_capacity(arr.len());
            for item in arr {
                pts.push(parse_raw_point(item, &mut dim, &mut min_x, &mut max_x)?);
            }
            let deduped = dedup_consecutive_points(pts);
            if deduped.len() < 2 {
                return Err("退化线几何无法修复".into());
            }
            json!({
                "type": "LineString",
                "coordinates": deduped.iter().map(raw_point_to_json).collect::<Vec<_>>()
            })
        }
        "MultiLineString" => {
            let lines = coords_val.as_array().ok_or("坐标必须为 XY 或 XYZ 数组")?;
            let mut kept_lines = Vec::new();
            for line in lines {
                let arr = line.as_array().ok_or("坐标必须为 XY 或 XYZ 数组")?;
                let mut pts = Vec::with_capacity(arr.len());
                for item in arr {
                    pts.push(parse_raw_point(item, &mut dim, &mut min_x, &mut max_x)?);
                }
                let deduped = dedup_consecutive_points(pts);
                if deduped.len() >= 2 {
                    kept_lines.push(
                        deduped
                            .iter()
                            .map(raw_point_to_json)
                            .collect::<Vec<_>>(),
                    );
                }
            }
            if kept_lines.is_empty() {
                return Err("退化多线几何无法修复".into());
            }
            json!({"type": "MultiLineString", "coordinates": kept_lines})
        }
        "Polygon" => {
            let Some(cleaned) =
                repair_single_polygon_rings(coords_val, &mut dim, &mut min_x, &mut max_x)?
            else {
                return Err("退化面几何无法修复".into());
            };
            if max_x - min_x > 180.0 {
                return Err("不支持跨日期变更线或跨度超过 180 度的几何".into());
            }
            let ext = raw_ring_to_geo(&cleaned[0]);
            let ints: Vec<_> = cleaned[1..].iter().map(|r| raw_ring_to_geo(r)).collect();
            let candidate = geo::Polygon::new(ext, ints);
            if candidate.is_valid() {
                let rings_json: Vec<Value> = cleaned
                    .iter()
                    .map(|ring| Value::Array(ring.iter().map(raw_point_to_json).collect()))
                    .collect();
                json!({"type": "Polygon", "coordinates": rings_json})
            } else {
                let mp_in = MultiPolygon(vec![candidate]);
                let empty = MultiPolygon::new(vec![]);
                overlay_budget.vertices(mp_in.coords_count())?;
                let fixed = mp_in.union(&empty);
                if fixed.0.is_empty() {
                    return Err("自交面重构为空，无法修复".into());
                }
                let out_geom = if fixed.0.len() == 1 {
                    Geometry::Polygon(fixed.0.into_iter().next().unwrap())
                } else {
                    Geometry::MultiPolygon(fixed)
                };
                let mut out_val =
                    json!(geojson::Geometry::new(geojson::Value::from(&out_geom)));
                if dim == Some(3) {
                    let elevations = Elevations::for_overlay(f, None, &mp_in, &empty);
                    elevations.apply(&mut out_val);
                }
                out_val
            }
        }
        "MultiPolygon" => {
            let polys = coords_val.as_array().ok_or("多面坐标必须为数组")?;
            let mut cleaned_polys = Vec::new();
            for poly in polys {
                if let Some(cleaned) =
                    repair_single_polygon_rings(poly, &mut dim, &mut min_x, &mut max_x)?
                {
                    cleaned_polys.push(cleaned);
                }
            }
            if cleaned_polys.is_empty() {
                return Err("退化多面几何无法修复".into());
            }
            if max_x - min_x > 180.0 {
                return Err("不支持跨日期变更线或跨度超过 180 度的几何".into());
            }
            let geo_polys: Vec<geo::Polygon<f64>> = cleaned_polys
                .iter()
                .map(|rings| {
                    let ext = raw_ring_to_geo(&rings[0]);
                    let ints: Vec<_> = rings[1..].iter().map(|r| raw_ring_to_geo(r)).collect();
                    geo::Polygon::new(ext, ints)
                })
                .collect();
            let mp_direct = MultiPolygon(geo_polys);
            if mp_direct.is_valid() {
                let polys_json: Vec<Value> = cleaned_polys
                    .iter()
                    .map(|rings| {
                        Value::Array(
                            rings
                                .iter()
                                .map(|ring| {
                                    Value::Array(ring.iter().map(raw_point_to_json).collect())
                                })
                                .collect(),
                        )
                    })
                    .collect();
                json!({"type": "MultiPolygon", "coordinates": polys_json})
            } else {
                let mut parts: Vec<(MultiPolygon<f64>, Elevations)> = Vec::new();
                for raw_poly in &cleaned_polys {
                    let fixed_part = repair_polygon_with_union(raw_poly, f, overlay_budget)?;
                    if !fixed_part.0.is_empty() {
                        let elev = if dim == Some(3) {
                            Elevations::from_geometry(&f["geometry"])
                        } else {
                            Elevations::default()
                        };
                        parts.push((fixed_part, elev));
                    }
                }
                if parts.is_empty() {
                    return Err("自交多面重构为空，无法修复".into());
                }
                let (merged, mut elev) = balanced_union(parts, overlay_budget)?;
                if merged.0.is_empty() {
                    return Err("自交多面重构为空，无法修复".into());
                }
                if dim == Some(3) && !elev.xyz {
                    elev =
                        Elevations::for_overlay(f, None, &mp_direct, &MultiPolygon::new(vec![]));
                }
                let mut out_val = json!(geojson::Geometry::new(geojson::Value::from(
                    &Geometry::MultiPolygon(merged)
                )));
                if dim == Some(3) {
                    elev.apply(&mut out_val);
                }
                out_val
            }
        }
        other => return Err(format!("不支持几何类型 {other}")),
    };

    if min_x.is_finite() && max_x.is_finite() && max_x - min_x > 180.0 {
        return Err("不支持跨日期变更线或跨度超过 180 度的几何".into());
    }
    Ok(repaired)
}

fn fix_geometries(args: &Value, source: &[Value], output_limit: usize) -> Result<Value, String> {
    if source.len() > MAX_FEATURES {
        return Err("图层超过 100000 个要素，请先缩小范围".into());
    }
    topology_preflight(source, MAX_VERTICES)?;
    let policy = args
        .get("invalidPolicy")
        .and_then(Value::as_str)
        .unwrap_or("drop");

    let mut out = Vec::new();
    let mut output_budget = OutputBudget::new(output_limit);
    let mut overlay_budget = OverlayBudget(0);
    let mut repaired_count = 0usize;
    let mut unchanged_count = 0usize;
    let mut unfixable_count = 0usize;
    let mut dropped_count = 0usize;

    #[cfg(not(target_arch = "wasm32"))]
    if use_parallel(source.len()) {
        for chunk_start in (0..source.len()).step_by(PAR_CHUNK_SIZE) {
            let chunk_end = (chunk_start + PAR_CHUNK_SIZE).min(source.len());
            crate::checkpoint()?;
            let base_overlay = overlay_budget.0;
            let chunk_out = par_map_chunk(chunk_start..chunk_end, |i, _| {
                let f = &source[i];
                let original_valid = decode(std::slice::from_ref(f), false).is_ok();
                let mut local_budget = OverlayBudget(base_overlay);
                let attempt = build_fixed_geometry(f, &mut local_budget).and_then(|new_geom| {
                    let mut candidate = f.clone();
                    let changed = new_geom != f["geometry"];
                    if changed {
                        candidate["geometry"] = new_geom;
                        if let Some(obj) = candidate.as_object_mut() {
                            obj.remove("bbox");
                        }
                    }
                    decode(std::slice::from_ref(&candidate), false)?;
                    Ok((candidate, changed))
                });
                let delta = local_budget.0.saturating_sub(base_overlay);
                ParOutcome::Ok((original_valid, attempt, delta))
            })?;
            for (offset, (original_valid, attempt, delta)) in chunk_out.into_iter().enumerate() {
                let i = chunk_start + offset;
                let f = &source[i];
                overlay_budget.vertices(delta)?;
                match attempt {
                    Ok((candidate, changed)) => {
                        if original_valid && !changed {
                            unchanged_count += 1;
                            push_bounded(&mut out, &mut output_budget, f.clone())?;
                        } else {
                            repaired_count += 1;
                            push_bounded(&mut out, &mut output_budget, candidate)?;
                        }
                    }
                    Err(reason) => {
                        crate::checkpoint()?;
                        if reason.contains("跨日期变更线") {
                            return Err(format!(
                                "要素 {i}: {reason}；属于能力限制，未清理任何要素"
                            ));
                        }
                        unfixable_count += 1;
                        match policy {
                            "drop" => {
                                dropped_count += 1;
                            }
                            "keep" => {
                                push_bounded(&mut out, &mut output_budget, f.clone())?;
                            }
                            "fail" => {
                                return Err(format!("要素 {i} 无法修复几何: {reason}"));
                            }
                            _ => return Err("不支持的参数枚举值".into()),
                        }
                    }
                }
            }
        }
        let mut result = collection(out, false);
        result["analysis"] = json!({
            "repairedCount": repaired_count,
            "unchangedCount": unchanged_count,
            "unfixableCount": unfixable_count,
            "droppedCount": dropped_count,
            "invalidPolicy": policy
        });
        return Ok(result);
    }

    for (i, f) in source.iter().enumerate() {
        crate::checkpoint()?;
        let original_valid = decode(std::slice::from_ref(f), false).is_ok();
        let attempt = build_fixed_geometry(f, &mut overlay_budget).and_then(|new_geom| {
            let mut candidate = f.clone();
            let changed = new_geom != f["geometry"];
            if changed {
                candidate["geometry"] = new_geom;
                if let Some(obj) = candidate.as_object_mut() {
                    obj.remove("bbox");
                }
            }
            decode(std::slice::from_ref(&candidate), false)?;
            Ok((candidate, changed))
        });

        match attempt {
            Ok((candidate, changed)) => {
                if original_valid && !changed {
                    unchanged_count += 1;
                    push_bounded(&mut out, &mut output_budget, f.clone())?;
                } else {
                    repaired_count += 1;
                    push_bounded(&mut out, &mut output_budget, candidate)?;
                }
            }
            Err(reason) => {
                crate::checkpoint()?;
                if reason.contains("跨日期变更线") {
                    return Err(format!("要素 {i}: {reason}；属于能力限制，未清理任何要素"));
                }
                unfixable_count += 1;
                match policy {
                    "drop" => {
                        dropped_count += 1;
                    }
                    "keep" => {
                        push_bounded(&mut out, &mut output_budget, f.clone())?;
                    }
                    "fail" => {
                        return Err(format!("要素 {i} 无法修复几何: {reason}"));
                    }
                    _ => return Err("不支持的参数枚举值".into()),
                }
            }
        }
    }

    let mut result = collection(out, false);
    result["analysis"] = json!({
        "repairedCount": repaired_count,
        "unchangedCount": unchanged_count,
        "unfixableCount": unfixable_count,
        "droppedCount": dropped_count,
        "invalidPolicy": policy
    });
    Ok(result)
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum TableJoinKey {
    Bool(bool),
    Number(String),
    Text(String),
}

fn normalize_numeric_str(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 4096 {
        return None;
    }
    let parsed_f64 = trimmed.parse::<f64>().ok().filter(|n| n.is_finite())?;
    let _ = parsed_f64;
    let (negative, rest) = if let Some(s) = trimmed.strip_prefix('-') {
        (true, s)
    } else if let Some(s) = trimmed.strip_prefix('+') {
        (false, s)
    } else {
        (false, trimmed)
    };
    let (mantissa, exponent) = if let Some(idx) = rest.find(['e', 'E']) {
        let exp: i64 = rest[idx + 1..].parse().ok()?;
        (&rest[..idx], exp)
    } else {
        (rest, 0i64)
    };
    if mantissa.is_empty() {
        return None;
    }
    let dot_count = mantissa.bytes().filter(|&b| b == b'.').count();
    if dot_count > 1 {
        return None;
    }
    if !mantissa
        .bytes()
        .all(|b| b.is_ascii_digit() || b == b'.')
    {
        return None;
    }
    let decimal_places = mantissa.find('.').map_or(0, |i| mantissa.len() - i - 1);
    let digits_raw = mantissa.replace('.', "");
    if digits_raw.is_empty() {
        return None;
    }
    let digits = digits_raw.trim_start_matches('0');
    if digits.is_empty() {
        return Some(format!("false:{}:0", i64::MIN));
    }
    let magnitude = exponent
        .checked_sub(decimal_places as i64)?
        .checked_add(digits.len() as i64)?;
    let normalized = digits.trim_end_matches('0');
    Some(format!("{negative}:{magnitude}:{normalized}"))
}

fn extract_join_key(
    feature: &Value,
    field: &str,
    case_sensitive: bool,
    coerce_string_number: bool,
) -> Result<Option<TableJoinKey>, String> {
    let Some(val) = feature
        .get("properties")
        .and_then(Value::as_object)
        .and_then(|p| p.get(field))
    else {
        return Ok(None);
    };
    match val {
        Value::Null | Value::Array(_) | Value::Object(_) => Ok(None),
        Value::Bool(b) => Ok(Some(TableJoinKey::Bool(*b))),
        Value::Number(_) => Ok(Some(TableJoinKey::Number(
            crate::attributes::number_key(val)?,
        ))),
        Value::String(s) => {
            if coerce_string_number {
                if let Some(num_key) = normalize_numeric_str(s) {
                    return Ok(Some(TableJoinKey::Number(num_key)));
                }
            }
            let text = if case_sensitive {
                s.clone()
            } else {
                s.to_lowercase()
            };
            Ok(Some(TableJoinKey::Text(text)))
        }
    }
}

fn table_join(
    args: &Value,
    source: &[Value],
    target: &[Value],
    output_limit: usize,
) -> Result<Value, String> {
    if source.len() > MAX_FEATURES || target.len() > MAX_FEATURES {
        return Err("图层超过 100000 个要素，请先缩小范围".into());
    }
    let source_field = args["sourceField"]
        .as_str()
        .filter(|s| !s.is_empty() && s.chars().count() <= 256)
        .ok_or("字段名称长度必须为 1 至 256")?;
    let target_field = args["targetField"]
        .as_str()
        .filter(|s| !s.is_empty() && s.chars().count() <= 256)
        .ok_or("字段名称长度必须为 1 至 256")?;
    let join_type = args
        .get("joinType")
        .and_then(Value::as_str)
        .unwrap_or("left");
    let match_strategy = args
        .get("matchStrategy")
        .and_then(Value::as_str)
        .unwrap_or("first");
    let prefix = args
        .get("prefix")
        .and_then(Value::as_str)
        .unwrap_or("join_");
    let case_sensitive = args
        .get("caseSensitive")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let coerce_string_number = args
        .get("coerceStringNumber")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let target_fields: Option<Vec<&str>> = args
        .get("targetFields")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
        });

    // O(M) build target hash index; target features MAY have geometry: null.
    let mut index: std::collections::HashMap<TableJoinKey, Vec<usize>> =
        std::collections::HashMap::with_capacity(target.len());
    for (j, tf) in target.iter().enumerate() {
        crate::checkpoint()?;
        if let Some(key) =
            extract_join_key(tf, target_field, case_sensitive, coerce_string_number)?
        {
            index.entry(key).or_default().push(j);
        }
    }

    let mut out = Vec::new();
    let mut output_budget = OutputBudget::new(output_limit);
    let mut matched_source_count = 0usize;
    let mut unmatched_source_count = 0usize;

    for sf in source {
        crate::checkpoint()?;
        let key = extract_join_key(sf, source_field, case_sensitive, coerce_string_number)?;
        let matches = key.as_ref().and_then(|k| index.get(k));
        match matches {
            None => {
                unmatched_source_count += 1;
                if join_type == "left" {
                    push_bounded(&mut out, &mut output_budget, sf.clone())?;
                }
            }
            Some(indices) => {
                matched_source_count += 1;
                let selected: &[usize] = if match_strategy == "all" {
                    indices.as_slice()
                } else {
                    &indices[..1]
                };
                output_budget.repeated_properties(sf, selected.len())?;
                for &j in selected {
                    crate::checkpoint()?;
                    let mut props = sf
                        .get("properties")
                        .and_then(Value::as_object)
                        .cloned()
                        .unwrap_or_default();
                    let t_props = target[j].get("properties").and_then(Value::as_object);
                    if let Some(fields) = &target_fields {
                        for &field_name in fields {
                            let val = t_props
                                .and_then(|p| p.get(field_name))
                                .cloned()
                                .unwrap_or(Value::Null);
                            let dest_key = format!("{prefix}{field_name}");
                            insert_unique_property(&mut props, &dest_key, val);
                        }
                    } else if let Some(tp) = t_props {
                        for (k, v) in tp {
                            let dest_key = format!("{prefix}{k}");
                            insert_unique_property(&mut props, &dest_key, v.clone());
                        }
                    }
                    let mut joined = derived_feature(sf, None, Value::Object(props));
                    if match_strategy == "all" && selected.len() > 1 {
                        joined = without_id(joined);
                    }
                    push_bounded(&mut out, &mut output_budget, joined)?;
                }
            }
        }
    }

    let mut result = collection(out, false);
    result["analysis"] = json!({
        "sourceField": source_field,
        "targetField": target_field,
        "joinType": join_type,
        "matchStrategy": match_strategy,
        "matchedSourceCount": matched_source_count,
        "unmatchedSourceCount": unmatched_source_count,
        "outputCount": result["features"].as_array().map_or(0, Vec::len)
    });
    Ok(result)
}

fn split_by_attribute_preview(args: &Value, source: &[Value]) -> Result<Value, String> {
    let field = args["field"]
        .as_str()
        .filter(|s| !s.is_empty() && s.chars().count() <= 256)
        .ok_or("拆分字段长度必须为 1 至 256")?;
    let max_groups = args
        .get("maxGroups")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(200);
    let groups = crate::split::group_features_by_attribute(source, field, max_groups)?;
    let rows: Vec<Value> = groups
        .iter()
        .map(|g| {
            json!({
                "key": g.key_display,
                "filename": g.sanitized_name,
                "featureCount": g.feature_indices.len()
            })
        })
        .collect();
    Ok(json!({
        "type": "table",
        "operation": "split_by_attribute",
        "field": field,
        "inputCount": source.len(),
        "groupCount": rows.len(),
        "groups": rows,
        "rows": rows
    }))
}

fn validate_columnar_for_analysis(layer: &crate::columnar::ColumnarLayer) -> Result<(), String> {
    if layer.len() > MAX_FEATURES {
        return Err("图层超过 100000 个要素，请先缩小范围".into());
    }
    if layer.coord_count() > MAX_VERTICES {
        return Err("顶点总数超过 1000000".into());
    }
    if layer.valid_verified() {
        return Ok(());
    }
    for i in 0..layer.len() {
        crate::checkpoint()?;
        let Some(bbox) = layer.bboxes()[i] else {
            return Err(format!("要素 {i} 为空几何"));
        };
        if bbox[0].abs() > 180.0
            || bbox[2].abs() > 180.0
            || bbox[1].abs() > 90.0
            || bbox[3].abs() > 90.0
        {
            return Err("坐标必须是有效 WGS84 经纬度".into());
        }
        if bbox[2] - bbox[0] > 180.0 {
            return Err("不支持跨日期变更线或跨度超过 180 度的几何".into());
        }
        let geom = layer
            .to_geo_geometry(i)
            .ok_or_else(|| format!("要素 {i} 为空几何"))?;
        if !geom.is_valid() {
            return Err(format!("要素 {i} 几何无效，请先执行 topology_check"));
        }
    }
    Ok(())
}

fn parse_bbox_arg(b: &Value) -> Result<[f64; 4], String> {
    let a = b.as_array().ok_or("bbox 必须有四个数值")?;
    if a.len() != 4 {
        return Err("bbox 必须有四个数值".into());
    }
    let n: Vec<f64> = a
        .iter()
        .map(|v| v.as_f64().ok_or("bbox 必须为数值"))
        .collect::<Result<_, _>>()?;
    if n[0] >= n[2]
        || n[1] >= n[3]
        || n[0] < -180.0
        || n[2] > 180.0
        || n[1] < -90.0
        || n[3] > 90.0
        || n[2] - n[0] > 180.0
    {
        return Err("bbox 范围无效".into());
    }
    Ok([n[0], n[1], n[2], n[3]])
}

/// 基于 `ColumnarLayer` 持久化 `OnceLock<RTree>` 执行空间谓词过滤，直接返回命中要素索引。
pub(crate) fn spatial_query_columnar_indices(
    source: &crate::columnar::ColumnarLayer,
    predicate: &str,
    bbox: Option<[f64; 4]>,
    target: Option<&crate::columnar::ColumnarLayer>,
) -> Result<Vec<usize>, String> {
    if bbox.is_some() && target.is_some() {
        return Err("spatial_query 的 bbox 与 target 必须二选一".into());
    }
    validate_columnar_for_analysis(source)?;
    let mut pair_budget = PairBudget(0);
    let mut relation_work = OverlayBudget(0);

    if let Some(b) = bbox {
        if b[0] >= b[2]
            || b[1] >= b[3]
            || b[0] < -180.0
            || b[2] > 180.0
            || b[1] < -90.0
            || b[3] > 90.0
            || b[2] - b[0] > 180.0
        {
            return Err("bbox 范围无效".into());
        }
        let bbox_rect = geo::Rect::new((b[0], b[1]), (b[2], b[3]));
        let bbox_geom = Geometry::Polygon(bbox_rect.to_polygon());
        let candidates = source.query_bbox_candidates(b);

        if predicate == "disjoint" {
            let mut hit_mask = vec![false; source.len()];
            for i in candidates {
                pair_budget.consume()?;
                relation_work.vertices(source.feature_coord_count(i).saturating_add(5))?;
                if let Some(g) = source.to_geo_geometry(i) {
                    if g.intersects(&bbox_geom) {
                        hit_mask[i] = true;
                    }
                }
            }
            return Ok((0..source.len()).filter(|&i| !hit_mask[i]).collect());
        }

        let mut matched = Vec::new();
        for i in candidates {
            pair_budget.consume()?;
            relation_work.vertices(source.feature_coord_count(i).saturating_add(5))?;
            if let Some(g) = source.to_geo_geometry(i) {
                if relation(&g, &bbox_geom, predicate) {
                    matched.push(i);
                }
            }
        }
        return Ok(matched);
    }

    let Some(target_layer) = target else {
        return Err("需要非空 target 或 bbox".into());
    };
    if target_layer.is_empty() {
        return Err("需要非空 target 或 bbox".into());
    }
    validate_columnar_for_analysis(target_layer)?;

    let target_tree = target_layer.rtree();
    let target_geos: Vec<Option<Geometry<f64>>> = (0..target_layer.len())
        .map(|j| target_layer.to_geo_geometry(j))
        .collect();
    let target_rects: Vec<Option<geo::Rect<f64>>> = target_layer
        .bboxes()
        .iter()
        .map(|b| b.map(|v| geo::Rect::new((v[0], v[1]), (v[2], v[3]))))
        .collect();

    #[cfg(not(target_arch = "wasm32"))]
    if use_parallel(source.len()) {
        use std::sync::atomic::Ordering;
        let mut matched = Vec::new();
        for chunk_start in (0..source.len()).step_by(PAR_CHUNK_SIZE) {
            let chunk_end = (chunk_start + PAR_CHUNK_SIZE).min(source.len());
            crate::checkpoint()?;
            let remaining_pairs = MAX_PAIRS.saturating_sub(pair_budget.0);
            let remaining_work = MAX_METRIC_WORK_VERTICES.saturating_sub(relation_work.0);
            let chunk_out = par_map_chunk(chunk_start..chunk_end, |i, stop| {
                let Some(sb) = source.bboxes()[i] else {
                    return ParOutcome::Ok((predicate == "disjoint", 0usize, 0usize));
                };
                let Some(g) = source.to_geo_geometry(i) else {
                    return ParOutcome::Ok((predicate == "disjoint", 0usize, 0usize));
                };
                let sr = Some(geo::Rect::new((sb[0], sb[1]), (sb[2], sb[3])));
                let env = AABB::from_corners([sb[0], sb[1]], [sb[2], sb[3]]);
                let src_verts = source.feature_coord_count(i);
                let mut local_pairs = 0usize;
                let mut local_work = 0usize;
                let mut found = false;
                for entry in target_tree.locate_in_envelope_intersecting(&env) {
                    if local_pairs & 63 == 0 && stop.load(Ordering::Relaxed) {
                        return ParOutcome::Aborted;
                    }
                    local_pairs += 1;
                    if local_pairs > remaining_pairs {
                        return ParOutcome::Err(
                            "实际空间候选对超过 1000000，请缩小输入范围；未返回截断结果".into(),
                        );
                    }
                    let j = entry.feature_index;
                    local_work = local_work.saturating_add(
                        src_verts.saturating_add(target_layer.feature_coord_count(j)),
                    );
                    if local_work > remaining_work {
                        return ParOutcome::Err(
                            "空间计算累计处理顶点超过 10000000；未返回截断结果".into(),
                        );
                    }
                    if let Some(tg) = &target_geos[j] {
                        let current = bounded_relation(&g, tg, predicate, sr, target_rects[j]);
                        let hit = if predicate == "disjoint" {
                            !current
                        } else {
                            current
                        };
                        if hit {
                            found = true;
                            break;
                        }
                    }
                }
                let is_match = if predicate == "disjoint" { !found } else { found };
                ParOutcome::Ok((is_match, local_pairs, local_work))
            })?;
            for (offset, (is_match, local_pairs, local_work)) in chunk_out.into_iter().enumerate() {
                pair_budget.consume_many(local_pairs)?;
                relation_work.vertices(local_work)?;
                if is_match {
                    matched.push(chunk_start + offset);
                }
            }
        }
        return Ok(matched);
    }

    let mut matched = Vec::new();
    for i in 0..source.len() {
        crate::checkpoint()?;
        let Some(sb) = source.bboxes()[i] else {
            if predicate == "disjoint" {
                matched.push(i);
            }
            continue;
        };
        let Some(g) = source.to_geo_geometry(i) else {
            if predicate == "disjoint" {
                matched.push(i);
            }
            continue;
        };
        let sr = Some(geo::Rect::new((sb[0], sb[1]), (sb[2], sb[3])));
        let env = AABB::from_corners([sb[0], sb[1]], [sb[2], sb[3]]);
        let src_verts = source.feature_coord_count(i);
        let mut found = false;
        for entry in target_tree.locate_in_envelope_intersecting(&env) {
            pair_budget.consume()?;
            let j = entry.feature_index;
            relation_work
                .vertices(src_verts.saturating_add(target_layer.feature_coord_count(j)))?;
            if let Some(tg) = &target_geos[j] {
                let current = bounded_relation(&g, tg, predicate, sr, target_rects[j]);
                let hit = if predicate == "disjoint" {
                    !current
                } else {
                    current
                };
                if hit {
                    found = true;
                    break;
                }
            }
        }
        let is_match = if predicate == "disjoint" { !found } else { found };
        if is_match {
            matched.push(i);
        }
    }
    Ok(matched)
}

/// 直接基于 `ColumnarLayer` 执行空间分析；对 `layer_summary` 和 `spatial_query` 走持久化 R-tree 零解析快路径，
/// 其余工具复用标准分析管线，保证全部 30 个工具行为 100% 一致。
pub(crate) fn analyze_columnar(
    name: &str,
    args: &Value,
    source: &crate::columnar::ColumnarLayer,
    target: Option<&crate::columnar::ColumnarLayer>,
) -> Result<Value, String> {
    let spec = crate::registry::find(name).ok_or("未知空间工具")?;
    crate::checkpoint()?;
    spec.validate(args)?;

    match spec.operation {
        Operation::LayerSummary => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            validate_columnar_for_analysis(source)?;
            let mut types = std::collections::BTreeMap::<String, usize>::new();
            let mut fields = std::collections::BTreeSet::new();
            for (tag, props) in source.geometry_types().iter().zip(source.properties().iter()) {
                *types
                    .entry(tag.as_geojson_type().unwrap_or("").into())
                    .or_default() += 1;
                fields.extend(props.keys().cloned());
            }
            Ok(json!({
                "featureCount": source.len(),
                "geometryTypes": types,
                "fields": fields,
                "bbox": source.layer_bbox(),
                "crs": "EPSG:4326"
            }))
        }))
        .map_err(|_| "几何引擎拒绝此数据，分析未完成；请先检查几何有效性".to_string())?,
        Operation::SpatialQuery => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let predicate = match args.get("predicate") {
                Some(v) => v.as_str().ok_or("predicate 必须为字符串")?,
                None => crate::registry::DEFAULT_PREDICATE,
            };
            let bbox = args.get("bbox").map(parse_bbox_arg).transpose()?;
            let indices = spatial_query_columnar_indices(source, predicate, bbox, target)?;
            let mut out = Vec::with_capacity(indices.len());
            let mut budget = OutputBudget::new(MAX_OUTPUT_BYTES);
            for idx in indices {
                crate::checkpoint()?;
                if let Some(feat) = source.to_feature(idx) {
                    push_bounded(&mut out, &mut budget, feat)?;
                }
            }
            let result = collection(out, false);
            json_size(&result, MAX_OUTPUT_BYTES)?;
            Ok(result)
        }))
        .map_err(|_| "几何引擎拒绝此数据，分析未完成；请先检查几何有效性".to_string())?,
        _ => {
            let source_features = source.to_features();
            let target_features = target.map(crate::columnar::ColumnarLayer::to_features);
            execute_operation(
                spec.operation,
                args,
                &source_features,
                target_features.as_deref(),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn add_z(f: &mut Value, z: f64) {
        promote_xyz(&mut f["geometry"]["coordinates"]);
        fn set(v: &mut Value, z: f64) {
            let a = v.as_array_mut().unwrap();
            if a[0].is_number() {
                a[2] = json!(z);
            } else {
                for item in a {
                    set(item, z);
                }
            }
        }
        set(&mut f["geometry"]["coordinates"], z);
    }
    fn all_xyz(v: &Value) -> bool {
        let a = v.as_array().unwrap();
        if a.is_empty() {
            return true;
        }
        if a[0].is_number() {
            a.len() == 3 && a[2].as_f64().is_some_and(f64::is_finite)
        } else {
            a.iter().all(all_xyz)
        }
    }
    #[test]
    fn every_analysis_accepts_xyz_and_preserves_output_dimension() {
        let mut a = square(0., 0., 0.01);
        let mut b = square(0.005, 0.005, 0.01);
        add_z(&mut a, 17.);
        a["properties"]["contract"] = json!(true);
        add_z(&mut b, 91.);
        let mut pt = point(0.007, 0.007);
        add_z(&mut pt, 5.);
        for tool in crate::registry::ANALYSES {
            let name = tool.id();
            let args = match name {
                "field_statistics" => json!({"metrics":[{"name":"count","op":"count_all"}]}),
                "extract_by_attribute" => json!({"condition":{"field":"contract","op":"eq","value":true}}),
                "buffer" => json!({"distanceMeters":10}),
                "simplify" => json!({"toleranceMeters":1}),
                "calculate_field" => json!({"outputField":"calc_val","expression":"$area + 1"}),
                "fix_geometries" => json!({}),
                "union" => json!({}),
                "table_join" => json!({"sourceField":"contract","targetField":"contract"}),
                "split_by_attribute" => json!({"field":"contract"}),
                _ => json!({}),
            };
            let target = if name == "count_points" {
                vec![pt.clone()]
            } else {
                vec![b.clone()]
            };
            let result = analyze(name, &args, std::slice::from_ref(&a), Some(&target))
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            if let Some(features) = result["features"].as_array() {
                assert!(!features.is_empty(), "{name}");
                for f in features {
                    assert!(all_xyz(&f["geometry"]["coordinates"]), "{name}: {f}");
                }
            }
        }
        let centroid = analyze("centroid", &json!({}), std::slice::from_ref(&a), None).unwrap();
        assert_eq!(centroid["features"][0]["geometry"]["coordinates"][2], 0);
        let buffer = analyze("buffer", &json!({"distanceMeters":10}), &[pt], None).unwrap();
        assert!(buffer["features"][0]["geometry"]["coordinates"][0][0]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c[2] == 0));
        let overlay = analyze("intersection", &json!({}), &[a], Some(&[b])).unwrap();
        let vertices = overlay["features"][0]["geometry"]["coordinates"][0][0]
            .as_array()
            .unwrap();
        assert!(
            vertices
                .iter()
                .any(|c| (c[0].as_f64().unwrap() - 0.01).abs() < 1e-10
                    && (c[1].as_f64().unwrap() - 0.01).abs() < 1e-10
                    && c[2] == 17.0),
            "{vertices:?}"
        );
        assert!(vertices.iter().any(|c| c[2] == 0));
    }
    #[test]
    fn structural_operations_keep_distinct_z_at_same_xy_and_holes() {
        let f = json!({"type":"Feature","geometry":{"type":"MultiPoint","coordinates":[[0,0,11],[0,0,22]]},"properties":{}});
        for name in ["extract_vertices", "multipart_to_singleparts"] {
            let r = analyze(name, &json!({}), std::slice::from_ref(&f), None).unwrap();
            assert_eq!(
                r["features"][0]["geometry"]["coordinates"],
                json!([0, 0, 11])
            );
            assert_eq!(
                r["features"][1]["geometry"]["coordinates"],
                json!([0, 0, 22])
            );
        }
        let mut hole = hole_polygon();
        add_z(&mut hole, 47.);
        let lines = analyze("polygon_to_lines", &json!({}), std::slice::from_ref(&hole), None).unwrap();
        assert_eq!(
            lines["features"][0]["geometry"]["coordinates"],
            hole["geometry"]["coordinates"]
        );
        let vertices = analyze("extract_vertices", &json!({}), &[hole], None).unwrap();
        assert_eq!(vertices["features"].as_array().unwrap().len(), 8);
        assert!(vertices["features"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["geometry"]["coordinates"][2] == 47.0));
    }
    #[test]
    fn simplify_preserves_z_and_merge_promotes_only_missing_z() {
        let line = json!({"type":"Feature","geometry":{"type":"LineString","coordinates":[[116.01,40.01,11],[116.015,40.015,22],[116.02,40.02,33]]},"properties":{}});
        let result = analyze("simplify", &json!({"toleranceMeters":1}), &[line], None).unwrap();
        assert_eq!(
            result["features"][0]["geometry"]["coordinates"],
            json!([[116.01, 40.01, 11], [116.02, 40.02, 33]])
        );
        let mut p = point(0., 0.);
        add_z(&mut p, 12.);
        let merged = analyze("merge", &json!({}), std::slice::from_ref(&p), Some(&[point(1., 1.)])).unwrap();
        assert_eq!(merged["features"][0]["geometry"], p["geometry"]);
        assert_eq!(
            merged["features"][1]["geometry"]["coordinates"],
            json!([1., 1., 0])
        );
        let two_d = analyze("centroid", &json!({}), &[point(0., 0.)], None).unwrap();
        assert_eq!(
            two_d["features"][0]["geometry"]["coordinates"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }
    #[test]
    fn elevation_is_feature_local_and_conflicts_are_zero() {
        let mut a = square(0., 0., 0.01);
        let mut b = a.clone();
        add_z(&mut a, 11.);
        add_z(&mut b, 22.);
        let hulls = analyze("convex_hull", &json!({}), &[a.clone(), b.clone()], None).unwrap();
        for (i, z) in [11., 22.].into_iter().enumerate() {
            assert!(hulls["features"][i]["geometry"]["coordinates"][0]
                .as_array()
                .unwrap()
                .iter()
                .all(|c| c[2] == z));
        }
        let dissolved = analyze("dissolve", &json!({}), &[a, b], None).unwrap();
        assert!(dissolved["features"][0]["geometry"]["coordinates"][0][0]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c[2] == 0));
        let malformed = json!({"type":"Feature","geometry":{"type":"Point","coordinates":[0,0,"bad"]},"properties":{}});
        assert!(analyze("centroid", &json!({}), std::slice::from_ref(&malformed), None).is_err());
        assert!(analyze("topology_check", &json!({}), &[malformed], None).is_err());
        let unclosed_z = json!({"type":"Feature","geometry":{"type":"Polygon","coordinates":[[[0,0,1],[1,0,1],[1,1,1],[0,0,2]]]},"properties":{}});
        assert!(analyze("layer_summary", &json!({}), &[unclosed_z], None).is_err());
        let numeric_closed = json!({"type":"Feature","geometry":{"type":"Polygon","coordinates":[[[0,0,1],[1,0,1],[1,1,1],[0.0,0.0,1.0]]]},"properties":{}});
        assert!(analyze("layer_summary", &json!({}), &[numeric_closed], None).is_ok());
        let mixed = json!({"type":"Feature","geometry":{"type":"LineString","coordinates":[[0,0,1],[1,1]]},"properties":{}});
        assert!(analyze("centroid", &json!({}), &[mixed], None).is_err());
    }
    #[test]
    fn output_byte_budget_checks_every_collection_algorithm() {
        let mut p = square(0., 0., 0.001);
        p["properties"]["large"] = json!("属性内容".repeat(100));
        let src = vec![p.clone(); 4];
        let target = vec![p.clone()];
        for (name, args, target) in [
            ("buffer", json!({"distanceMeters":10}), None),
            ("clip", json!({}), Some(target.as_slice())),
            ("dissolve", json!({"groupBy":"large"}), None),
            ("nearest", json!({}), Some(target.as_slice())),
            ("spatial_join", json!({}), Some(target.as_slice())),
            ("spatial_query", json!({}), Some(target.as_slice())),
            ("centroid", json!({}), None),
            ("point_on_surface", json!({}), None),
            ("convex_hull", json!({}), None),
            ("envelope", json!({}), None),
            ("multipart_to_singleparts", json!({}), None),
            ("extract_vertices", json!({}), None),
            ("polygon_to_lines", json!({}), None),
            ("simplify", json!({"toleranceMeters":10}), None),
            ("geometry_attributes", json!({}), None),
            ("intersection", json!({}), Some(target.as_slice())),
            ("merge", json!({}), Some(target.as_slice())),
        ] {
            let error = analyze_inner(name, &args, &src, target, 1024).unwrap_err();
            assert!(error.contains("100 MiB"), "{name}: {error}");
        }
        let far = vec![square(0.002, 0., 0.001)];
        for name in ["difference", "symmetric_difference"] {
            assert!(analyze_inner(name, &json!({}), &src, Some(&far), 1024)
                .unwrap_err()
                .contains("100 MiB"));
        }
        assert!(analyze_inner(
            "count_points",
            &json!({}),
            &src,
            Some(&[point(0., 0.)]),
            1024
        )
        .unwrap_err()
        .contains("100 MiB"));
    }
    #[test]
    fn streaming_byte_counter_and_attribute_replication_preflight() {
        let f = json!({"geometry":{"type":"Point","coordinates":[0,0]},"properties":{"text":"中文 \"\\\n".repeat(20)}});
        let bytes = serde_json::to_vec(&f).unwrap().len();
        assert_eq!(json_size(&f, bytes).unwrap(), bytes);
        assert!(json_size(&f, bytes - 1).is_err());
        let mut budget = OutputBudget::new(1024);
        assert!(budget.repeated_properties(&f, 10000).is_err());
        let mut out = Vec::new();
        push_bounded(&mut out, &mut budget, f.clone()).unwrap();
        let before = out.len();
        let prior_bytes = budget.bytes;
        while push_bounded(&mut out, &mut budget, f.clone()).is_ok() {}
        assert!(out.len() >= before && budget.bytes >= prior_bytes && budget.bytes <= budget.limit);
        let before = (out.len(), budget.bytes, budget.vertices);
        assert!(push_bounded(&mut out, &mut budget, f).is_err());
        assert_eq!(before, (out.len(), budget.bytes, budget.vertices));
    }
    #[test]
    fn topology_preflight_counts_invalid_rings_and_rejects_unsupported_dimensions() {
        let invalid = json!({"type":"Feature","geometry":{"type":"Polygon","coordinates":[[[0,0],[1,0],[1,1],[0,1]]]},"properties":{}});
        assert!(topology_preflight(std::slice::from_ref(&invalid), 4).is_ok());
        assert!(topology_preflight(std::slice::from_ref(&invalid), 3)
            .unwrap_err()
            .contains("顶点总数"));
        assert!(topology_preflight(&[invalid.clone(), invalid], 7)
            .unwrap_err()
            .contains("顶点总数"));
        let z = json!({"type":"Feature","geometry":{"type":"Point","coordinates":[0,0,5,1]},"properties":{}});
        assert!(analyze("topology_check", &json!({}), &[z], None)
            .unwrap_err()
            .contains("M/ZM"));
        let collection = json!({"type":"Feature","geometry":{"type":"GeometryCollection","geometries":[]},"properties":{}});
        assert!(analyze("topology_check", &json!({}), &[collection], None)
            .unwrap_err()
            .contains("不支持"));
    }
    fn hole_polygon() -> Value {
        json!({"type":"Feature","geometry":{"type":"Polygon","coordinates":[[[0,0],[4,0],[4,4],[0,4],[0,0]],[[1,1],[1,3],[3,3],[3,1],[1,1]]]},"properties":{"name":"donut"},"id":"original"})
    }
    fn total_area(result: &Value) -> f64 {
        decode(result["features"].as_array().unwrap(), false)
            .unwrap()
            .iter()
            .map(Area::unsigned_area)
            .sum()
    }
    #[test]
    fn extended_overlay_preserves_holes_and_both_attributes() {
        let mut a = hole_polygon();
        a["properties"]["target_name"] = json!("keep");
        let mut b = square(2., 0., 2.);
        b["properties"]["name"] = json!("target");
        b["id"] = json!("original");
        let intersection =
            analyze("intersection", &json!({}), std::slice::from_ref(&a), Some(std::slice::from_ref(&b))).unwrap();
        assert!((total_area(&intersection) - 3.).abs() < 1e-9);
        assert_eq!(intersection["features"][0]["properties"]["name"], "donut");
        assert_eq!(
            intersection["features"][0]["properties"]["target_name"],
            "keep"
        );
        assert_eq!(
            intersection["features"][0]["properties"]["target_name_"],
            "target"
        );
        assert!(intersection["features"][0].get("id").is_none());
        let difference =
            analyze("difference", &json!({}), std::slice::from_ref(&a), Some(std::slice::from_ref(&b))).unwrap();
        assert!((total_area(&difference) - 9.).abs() < 1e-9);
        assert_eq!(difference["features"][0]["id"], "original");
        let symmetric = analyze("symmetric_difference", &json!({}), &[a], Some(&[b])).unwrap();
        assert!((total_area(&symmetric) - 10.).abs() < 1e-9);
        assert_eq!(symmetric["features"].as_array().unwrap().len(), 2);
        assert_eq!(symmetric["features"][1]["properties"]["name"], "target");
        assert!(symmetric["features"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f.get("id").is_none()));
    }
    #[test]
    fn dissolve_group_type_value_and_missing_field() {
        let mut features: Vec<_> = (0..5).map(|i| square(i as f64, 0., 2.)).collect();
        for (f, v) in
            features
                .iter_mut()
                .zip([json!(1), json!(1.0), json!("1"), json!(true), Value::Null])
        {
            f["properties"]["group"] = v;
        }
        let result = analyze("dissolve", &json!({"groupBy":"group"}), &features, None).unwrap();
        let fs = result["features"].as_array().unwrap();
        assert_eq!(fs.len(), 4);
        let numeric = fs
            .iter()
            .find(|f| f["properties"]["group"].is_number())
            .unwrap();
        assert_eq!(numeric["properties"]["sourceCount"], 2);
        assert!((total_area(&result) - 18.).abs() < 1e-9);
        assert!(
            analyze("dissolve", &json!({"groupBy":"missing"}), &features, None)
                .unwrap_err()
                .contains("缺少分组字段")
        );
        for value in [json!(""), json!(1), Value::Null] {
            assert!(analyze("dissolve", &json!({"groupBy":value}), &features, None).is_err());
        }
        let mut f = square(0., 0., 1.);
        f["properties"]["sourceCount"] = json!("group value");
        let result = analyze("dissolve", &json!({"groupBy":"sourceCount"}), &[f], None).unwrap();
        assert_eq!(
            result["features"][0]["properties"]["sourceCount"],
            "group value"
        );
        assert_eq!(result["features"][0]["properties"]["sourceCount_"], 1);
        assert_eq!(
            group_key(&json!(-0.0)).unwrap(),
            group_key(&json!(0)).unwrap()
        );
        assert_eq!(
            group_key(&serde_json::from_str::<Value>("1e0").unwrap()).unwrap(),
            group_key(&json!(1)).unwrap()
        );
        assert_ne!(
            group_key(&json!(9007199254740992u64)).unwrap(),
            group_key(&json!(9007199254740993u64)).unwrap()
        );
    }
    #[test]
    fn representative_points_hulls_and_degenerate_envelopes() {
        let p = hole_polygon();
        let centroid = analyze("centroid", &json!({}), std::slice::from_ref(&p), None).unwrap();
        assert_eq!(
            centroid["features"][0]["geometry"]["coordinates"],
            json!([2., 2.])
        );
        let surface = analyze("point_on_surface", &json!({}), std::slice::from_ref(&p), None).unwrap();
        let surface = decode(surface["features"].as_array().unwrap(), false).unwrap();
        assert!(relation(
            &surface[0],
            &decode(std::slice::from_ref(&p), false).unwrap()[0],
            "within"
        ));
        for tool in ["convex_hull", "envelope"] {
            assert!(
                (total_area(&analyze(tool, &json!({}), std::slice::from_ref(&p), None).unwrap()) - 16.).abs()
                    < 1e-9
            );
            let result = analyze(tool, &json!({}), &[point(1., 1.)], None).unwrap();
            assert_eq!(result["features"][0]["geometry"]["type"], "Point");
            let line = json!({"type":"Feature","geometry":{"type":"LineString","coordinates":[[1,1],[1,2],[1,3]]},"properties":{}});
            let result = analyze(tool, &json!({}), &[line], None).unwrap();
            assert_eq!(result["features"][0]["geometry"]["type"], "LineString");
        }
    }
    #[test]
    fn part_vertex_and_boundary_conversion_preserves_semantics() {
        let p = hole_polygon();
        let lines = analyze("polygon_to_lines", &json!({}), std::slice::from_ref(&p), None).unwrap();
        assert_eq!(lines["features"][0]["geometry"]["type"], "MultiLineString");
        assert_eq!(
            lines["features"][0]["geometry"]["coordinates"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let vertices = analyze("extract_vertices", &json!({}), std::slice::from_ref(&p), None).unwrap();
        let fs = vertices["features"].as_array().unwrap();
        assert_eq!(fs.len(), 8);
        assert_eq!(fs[4]["properties"]["_zgis_ring"], 1);
        assert_eq!(fs[4]["properties"]["_zgis_vertex"], 0);
        assert!(fs
            .iter()
            .all(|f| f.get("id").is_none() && f["properties"]["name"] == "donut"));
        let mut multi = p.clone();
        multi["geometry"] = json!({"type":"MultiPolygon","coordinates":[p["geometry"]["coordinates"],square(10.,0.,1.)["geometry"]["coordinates"]]});
        let single = analyze("multipart_to_singleparts", &json!({}), &[multi], None).unwrap();
        assert_eq!(single["features"].as_array().unwrap().len(), 2);
        assert!((total_area(&single) - 13.).abs() < 1e-9);
        assert!(single["features"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f.get("id").is_none()));
        assert!(analyze("polygon_to_lines", &json!({}), &[point(0., 0.)], None).is_err());
    }
    #[test]
    fn count_points_includes_boundary_and_multi_points_but_excludes_holes() {
        let target = json!({"type":"Feature","geometry":{"type":"MultiPoint","coordinates":[[0.5,0.5],[2,2],[0,2],[1,2],[5,5]]},"properties":{}});
        let result = analyze(
            "count_points",
            &json!({}),
            &[hole_polygon()],
            Some(&[target]),
        )
        .unwrap();
        assert_eq!(result["features"][0]["properties"]["_zgis_point_count"], 3);
        assert_eq!(result["features"][0]["id"], "original");
        assert!(analyze(
            "count_points",
            &json!({}),
            &[point(0., 0.)],
            Some(&[point(0., 0.)])
        )
        .is_err());
        assert!(analyze(
            "count_points",
            &json!({}),
            &[hole_polygon()],
            Some(&[square(0., 0., 1.)])
        )
        .is_err());
    }
    #[test]
    fn metric_attributes_area_length_and_field_collisions() {
        let mut p = square(0., 0., 0.001);
        p["properties"]["_zgis_area_m2"] = json!("original");
        let result = analyze("geometry_attributes", &json!({}), &[p], None).unwrap();
        let props = &result["features"][0]["properties"];
        assert_eq!(props["_zgis_area_m2"], "original");
        assert!((props["_zgis_area_m2_"].as_f64().unwrap() - 12364.35).abs() < 1.);
        assert!((props["_zgis_length_m"].as_f64().unwrap() - 444.78).abs() < 0.1);
        assert_eq!(result["analysis"]["geodesic"], false);
        let result = analyze("geometry_attributes", &json!({}), &[hole_polygon()], None).unwrap();
        let props = &result["features"][0]["properties"];
        let scale = 6371008.8 * std::f64::consts::PI / 180.;
        assert!(
            (props["_zgis_area_m2"].as_f64().unwrap()
                - 12. * scale * scale * 2f64.to_radians().cos())
            .abs()
                < 0.001
        );
        assert!(
            (props["_zgis_length_m"].as_f64().unwrap()
                - 12. * scale * (1. + 2f64.to_radians().cos()))
            .abs()
                < 0.001
        );
    }
    #[test]
    fn simplify_metric_limits_and_geometry_validity() {
        let line = json!({"type":"Feature","geometry":{"type":"LineString","coordinates":[[0,0],[0.001,0.000001],[0.002,0]]},"properties":{"keep":1}});
        let result = analyze(
            "simplify",
            &json!({"toleranceMeters":10}),
            std::slice::from_ref(&line),
            None,
        )
        .unwrap();
        assert_eq!(
            result["features"][0]["geometry"]["coordinates"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(result["features"][0]["properties"]["keep"], 1);
        for args in [
            json!({}),
            json!({"toleranceMeters":0}),
            json!({"toleranceMeters":100001}),
            json!({"toleranceMeters":"10"}),
        ] {
            assert!(analyze("simplify", &args, std::slice::from_ref(&line), None).is_err());
        }
        assert!(analyze(
            "simplify",
            &json!({"toleranceMeters":10}),
            &[point(0., 0.)],
            None
        )
        .is_err());
        assert!(analyze(
            "simplify",
            &json!({"toleranceMeters":10}),
            &[square(0., 80., 0.1)],
            None
        )
        .is_err());
        assert!(analyze(
            "geometry_attributes",
            &json!({}),
            &[square(0., 80., 0.1)],
            None
        )
        .is_err());
        assert!(analyze(
            "geometry_attributes",
            &json!({}),
            &[square(0., 0., 6.)],
            None
        )
        .is_err());
        // Independent ring simplification can move a hole outside the simplified shell.
        use geo::MapCoords;
        let hole = decode(&[hole_polygon()], false)
            .unwrap()
            .remove(0)
            .map_coords(|c| geo::Coord {
                x: c.x * 0.001,
                y: c.y * 0.001,
            });
        let error = analyze(
            "simplify",
            &json!({"toleranceMeters":350}),
            &[feature(&hole, json!({}))],
            None,
        )
        .unwrap_err();
        assert!(error.contains("简化结果未通过校验") && error.contains("降低容差"));
    }
    #[test]
    fn generated_outputs_and_merged_ids_are_bounded() {
        let mut a = point(0., 0.);
        a["id"] = json!("shared");
        let result = analyze("merge", &json!({}), std::slice::from_ref(&a), Some(std::slice::from_ref(&a))).unwrap();
        assert_eq!(result["features"].as_array().unwrap().len(), 2);
        assert!(result["features"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f.get("id").is_none()));
        assert!(analyze(
            "merge",
            &json!({}),
            &vec![a.clone(); 60_000],
            Some(&vec![a.clone(); 50_001])
        )
        .unwrap_err()
        .contains("100000"));
        let mut large = a.clone();
        large["geometry"] =
            json!({"type":"MultiPoint","coordinates":vec![json!([0,0]);MAX_FEATURES + 1]});
        for name in ["multipart_to_singleparts", "extract_vertices"] {
            assert!(
                analyze(name, &json!({}), std::slice::from_ref(&large), None)
                    .unwrap_err()
                    .contains("100000")
            );
        }
        let mut z = a;
        z["geometry"]["coordinates"] = json!([0, 0, 5, 1]);
        for name in [
            "centroid",
            "geometry_attributes",
            "extract_vertices",
            "convex_hull",
        ] {
            assert!(analyze(name, &json!({}), std::slice::from_ref(&z), None)
                .unwrap_err()
                .contains("M/ZM"));
        }
    }
    #[test]
    fn rejects_unclosed_and_short_rings_before_conversion() {
        for coordinates in [
            json!([[[0, 0], [1, 0], [1, 1], [0, 1]]]),
            json!([[[0, 0], [1, 0], [0, 0]]]),
        ] {
            for (kind, coordinates) in [
                ("Polygon", coordinates.clone()),
                ("MultiPolygon", json!([coordinates])),
            ] {
                let source = json!({"type":"Feature","geometry":{"type":kind,"coordinates":coordinates},"properties":{}});
                assert!(analyze("layer_summary", &json!({}), std::slice::from_ref(&source), None).is_err());
                let report = analyze("topology_check", &json!({}), &[source], None).unwrap();
                assert_eq!(report["issues"][0]["kind"], "invalid_geometry");
            }
        }
    }
    #[test]
    fn identity_preserved_and_modified_bbox_removed() {
        let mut source = point(0.5, 0.5);
        source["id"] = json!("original-id");
        source["bbox"] = json!([0.5, 0.5, 0.5, 0.5]);
        for name in ["spatial_join", "nearest"] {
            let result = analyze(
                name,
                &json!({}),
                std::slice::from_ref(&source),
                Some(&[square(0., 0., 1.)]),
            )
            .unwrap();
            assert_eq!(result["features"][0]["id"], "original-id");
            assert_eq!(result["features"][0]["geometry"], source["geometry"]);
            assert_eq!(result["features"][0]["bbox"], source["bbox"]);
        }
        let result = analyze("buffer", &json!({"distanceMeters":10}), &[source], None).unwrap();
        assert_eq!(result["features"][0]["id"], "original-id");
        assert!(result["features"][0].get("bbox").is_none());
        let mut source = square(0., 0., 2.);
        source["id"] = json!(42);
        source["bbox"] = json!([0, 0, 2, 2]);
        let result = analyze("clip", &json!({}), &[source], Some(&[square(1., 1., 2.)])).unwrap();
        assert_eq!(result["features"][0]["id"], 42);
        assert!(result["features"][0].get("bbox").is_none());
    }
    #[test]
    fn disjoint_query_requires_disjoint_from_all_targets() {
        let source = vec![point(0.5, 0.5), point(3., 3.)];
        let target = vec![square(0., 0., 1.), square(5., 5., 1.)];
        let result = analyze(
            "spatial_query",
            &json!({"predicate":"disjoint"}),
            &source,
            Some(&target),
        )
        .unwrap();
        assert_eq!(result["features"].as_array().unwrap().len(), 1);
        assert_eq!(
            result["features"][0]["geometry"]["coordinates"],
            json!([3., 3.])
        );
        let join = analyze(
            "spatial_join",
            &json!({"predicate":"disjoint"}),
            &source,
            Some(&target),
        )
        .unwrap();
        assert_eq!(join["features"][0]["properties"]["_zgis_join_"]["count"], 1);
    }
    #[test]
    fn envelope_prefilter_matches_exact_predicates_including_boundary() {
        let sources = decode(
            &[
                point(0., 0.),
                point(1., 0.5),
                point(3., 3.),
                square(0., 0., 1.),
            ],
            false,
        )
        .unwrap();
        let targets = decode(
            &[
                point(0., 0.),
                square(0., 0., 1.),
                square(1., 0., 1.),
                square(10., 10., 1.),
            ],
            false,
        )
        .unwrap();
        for a in &sources {
            for b in &targets {
                for predicate in ["intersects", "within", "contains", "touches", "disjoint"] {
                    assert_eq!(
                        bounded_relation(a, b, predicate, a.bounding_rect(), b.bounding_rect()),
                        relation(a, b, predicate)
                    );
                }
            }
        }
        let distant = analyze(
            "intersection",
            &json!({}),
            &[square(0., 0., 1.)],
            Some(&[square(10., 10., 1.)]),
        )
        .unwrap();
        assert!(distant["features"].as_array().unwrap().is_empty());
        let report = analyze(
            "topology_check",
            &json!({}),
            &[square(0., 0., 1.), square(10., 10., 1.)],
            None,
        )
        .unwrap();
        assert_eq!(report["valid"], true);
    }
    #[test]
    fn sparse_polygon_prefilter_keeps_results_and_reports_candidate_reduction() {
        let source: Vec<_> = (0..50)
            .map(|i| square(i as f64 * 0.02, 0., 0.001))
            .collect();
        let mut target: Vec<_> = (0..50)
            .map(|i| square(i as f64 * 0.02, 1., 0.001))
            .collect();
        target[0] = square(0.001, 0., 0.001); // 一个恰好接触边界的候选。
        let source = decode(&source, false).unwrap();
        let target = decode(&target, false).unwrap();
        let start = std::time::Instant::now();
        let mut exact = Vec::new();
        for (i, a) in source.iter().enumerate() {
            for (j, b) in target.iter().enumerate() {
                if relation(a, b, "intersects") {
                    exact.push((i, j));
                }
            }
        }
        let baseline = start.elapsed();
        let start = std::time::Instant::now();
        let sb: Vec<_> = source.iter().map(BoundingRect::bounding_rect).collect();
        let tb: Vec<_> = target.iter().map(BoundingRect::bounding_rect).collect();
        let mut candidates = 0;
        let mut filtered = Vec::new();
        for (i, a) in source.iter().enumerate() {
            for (j, b) in target.iter().enumerate() {
                if bounds_overlap(sb[i], tb[j]) {
                    candidates += 1;
                }
                if bounded_relation(a, b, "intersects", sb[i], tb[j]) {
                    filtered.push((i, j));
                }
            }
        }
        let optimized = start.elapsed();
        assert_eq!(filtered, exact);
        assert_eq!(filtered, vec![(0, 0)]);
        assert_eq!(candidates, 1);
        eprintln!("稀疏面 fixture: 2500 对，完整关系计算候选 {candidates}；baseline={baseline:?}, prefiltered={optimized:?}");
    }
    #[test]
    #[ignore = "release performance baseline; run explicitly with --ignored --nocapture"]
    fn spatial_performance_baseline() {
        let dissolved: Vec<_> = (0..400)
            .map(|i| square((i % 20) as f64 * 0.02, (i / 20) as f64 * 0.02, 0.01))
            .collect();
        let mut wide = square(0., 0., 1.);
        for i in 0..600 {
            wide["properties"][format!("field_{i}")] = json!("value".repeat(20));
        }
        let source = vec![square(0.1, 0.1, 0.5); 12];
        let targets: Vec<_> = (0..700)
            .map(|i| point((i % 35) as f64 * 0.01, (i / 35) as f64 * 0.01))
            .collect();
        let points: Vec<_> = (0..300)
            .map(|i| {
                point(
                    (i % 30) as f64 * 0.01 + 0.002,
                    (i / 30) as f64 * 0.01 + 0.002,
                )
            })
            .collect();
        for (name, input, target) in [
            ("dissolve", dissolved.as_slice(), None),
            (
                "intersection",
                source.as_slice(),
                Some(std::slice::from_ref(&wide)),
            ),
            ("nearest", points.as_slice(), Some(targets.as_slice())),
        ] {
            analyze(name, &json!({}), input, target).unwrap();
            let mut samples = Vec::new();
            for _ in 0..20 {
                let start = std::time::Instant::now();
                let result = analyze(name, &json!({}), input, target).unwrap();
                std::hint::black_box(result);
                samples.push(start.elapsed().as_secs_f64() * 1000.);
            }
            samples.sort_by(f64::total_cmp);
            println!(
                "{}",
                json!({"benchmark":name,"iterations":20,"sourceCount":input.len(),"targetCount":target.map_or(0, |t| t.len()),"medianMs":(samples[9]+samples[10])/2.,"p95Ms":samples[18],"samplesMs":samples})
            );
        }
    }

    fn point(x: f64, y: f64) -> Value {
        json!({"type":"Feature","geometry":{"type":"Point","coordinates":[x,y]},"properties":{"name":"keep","_zgis_join":"original"}})
    }
    #[test]
    fn point_nearest_index_matches_ellipsoidal_bruteforce_globally_and_ties() {
        use geo::{Distance, Geodesic};
        let mut seed = 12345678u64;
        let mut random = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 11) as f64 / ((1u64 << 53) as f64)
        };
        let mut targets: Vec<_> = (0..250)
            .map(|_| point(random() * 360. - 180., random() * 180. - 90.))
            .collect();
        targets.extend([
            point(-179.99, 89.999),
            point(179.99, -89.999),
            point(0., 0.),
            point(0., 0.),
        ]);
        let mut sources: Vec<_> = (0..120)
            .map(|_| point(random() * 360. - 180., random() * 180. - 90.))
            .collect();
        sources.extend([
            point(180., 89.999),
            point(-180., -89.999),
            point(120., 90.),
            point(0., 0.),
        ]);
        let target_geometry = decode(&targets, false).unwrap();
        let result = analyze("nearest", &json!({}), &sources, Some(&targets)).unwrap();
        for (i, source) in decode(&sources, false).unwrap().iter().enumerate() {
            let Geometry::Point(a) = source else {
                unreachable!()
            };
            let expected = target_geometry
                .iter()
                .enumerate()
                .map(|(j, g)| {
                    let Geometry::Point(b) = g else {
                        unreachable!()
                    };
                    (j, Geodesic.distance(*a, *b))
                })
                .min_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)))
                .unwrap();
            let actual = &result["features"][i]["properties"]["_zgis_nearest"];
            assert_eq!(actual["targetIndex"], expected.0, "source {i}");
            assert_eq!(actual["distanceMeters"], expected.1, "source {i}");
        }
        assert!(
            result["analysis"]["exactDistanceEvaluations"]
                .as_u64()
                .unwrap()
                < 1200
        );
    }

    #[test]
    fn point_nearest_handles_ten_thousand_by_ten_thousand_without_cartesian_work() {
        let source: Vec<_> = (0..10_000)
            .map(|i| point((i % 100) as f64 * 0.01, (i / 100) as f64 * 0.01))
            .collect();
        let result = analyze("nearest", &json!({}), &source, Some(&source)).unwrap();
        assert_eq!(result["features"].as_array().unwrap().len(), 10_000);
        assert_eq!(result["analysis"]["exactDistanceEvaluations"], 10_000);
        for (i, f) in result["features"].as_array().unwrap().iter().enumerate() {
            assert_eq!(f["properties"]["_zgis_nearest"]["targetIndex"], i);
            assert_eq!(f["properties"]["_zgis_nearest"]["distanceMeters"], 0.);
        }
    }

    #[test]
    fn point_nearest_dense_equal_points_exhaust_actual_budget_without_partial_results() {
        let sources = vec![point(0., 0.); 1001];
        let targets = vec![point(0., 0.); 1000];
        let error = analyze("nearest", &json!({}), &sources, Some(&targets)).unwrap_err();
        assert!(error.contains("实际空间候选对超过 1000000"));
        assert!(error.contains("未返回截断结果"));
    }

    #[test]
    fn balanced_dissolve_preserves_holes_area_xyz_and_budget() {
        let mut source = vec![
            hole_polygon(),
            square(5., 5., 0.2),
            square(5.1, 5., 0.2),
            square(7., 7., 0.2),
        ];
        for (i, f) in source.iter_mut().enumerate() {
            add_z(f, (i + 1) as f64 * 10.);
        }
        let original = source.clone();
        let geometries = decode(&source, false).unwrap();
        let sequential = geometries
            .iter()
            .map(|g| polygon(g).unwrap())
            .reduce(|a, b| a.union(&b))
            .unwrap();
        let result = analyze("dissolve", &json!({}), &source, None).unwrap();
        let actual =
            polygon(&decode(result["features"].as_array().unwrap(), false).unwrap()[0]).unwrap();
        assert!((actual.unsigned_area() - sequential.unsigned_area()).abs() < 1e-7);
        assert!(actual.xor(&sequential).unsigned_area() < 1e-7);
        assert!(all_xyz(&result["features"][0]["geometry"]["coordinates"]));
        assert_eq!(source, original);
        // A disjoint union must not quantize untouched points or discard known Z.
        let independent = analyze(
            "dissolve",
            &json!({}),
            &[source[0].clone(), source[3].clone()],
            None,
        )
        .unwrap();
        let coordinates = independent["features"][0]["geometry"]["coordinates"]
            .as_array()
            .unwrap();
        assert_eq!(coordinates.len(), 2);
        assert!(coordinates.iter().any(|p| p
            == &derived_feature(&source[0], Some(&geometries[0]), json!({}))["geometry"]
                ["coordinates"]));
        assert!(coordinates.iter().any(|p| p
            == &derived_feature(&source[3], Some(&geometries[3]), json!({}))["geometry"]
                ["coordinates"]));
        let parts = geometries
            .iter()
            .map(|g| (polygon(g).unwrap(), Elevations::default()))
            .collect();
        assert!(
            balanced_union(parts, &mut OverlayBudget(MAX_METRIC_WORK_VERTICES))
                .err()
                .unwrap()
                .contains("累计处理顶点")
        );
    }

    #[test]
    fn cancelled_algorithms_and_budget_checks_return_no_partial_result() {
        let source = vec![square(0., 0., 1.)];
        for name in ["intersection", "dissolve", "nearest", "buffer", "spatial_query", "topology_check", "clean_geometries"] {
            let result = crate::with_checkpoint(|| Err("ANALYSIS_CANCELLED: test".into()), || analyze(name, &json!({}), &source, Some(&source)));
            assert!(result.unwrap_err().contains("ANALYSIS_CANCELLED"));
        }
        assert!(crate::with_checkpoint(|| Err("ANALYSIS_CANCELLED: test".into()), || OverlayBudget(0).vertices(1)).unwrap_err().contains("CANCELLED"));
        assert!(OverlayBudget(MAX_METRIC_WORK_VERTICES)
            .vertices(1)
            .unwrap_err()
            .contains("累计处理顶点"));
    }

    #[test]
    #[ignore = "release preparation profile; run explicitly with --ignored --nocapture"]
    fn spatial_preparation_profile() {
        let points: Vec<_> = (0..10_000)
            .map(|i| point((i % 100) as f64 * 0.01, (i / 100) as f64 * 0.01))
            .collect();
        let mut decode_samples = Vec::new();
        let mut index_samples = Vec::new();
        let mut total_samples = Vec::new();
        for _ in 0..20 {
            let start = std::time::Instant::now();
            let decoded = decode(&points, false).unwrap();
            decode_samples.push(start.elapsed().as_secs_f64() * 1000.);
            let start = std::time::Instant::now();
            let tree = RTree::bulk_load(
                decoded
                    .iter()
                    .enumerate()
                    .map(|(id, g)| {
                        let Geometry::Point(p) = g else {
                            unreachable!()
                        };
                        IndexedSpherePoint {
                            id,
                            xyz: unit_sphere(*p),
                        }
                    })
                    .collect(),
            );
            std::hint::black_box(tree);
            index_samples.push(start.elapsed().as_secs_f64() * 1000.);
            let start = std::time::Instant::now();
            std::hint::black_box(analyze("nearest", &json!({}), &points, Some(&points)).unwrap());
            total_samples.push(start.elapsed().as_secs_f64() * 1000.);
        }
        decode_samples.sort_by(f64::total_cmp);
        index_samples.sort_by(f64::total_cmp);
        total_samples.sort_by(f64::total_cmp);
        println!(
            "{}",
            json!({"benchmark":"preparation_10000_points","iterations":20,"decodeMedianMs":(decode_samples[9]+decode_samples[10])/2.,"indexMedianMs":(index_samples[9]+index_samples[10])/2.,"nearestFullMedianMs":(total_samples[9]+total_samples[10])/2.})
        );
    }

    #[test]
    fn intersection_merges_wide_properties_once_without_changing_collision_rules() {
        let mut a = square(0., 0., 1.);
        a["properties"]["target_field_0"] = json!("existing");
        a["properties"]["target_field_0_"] = json!("existing2");
        let mut b = a.clone();
        b["properties"] = json!({});
        for i in 0..1000 {
            b["properties"][format!("field_{i}")] = json!({"nested":[i,"keep"]});
        }
        let original = (a.clone(), b.clone());
        let result = analyze(
            "intersection",
            &json!({}),
            std::slice::from_ref(&a),
            Some(std::slice::from_ref(&b)),
        )
        .unwrap();
        let properties = &result["features"][0]["properties"];
        assert_eq!(properties["target_field_0"], "existing");
        assert_eq!(properties["target_field_0_"], "existing2");
        assert_eq!(properties["target_field_0__"], json!({"nested":[0,"keep"]}));
        assert_eq!(
            properties["target_field_999"],
            json!({"nested":[999,"keep"]})
        );
        assert_eq!((a, b), original);
        let mut a = square(0., 0., 1.);
        a["properties"] = Value::Null;
        let mut b = a.clone();
        b["properties"] = json!({});
        let result = analyze("intersection", &json!({}), &[a], Some(&[b])).unwrap();
        assert!(result["features"][0]["properties"].is_null());
    }
    fn square(x: f64, y: f64, size: f64) -> Value {
        json!({"type":"Feature","geometry":{"type":"Polygon","coordinates":[[[x,y],[x+size,y],[x+size,y+size],[x,y+size],[x,y]]]},"properties":{}})
    }
    #[test]
    fn predicates_holes_and_boundary() {
        let polygon = json!({"type":"Feature","geometry":{"type":"Polygon","coordinates":[[[0,0],[4,0],[4,4],[0,4],[0,0]],[[1,1],[1,3],[3,3],[3,1],[1,1]]]},"properties":{}});
        let source = vec![point(0.5, 0.5), point(2., 2.), point(0., 2.)];
        let out = analyze(
            "spatial_query",
            &json!({"predicate":"within"}),
            &source,
            Some(std::slice::from_ref(&polygon)),
        )
        .unwrap();
        assert_eq!(out["features"].as_array().unwrap().len(), 1);
        let out = analyze(
            "spatial_query",
            &json!({"predicate":"touches"}),
            &source,
            Some(&[polygon]),
        )
        .unwrap();
        assert_eq!(
            out["features"][0]["geometry"]["coordinates"],
            json!([0., 2.])
        );
    }
    #[test]
    fn join_preserves_existing_properties() {
        let out = analyze(
            "spatial_join",
            &json!({}),
            &[point(0.5, 0.5)],
            Some(&[square(0., 0., 1.)]),
        )
        .unwrap();
        assert_eq!(out["features"][0]["properties"]["_zgis_join"], "original");
        assert_eq!(out["features"][0]["properties"]["_zgis_join_"]["count"], 1);
    }
    #[test]
    fn indexed_sparse_inputs_exceed_cartesian_budget_without_failure() {
        let source: Vec<_> = (0..1415).map(|i| point(i as f64 * 0.001, 0.)).collect();
        let target: Vec<_> = (0..1001).map(|i| point(i as f64 * 0.001, 0.)).collect();
        let query = analyze("spatial_query", &json!({}), &source[..1001], Some(&target)).unwrap();
        assert_eq!(query["features"].as_array().unwrap().len(), 1001);
        let topology = analyze("topology_check", &json!({}), &source, None).unwrap();
        assert_eq!(topology["valid"], true);
        let disjoint = analyze(
            "spatial_query",
            &json!({"predicate":"disjoint"}),
            &source,
            Some(&target),
        )
        .unwrap();
        assert_eq!(disjoint["features"].as_array().unwrap().len(), 414);
    }
    #[test]
    fn sparse_masks_skip_all_union_and_overlay_work() {
        let source: Vec<_> = (0..1001)
            .map(|i| square(i as f64 * 0.01, 0., 0.001))
            .collect();
        let target: Vec<_> = (0..1001)
            .map(|i| square(i as f64 * 0.01, 1., 0.001))
            .collect();
        for (name, expected) in [
            ("clip", 0),
            ("difference", 1001),
            ("symmetric_difference", 2002),
        ] {
            OVERLAY_CALLS.with(|v| v.set(0));
            let output = analyze(name, &json!({}), &source, Some(&target)).unwrap();
            assert_eq!(
                output["features"].as_array().unwrap().len(),
                expected,
                "{name}"
            );
            OVERLAY_CALLS.with(|v| {
                assert_eq!(
                    v.get(),
                    0,
                    "{name} must not construct any masks or call overlays"
                )
            });
            if name == "difference" {
                assert_eq!(output["features"], json!(source));
            }
        }
    }
    #[test]
    fn local_mask_charges_intermediate_work_before_union() {
        let pool = vec![polygon(&decode(&[square(0., 0., 1.)], false).unwrap()[0]).unwrap()];
        let mut budget = OverlayBudget(MAX_METRIC_WORK_VERTICES);
        assert!(local_mask(&pool, &[0], &mut budget)
            .unwrap_err()
            .contains("累计处理顶点"));
    }
    #[test]
    fn clean_rejects_unsupported_extent_without_removing_valid_geometry() {
        let source = json!({"type":"Feature","geometry":{"type":"MultiPoint","coordinates":[[-170.,0.],[170.,0.]]},"properties":{}});
        assert!(analyze("clean_geometries", &json!({}), &[source], None)
            .unwrap_err()
            .contains("能力限制"));
    }
    #[test]
    fn nearest_rejects_repeated_nonpoint_vertex_work_before_projection() {
        let coordinates: Vec<_> = (0..2001).map(|i| json!([i as f64 * 0.00001, 0.])).collect();
        let source = json!({"type":"Feature","geometry":{"type":"LineString","coordinates":coordinates},"properties":{}});
        let target = vec![point(0., 0.); 5000];
        assert!(analyze("nearest", &json!({}), &[source], Some(&target))
            .unwrap_err()
            .contains("累计处理顶点"));
    }
    #[test]
    fn indexed_sparse_polygon_overlay_and_point_count_match_expected() {
        let source: Vec<_> = (0..1001)
            .map(|i| square(i as f64 * 0.01, 0., 0.001))
            .collect();
        let target: Vec<_> = (0..1001)
            .map(|i| square(i as f64 * 0.01, 1., 0.001))
            .collect();
        let overlay = analyze("intersection", &json!({}), &source, Some(&target)).unwrap();
        assert!(overlay["features"].as_array().unwrap().is_empty());
        let points: Vec<_> = (0..1001)
            .map(|i| point(i as f64 * 0.01 + 0.0005, 0.0005))
            .collect();
        let count = analyze("count_points", &json!({}), &source, Some(&points)).unwrap();
        assert!(count["features"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["properties"]["_zgis_point_count"] == 1));
    }
    #[test]
    fn nearest_nonpoint_approximation_is_pair_local_and_explicit() {
        let source = square(0., 70., 0.001);
        let target = [square(0.01, 70., 0.001)];
        let one = analyze("nearest", &json!({}), std::slice::from_ref(&source), Some(&target)).unwrap();
        let batch = analyze(
            "nearest",
            &json!({}),
            &[source, square(0., 74., 0.001)],
            Some(&target),
        )
        .unwrap();
        assert_eq!(
            one["features"][0]["properties"]["_zgis_nearest"],
            batch["features"][0]["properties"]["_zgis_nearest"]
        );
        assert_eq!(
            one["features"][0]["properties"]["_zgis_nearest"]["geodesic"],
            false
        );
        assert_eq!(one["analysis"]["geodesic"], false);
    }
    #[test]
    fn spatial_index_dense_candidates_fail_without_partial_success() {
        let bounds = vec![Some(geo::Rect::new((0., 0.), (1., 1.))); 1001];
        let index = SpatialIndex::new(&bounds);
        let mut budget = PairBudget(0);
        for _ in 0..999 {
            index.candidates(bounds[0], &mut budget).unwrap();
        }
        assert!(index
            .candidates(bounds[0], &mut budget)
            .unwrap_err()
            .contains("候选对"));
    }
    #[test]
    fn existence_query_only_charges_visited_candidates_and_honors_failure() {
        let bounds = Some(geo::Rect::new((0., 0.), (1., 1.)));
        let index = SpatialIndex::new(&vec![bounds; 1001]);
        let mut budget = PairBudget(0);
        assert!(index
            .any_candidate(bounds, &mut budget, |_| Ok(true))
            .unwrap());
        assert_eq!(budget.0, 1);
        let error = index.any_candidate(bounds, &mut budget, |_| Err("ANALYSIS_CANCELLED".into()));
        assert_eq!(error.unwrap_err(), "ANALYSIS_CANCELLED");
        let mut budget = PairBudget(MAX_PAIRS);
        let mut called = false;
        assert!(index
            .any_candidate(bounds, &mut budget, |_| {
                called = true;
                Ok(true)
            })
            .is_err());
        assert!(!called, "超限后不能继续几何计算或交付部分结果");
    }
    #[test]
    fn dense_existence_query_short_circuits_without_changing_source_order() {
        let source: Vec<_> = (0..1001)
            .map(|i| {
                let mut f = point(0., 0.);
                f["id"] = json!(i);
                f
            })
            .collect();
        let target = vec![point(0., 0.); 1001];
        let output = analyze("spatial_query", &json!({}), &source, Some(&target)).unwrap();
        assert_eq!(output["features"], json!(source));
        let output = analyze(
            "spatial_query",
            &json!({"predicate":"disjoint"}),
            &source,
            Some(&target),
        )
        .unwrap();
        assert!(output["features"].as_array().unwrap().is_empty());
        // touches 无匹配，仍须计入全部候选，不因短路优化放松百万候选上限。
        assert!(analyze(
            "spatial_query",
            &json!({"predicate":"touches"}),
            &source,
            Some(&target)
        )
        .unwrap_err()
        .contains("候选对"));
    }
    fn large_point_fixture() -> Vec<Value> {
        (0..MAX_FEATURES).map(|i| {
            json!({"type":"Feature","id":i,"geometry":{"type":"Point","coordinates":[(i % 1000) as f64 / 100.,(i / 1000) as f64 / 100.]},"properties":{"row":i}})
        }).collect()
    }
    #[test]
    fn hundred_thousand_points_summary_and_sparse_query_preserve_data() {
        let source = large_point_fixture();
        let summary = crate::input::execute("layer_summary", &json!({}), &source, None).unwrap();
        assert_eq!(summary["featureCount"], MAX_FEATURES);
        assert_eq!(summary["bbox"], json!([0., 0., 9.99, 0.99]));
        let output =
            crate::input::execute("spatial_query", &json!({}), &source, Some(&source)).unwrap();
        assert_eq!(output["features"], json!(source));
        let too_many = vec![point(0., 0.); MAX_FEATURES + 1];
        assert!(
            crate::input::execute("layer_summary", &json!({}), &too_many, None)
                .unwrap_err()
                .contains("100000")
        );
    }
    #[test]
    #[ignore = "release 大数据基准，排除编译与夹具创建，不代表原生显示或内存峰值"]
    fn large_point_analysis_performance() {
        let source = large_point_fixture();
        for operation in ["layer_summary", "spatial_query"] {
            let target = (operation == "spatial_query").then_some(source.as_slice());
            crate::input::execute(operation, &json!({}), &source, target).unwrap();
            let mut samples = Vec::new();
            for _ in 0..5 {
                let start = std::time::Instant::now();
                let result = crate::input::execute(operation, &json!({}), &source, target).unwrap();
                samples.push(start.elapsed().as_secs_f64() * 1000.);
                if operation == "spatial_query" {
                    assert_eq!(result["features"].as_array().unwrap().len(), MAX_FEATURES);
                } else {
                    assert_eq!(result["featureCount"], MAX_FEATURES);
                }
            }
            samples.sort_by(f64::total_cmp);
            println!(
                "{}",
                json!({"benchmark":"100000_grid_points","operation":operation,"iterations":5,"medianMs":samples[2],"minMs":samples[0],"maxMs":samples[4],"scope":"input validation, decode, analysis and output validation; excludes fixture, build, IPC, rendering and RSS"})
            );
        }
    }
    #[test]
    fn query_rejects_bbox_and_target_instead_of_unioning_them() {
        assert!(analyze(
            "spatial_query",
            &json!({"bbox":[0.,0.,1.,1.]}),
            &[point(0., 0.)],
            Some(&[point(2., 2.)])
        )
        .unwrap_err()
        .contains("二选一"));
    }
    #[test]
    fn nearest_high_latitude_geodesic_is_independent_of_other_sources() {
        let target = [point(0.01, 74.), point(0.01, 70.)];
        let one = analyze("nearest", &json!({}), &[point(0., 74.)], Some(&target)).unwrap();
        let batch = analyze(
            "nearest",
            &json!({}),
            &[point(0., 74.), point(0., 70.)],
            Some(&target),
        )
        .unwrap();
        let a = &one["features"][0]["properties"]["_zgis_nearest"];
        assert_eq!(a, &batch["features"][0]["properties"]["_zgis_nearest"]);
        // WGS84 prime-vertical radius at latitude 74 degrees gives 307.79 m.
        assert!((a["distanceMeters"].as_f64().unwrap() - 307.79).abs() < 0.1);
        assert_eq!(one["analysis"]["geodesic"], true);
    }
    #[test]
    fn clean_reports_null_empty_and_invalid_without_mutating_source() {
        let source = vec![
            point(0., 0.),
            json!({"type":"Feature","geometry":null,"properties":{"name":"null"}}),
            json!({"type":"Feature","geometry":{"type":"LineString","coordinates":[]},"properties":{}}),
        ];
        let before = source.clone();
        let report = analyze("topology_check", &json!({}), &source, None).unwrap();
        assert_eq!(report["issues"].as_array().unwrap().len(), 2);
        let clean = analyze("clean_geometries", &json!({}), &source, None).unwrap();
        assert_eq!(clean["features"], json!([source[0]]));
        assert_eq!(clean["analysis"]["removedCount"], 2);
        assert_eq!(clean["analysis"]["removed"][0]["featureIndex"], 1);
        assert_eq!(source, before);
        let large = vec![source[1].clone(); 101];
        let clean = analyze("clean_geometries", &json!({}), &large, None).unwrap();
        assert_eq!(clean["analysis"]["removedCount"], 101);
        assert_eq!(clean["analysis"]["removed"].as_array().unwrap().len(), 100);
        assert_eq!(clean["analysis"]["removedTruncated"], true);
    }
    #[test]
    fn topology_distinguishes_exact_and_rotated_ring_duplicates() {
        let a = square(0., 0., 1.);
        let mut b = a.clone();
        b["geometry"]["coordinates"][0] = json!([[1., 0.], [1., 1.], [0., 1.], [0., 0.], [1., 0.]]);
        let report = analyze("topology_check", &json!({}), &[a.clone(), b], None).unwrap();
        assert_eq!(report["issues"][0]["kind"], "topological_duplicate");
        let report = analyze("topology_check", &json!({}), &[a.clone(), a], None).unwrap();
        assert_eq!(report["issues"][0]["kind"], "duplicate_geometry");
    }
    #[test]
    fn nearest_latitude_and_meters() {
        let out = analyze(
            "nearest",
            &json!({}),
            &[point(0., 60.)],
            Some(&[point(0.01, 60.), point(0., 60.01)]),
        )
        .unwrap();
        let info = &out["features"][0]["properties"]["_zgis_nearest"];
        assert_eq!(info["targetIndex"], 0);
        let distance = info["distanceMeters"].as_f64().unwrap();
        assert!((distance - 558.).abs() < 1.);
        assert_eq!(out["analysis"]["geodesic"], true);
        assert!(analyze(
            "nearest",
            &json!({}),
            &[point(0., 80.)],
            Some(&[point(0.01, 80.)])
        )
        .is_ok());
    }
    #[test]
    fn topology_reports_bowtie_without_running_overlay() {
        let bad = json!({"type":"Feature","geometry":{"type":"Polygon","coordinates":[[[0,0],[1,1],[0,1],[1,0],[0,0]]]},"properties":{}});
        let out = analyze("topology_check", &json!({}), std::slice::from_ref(&bad), None).unwrap();
        assert_eq!(out["issues"][0]["kind"], "invalid_geometry");
        assert!(analyze("buffer", &json!({"distanceMeters":10}), &[bad], None).is_err());
    }
    #[test]
    fn buffer_has_expected_extent() {
        let out = analyze(
            "buffer",
            &json!({"distanceMeters":1000}),
            &[point(0., 0.)],
            None,
        )
        .unwrap();
        let geometries = decode(out["features"].as_array().unwrap(), false).unwrap();
        let rect = geometries[0].bounding_rect().unwrap();
        assert!((rect.max().x - 0.008993).abs() < 0.00002);
    }
    #[test]
    fn overlay_clip_and_dissolve_area() {
        use geo::Area;
        let source = vec![square(0., 0., 2.), square(1., 0., 2.)];
        let out = analyze("dissolve", &json!({}), &source, None).unwrap();
        let g = decode(out["features"].as_array().unwrap(), false).unwrap();
        assert!((polygon(&g[0]).unwrap().unsigned_area() - 6.).abs() < 1e-9);
        let out = analyze(
            "clip",
            &json!({}),
            &source[..1],
            Some(&[square(1., 1., 2.)]),
        )
        .unwrap();
        let g = decode(out["features"].as_array().unwrap(), false).unwrap();
        assert!((polygon(&g[0]).unwrap().unsigned_area() - 1.).abs() < 1e-9);
    }
    #[test]
    fn rejects_unsafe_dimension_and_parameters() {
        let mut p = point(0., 0.);
        p["geometry"]["coordinates"] = json!([0, 0, 1, 2]);
        assert!(analyze("layer_summary", &json!({}), &[p], None).is_err());
        assert!(analyze("layer_summary", &json!({"unknown":true}), &[], None).is_err());
        assert!(analyze(
            "spatial_query",
            &json!({"bbox":[170,-5,-170,5]}),
            &[point(0., 0.)],
            None
        )
        .is_err());
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn run_sequential<T>(f: impl FnOnce() -> T) -> T {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                FORCE_SEQUENTIAL.with(|flag| flag.set(false));
            }
        }
        FORCE_SEQUENTIAL.with(|flag| flag.set(true));
        let _reset = Reset;
        f()
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn rayon_parallel_matches_sequential_exactly_across_all_12_operators() {
        let count = 520usize;
        let polys: Vec<Value> = (0..count)
            .map(|i| {
                let x = 114.0 + (i % 26) as f64 * 0.02;
                let y = 30.0 + (i / 26) as f64 * 0.02;
                json!({
                    "type": "Feature",
                    "id": i,
                    "geometry": {
                        "type": "Polygon",
                        "coordinates": [[
                            [x, y],
                            [x + 0.015, y],
                            [x + 0.015, y + 0.015],
                            [x, y + 0.015],
                            [x, y]
                        ]]
                    },
                    "properties": { "val": i as f64 * 1.5, "label": format!("p_{i}") }
                })
            })
            .collect();

        let pts: Vec<Value> = (0..count)
            .map(|i| {
                let x = 114.005 + (i % 26) as f64 * 0.02;
                let y = 30.005 + (i / 26) as f64 * 0.02;
                json!({
                    "type": "Feature",
                    "id": i,
                    "geometry": { "type": "Point", "coordinates": [x, y] },
                    "properties": { "val": i }
                })
            })
            .collect();

        let target_polys = vec![
            square(114.0, 30.0, 0.2),
            square(114.25, 30.15, 0.2),
        ];
        let target_pts: Vec<Value> = (0..40)
            .map(|i| point(114.01 + i as f64 * 0.012, 30.01 + (i % 10) as f64 * 0.03))
            .collect();

        type ParallelCase<'a> = (&'static str, Value, &'a [Value], Option<&'a [Value]>);
        let cases: Vec<ParallelCase<'_>> = vec![
            ("buffer", json!({"distanceMeters": 50}), &polys, None),
            ("simplify", json!({"toleranceMeters": 5}), &polys, None),
            ("centroid", json!({}), &polys, None),
            ("point_on_surface", json!({}), &polys, None),
            ("convex_hull", json!({}), &polys, None),
            ("envelope", json!({}), &polys, None),
            ("geometry_attributes", json!({}), &polys, None),
            (
                "calculate_field",
                json!({"outputField": "calc", "expression": "if([val] > 100, round($area + [val], 2), -1)"}),
                &polys,
                None,
            ),
            ("spatial_query", json!({"predicate": "intersects"}), &polys, Some(&target_polys)),
            ("spatial_query", json!({"predicate": "disjoint"}), &polys, Some(&target_polys)),
            ("nearest", json!({}), &pts, Some(&target_pts)),
            ("count_points", json!({}), &polys, Some(&target_pts)),
        ];

        for (op, args, src, tgt) in cases {
            let par_res = analyze(op, &args, src, tgt)
                .unwrap_or_else(|e| panic!("parallel {op} failed: {e}"));
            let seq_res = run_sequential(|| {
                analyze(op, &args, src, tgt)
                    .unwrap_or_else(|e| panic!("sequential {op} failed: {e}"))
            });
            assert_eq!(par_res, seq_res, "parallel != sequential for {op}");
        }

        // fix_geometries: 混合有效面、未闭合/顺时针面与退化面
        let mut dirty_polys = polys.clone();
        for i in (0..count).step_by(5) {
            let x = 114.0 + (i % 26) as f64 * 0.02;
            let y = 30.0 + (i / 26) as f64 * 0.02;
            dirty_polys[i] = json!({
                "type": "Feature",
                "id": i,
                "geometry": {
                    "type": "Polygon",
                    "coordinates": [[
                        [x, y],
                        [x, y + 0.015],
                        [x + 0.015, y + 0.015],
                        [x + 0.015, y]
                    ]]
                },
                "properties": { "val": i }
            });
        }
        let par_fix = analyze("fix_geometries", &json!({"invalidPolicy": "drop"}), &dirty_polys, None).unwrap();
        let seq_fix = run_sequential(|| {
            analyze("fix_geometries", &json!({"invalidPolicy": "drop"}), &dirty_polys, None).unwrap()
        });
        assert_eq!(par_fix, seq_fix, "parallel != sequential for fix_geometries");

        // 验证并行分块路径仍能响应主线程取消钩子（checkpoint）
        let cancel_err = crate::with_checkpoint(|| Err("用户已取消".into()), || {
            analyze("buffer", &json!({"distanceMeters": 50}), &polys, None)
        })
        .unwrap_err();
        assert_eq!(cancel_err, "用户已取消");
    }

    #[test]
    fn analyze_columnar_matches_analyze_for_summary_and_spatial_query() {
        let polys: Vec<Value> = (0..300)
            .map(|i| {
                let x = 114.0 + (i % 20) as f64 * 0.02;
                let y = 30.0 + (i / 20) as f64 * 0.02;
                json!({
                    "type": "Feature",
                    "id": i,
                    "geometry": {
                        "type": "Polygon",
                        "coordinates": [[[x, y], [x + 0.01, y], [x + 0.01, y + 0.01], [x, y + 0.01], [x, y]]]
                    },
                    "properties": { "idx": i }
                })
            })
            .collect();
        let targets = vec![square(114.05, 30.05, 0.1)];

        let src_col = crate::columnar::ColumnarLayer::from_features(&polys, 1).unwrap();
        let tgt_col = crate::columnar::ColumnarLayer::from_features(&targets, 1).unwrap();

        let sum_json = analyze("layer_summary", &json!({}), &polys, None).unwrap();
        let sum_col = crate::analyze_columnar("layer_summary", &json!({}), &src_col, None).unwrap();
        assert_eq!(sum_json, sum_col);

        for pred in ["intersects", "within", "contains", "disjoint"] {
            let args = json!({"predicate": pred});
            let q_json = analyze("spatial_query", &args, &polys, Some(&targets)).unwrap();
            let q_col =
                crate::analyze_columnar("spatial_query", &args, &src_col, Some(&tgt_col)).unwrap();
            assert_eq!(
                q_json["features"].as_array().unwrap().len(),
                q_col["features"].as_array().unwrap().len(),
                "spatial_query target mismatch for {pred}"
            );
            let ids_json: Vec<_> = q_json["features"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| f["id"].clone())
                .collect();
            let ids_col: Vec<_> = q_col["features"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| f["id"].clone())
                .collect();
            assert_eq!(ids_json, ids_col, "spatial_query target ids mismatch for {pred}");

            let bbox_args = json!({"predicate": pred, "bbox": [114.05, 30.05, 114.15, 30.15]});
            let qb_json = analyze("spatial_query", &bbox_args, &polys, None).unwrap();
            let qb_col =
                crate::analyze_columnar("spatial_query", &bbox_args, &src_col, None).unwrap();
            let b_ids_json: Vec<_> = qb_json["features"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| f["id"].clone())
                .collect();
            let b_ids_col: Vec<_> = qb_col["features"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| f["id"].clone())
                .collect();
            assert_eq!(b_ids_json, b_ids_col, "spatial_query bbox ids mismatch for {pred}");
        }
    }
}
