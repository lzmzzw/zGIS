//! 紧凑结构体数组（SoA）矢量图层存储与持久化惰性 R-tree 索引。
//!
//! 避免为每个坐标顶点分配 `serde_json::Value` 堆对象，将所有 XY/Z 坐标存放在连续 `f64` 缓冲区中，
//! 并通过 `Arc<serde_json::Map<String, Value>>` 实现过滤/叠置场景下的属性零拷贝共享。

use geo::{Coord, Geometry, LineString, MultiLineString, MultiPoint, MultiPolygon, Point, Polygon};
use rstar::{RTree, RTreeObject, AABB};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Number, Value};
use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

/// 要素几何类型标签（单字节紧凑存储）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum GeomTag {
    Null = 0,
    Point = 1,
    LineString = 2,
    Polygon = 3,
    MultiPoint = 4,
    MultiLineString = 5,
    MultiPolygon = 6,
}

impl GeomTag {
    pub fn as_geojson_type(self) -> Option<&'static str> {
        match self {
            Self::Null => None,
            Self::Point => Some("Point"),
            Self::LineString => Some("LineString"),
            Self::Polygon => Some("Polygon"),
            Self::MultiPoint => Some("MultiPoint"),
            Self::MultiLineString => Some("MultiLineString"),
            Self::MultiPolygon => Some("MultiPolygon"),
        }
    }
}

/// R-tree 节点条目：记录要素索引及其轴对齐二维包络。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IndexedEnvelope {
    pub feature_index: usize,
    envelope: AABB<[f64; 2]>,
}

impl IndexedEnvelope {
    pub fn new(feature_index: usize, bbox: [f64; 4]) -> Self {
        Self {
            feature_index,
            envelope: AABB::from_corners([bbox[0], bbox[1]], [bbox[2], bbox[3]]),
        }
    }

    pub fn bbox(&self) -> [f64; 4] {
        let lower = self.envelope.lower();
        let upper = self.envelope.upper();
        [lower[0], lower[1], upper[0], upper[1]]
    }
}

impl RTreeObject for IndexedEnvelope {
    type Envelope = AABB<[f64; 2]>;

    fn envelope(&self) -> Self::Envelope {
        self.envelope
    }
}

/// 面向 GPU / WebGL 传输的紧凑扁平渲染缓冲区（f32 XY + 拓扑偏移表）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlatRenderBuffers {
    pub positions_xy: Vec<f32>,
    pub geometry_types: Vec<GeomTag>,
    pub ring_offsets: Vec<u32>,
    pub part_offsets: Vec<u32>,
    pub geom_offsets: Vec<u32>,
    pub vertex_count: usize,
    pub feature_count: usize,
}

/// 紧凑列式矢量图层：连续坐标缓冲 + 持久化惰性 `OnceLock<RTree>` + 零拷贝 `Arc` 属性共享。
#[derive(Debug)]
pub struct ColumnarLayer {
    geometry_types: Vec<GeomTag>,
    coords_xy: Vec<f64>,
    coords_z: Option<Vec<f64>>,
    feature_has_z: Vec<bool>,
    ring_offsets: Vec<u32>,
    part_offsets: Vec<u32>,
    geom_offsets: Vec<u32>,
    bboxes: Vec<Option<[f64; 4]>>,
    properties: Vec<Arc<Map<String, Value>>>,
    ids: Vec<Option<Value>>,
    valid_verified: bool,
    version: u64,
    coord_count: usize,
    estimated_json_bytes: usize,
    rtree: OnceLock<Arc<RTree<IndexedEnvelope>>>,
}

impl Clone for ColumnarLayer {
    fn clone(&self) -> Self {
        let rtree = OnceLock::new();
        if let Some(tree) = self.rtree.get() {
            let _ = rtree.set(Arc::clone(tree));
        }
        Self {
            geometry_types: self.geometry_types.clone(),
            coords_xy: self.coords_xy.clone(),
            coords_z: self.coords_z.clone(),
            feature_has_z: self.feature_has_z.clone(),
            ring_offsets: self.ring_offsets.clone(),
            part_offsets: self.part_offsets.clone(),
            geom_offsets: self.geom_offsets.clone(),
            bboxes: self.bboxes.clone(),
            properties: self.properties.clone(),
            ids: self.ids.clone(),
            valid_verified: self.valid_verified,
            version: self.version,
            coord_count: self.coord_count,
            estimated_json_bytes: self.estimated_json_bytes,
            rtree,
        }
    }
}

fn push_offset(offsets: &mut Vec<u32>, value: usize) -> Result<(), String> {
    let v = u32::try_from(value).map_err(|_| "顶点总数超过 1000000")?;
    offsets.push(v);
    Ok(())
}

fn parse_coord_entry(
    v: &Value,
    feature_dim: &mut Option<usize>,
) -> Result<(f64, f64, Option<f64>), String> {
    let a = v.as_array().ok_or("坐标必须为 XY 或 XYZ 数组")?;
    if !matches!(a.len(), 2 | 3) {
        return Err("仅支持 XY/XYZ 坐标，不支持 M/ZM".into());
    }
    let z = if a.len() == 3 {
        let zv = a[2]
            .as_f64()
            .filter(|n| n.is_finite())
            .ok_or("高程 Z 必须为有限数值")?;
        Some(zv)
    } else {
        None
    };
    if feature_dim.is_some_and(|d| d != a.len()) {
        return Err("同一几何不能混合 XY 与 XYZ 坐标".into());
    }
    *feature_dim = Some(a.len());
    let x = a[0]
        .as_f64()
        .filter(|n| n.is_finite())
        .ok_or("非法坐标")?;
    let y = a[1]
        .as_f64()
        .filter(|n| n.is_finite())
        .ok_or("非法坐标")?;
    Ok((x, y, z))
}

fn update_bbox(bbox: &mut Option<[f64; 4]>, x: f64, y: f64) {
    match bbox {
        None => *bbox = Some([x, y, x, y]),
        Some(b) => {
            if x < b[0] {
                b[0] = x;
            }
            if y < b[1] {
                b[1] = y;
            }
            if x > b[2] {
                b[2] = x;
            }
            if y > b[3] {
                b[3] = y;
            }
        }
    }
}

fn num_value(v: f64) -> Value {
    let normalized = if v == 0.0 { 0.0 } else { v };
    Number::from_f64(normalized)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

fn estimate_value_json_bytes(v: &Value) -> usize {
    match v {
        Value::Null => 4,
        Value::Bool(true) => 4,
        Value::Bool(false) => 5,
        Value::Number(n) => n.to_string().len(),
        Value::String(s) => s.len() + 2,
        Value::Array(items) => {
            2 + items
                .iter()
                .map(|i| estimate_value_json_bytes(i) + 1)
                .sum::<usize>()
        }
        Value::Object(map) => {
            2 + map
                .iter()
                .map(|(k, val)| k.len() + 4 + estimate_value_json_bytes(val))
                .sum::<usize>()
        }
    }
}

/// 估算 `serde_json::Value` 树在堆上的实际内存占用（字节），用于与列式存储做内存对比与预算统计。
pub fn estimate_value_memory_bytes(v: &Value) -> usize {
    let base = std::mem::size_of::<Value>();
    match v {
        Value::Null | Value::Bool(_) => base,
        Value::Number(n) => {
            // arbitrary_precision 模式下 Number 内部持有 String 堆分配
            base + n.to_string().len().max(16) + std::mem::size_of::<String>()
        }
        Value::String(s) => base + s.capacity(),
        Value::Array(arr) => {
            base + arr.capacity() * std::mem::size_of::<Value>()
                + arr.iter().map(estimate_value_memory_bytes).sum::<usize>()
        }
        Value::Object(map) => {
            // serde_json::Map 默认使用 BTreeMap，每个条目除键值外还有节点开销
            let entry_overhead = std::mem::size_of::<String>() + std::mem::size_of::<Value>() + 24;
            base + map.len() * entry_overhead
                + map
                    .iter()
                    .map(|(k, val)| k.capacity() + estimate_value_memory_bytes(val))
                    .sum::<usize>()
        }
    }
}

fn estimate_map_memory_bytes(map: &Map<String, Value>) -> usize {
    let entry_overhead = std::mem::size_of::<String>() + std::mem::size_of::<Value>() + 24;
    std::mem::size_of::<Map<String, Value>>()
        + map.len() * entry_overhead
        + map
            .iter()
            .map(|(k, val)| k.capacity() + estimate_value_memory_bytes(val))
            .sum::<usize>()
}

impl ColumnarLayer {
    /// 从 GeoJSON Feature 切片构建紧凑列式图层。
    ///
    /// 校验所有坐标均为有限 2D/3D 数值，拒绝 4D M/ZM 与同要素混维坐标，
    /// 并一次性预计算每个要素的包围盒与总顶点数。
    pub fn from_features(features: &[Value], version: u64) -> Result<Self, String> {
        let n = features.len();
        let mut geometry_types = Vec::with_capacity(n);
        let mut coords_xy: Vec<f64> = Vec::new();
        let mut coords_z: Option<Vec<f64>> = None;
        let mut feature_has_z = Vec::with_capacity(n);
        let mut ring_offsets: Vec<u32> = Vec::with_capacity(n + 1);
        let mut part_offsets: Vec<u32> = Vec::with_capacity(n + 1);
        let mut geom_offsets: Vec<u32> = Vec::with_capacity(n + 1);
        let mut bboxes = Vec::with_capacity(n);
        let mut properties = Vec::with_capacity(n);
        let mut ids = Vec::with_capacity(n);

        ring_offsets.push(0);
        part_offsets.push(0);
        geom_offsets.push(0);

        let mut coord_count = 0usize;
        let mut estimated_json_bytes = 32usize;

        let push_vertex = |coords_xy: &mut Vec<f64>,
                           coords_z: &mut Option<Vec<f64>>,
                           coord_count: &mut usize,
                           bbox: &mut Option<[f64; 4]>,
                           x: f64,
                           y: f64,
                           z: Option<f64>| {
            coords_xy.push(x);
            coords_xy.push(y);
            if let Some(zv) = z {
                let zs = coords_z.get_or_insert_with(|| vec![0.0; *coord_count]);
                zs.push(zv);
            } else if let Some(zs) = coords_z.as_mut() {
                zs.push(0.0);
            }
            *coord_count += 1;
            update_bbox(bbox, x, y);
        };

        for (i, feat) in features.iter().enumerate() {
            crate::checkpoint()?;
            let obj = feat.as_object().ok_or("分析要素必须是对象")?;
            if obj.get("type").and_then(Value::as_str) != Some("Feature") {
                return Err("分析要素类型必须是 Feature".into());
            }

            let id = obj.get("id").cloned();
            if let Some(id_val) = &id {
                estimated_json_bytes =
                    estimated_json_bytes.saturating_add(estimate_value_json_bytes(id_val) + 8);
            }
            ids.push(id);

            let props_map = match obj.get("properties") {
                None | Some(Value::Null) => Map::new(),
                Some(Value::Object(m)) => m.clone(),
                Some(_) => return Err("分析要素属性必须是对象或 null".into()),
            };
            estimated_json_bytes = estimated_json_bytes
                .saturating_add(estimate_value_json_bytes(&Value::Object(props_map.clone())) + 48);
            properties.push(Arc::new(props_map));

            let geom_val = obj.get("geometry").unwrap_or(&Value::Null);
            if geom_val.is_null() {
                geometry_types.push(GeomTag::Null);
                feature_has_z.push(false);
                bboxes.push(None);
                push_offset(&mut geom_offsets, part_offsets.len() - 1)?;
                continue;
            }

            let kind = geom_val
                .get("type")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("要素 {i}: 缺少有效的 geometry.type"))?;
            if kind == "GeometryCollection" {
                return Err("不支持 GeometryCollection".into());
            }
            let raw_coords = geom_val.get("coordinates").unwrap_or(&Value::Null);
            let mut dim: Option<usize> = None;
            let mut bbox: Option<[f64; 4]> = None;
            let before_coords = coord_count;

            match kind {
                "Point" => {
                    let a = raw_coords.as_array().ok_or("坐标必须为 XY 或 XYZ 数组")?;
                    if !a.is_empty() {
                        let (x, y, z) = parse_coord_entry(raw_coords, &mut dim)?;
                        push_vertex(
                            &mut coords_xy,
                            &mut coords_z,
                            &mut coord_count,
                            &mut bbox,
                            x,
                            y,
                            z,
                        );
                    }
                    push_offset(&mut ring_offsets, coord_count)?;
                    push_offset(&mut part_offsets, ring_offsets.len() - 1)?;
                    push_offset(&mut geom_offsets, part_offsets.len() - 1)?;
                    geometry_types.push(GeomTag::Point);
                }
                "MultiPoint" => {
                    let pts = raw_coords.as_array().ok_or("坐标必须为 XY 或 XYZ 数组")?;
                    for pt in pts {
                        let (x, y, z) = parse_coord_entry(pt, &mut dim)?;
                        push_vertex(
                            &mut coords_xy,
                            &mut coords_z,
                            &mut coord_count,
                            &mut bbox,
                            x,
                            y,
                            z,
                        );
                    }
                    push_offset(&mut ring_offsets, coord_count)?;
                    push_offset(&mut part_offsets, ring_offsets.len() - 1)?;
                    push_offset(&mut geom_offsets, part_offsets.len() - 1)?;
                    geometry_types.push(GeomTag::MultiPoint);
                }
                "LineString" => {
                    let pts = raw_coords.as_array().ok_or("坐标必须为 XY 或 XYZ 数组")?;
                    for pt in pts {
                        let (x, y, z) = parse_coord_entry(pt, &mut dim)?;
                        push_vertex(
                            &mut coords_xy,
                            &mut coords_z,
                            &mut coord_count,
                            &mut bbox,
                            x,
                            y,
                            z,
                        );
                    }
                    push_offset(&mut ring_offsets, coord_count)?;
                    push_offset(&mut part_offsets, ring_offsets.len() - 1)?;
                    push_offset(&mut geom_offsets, part_offsets.len() - 1)?;
                    geometry_types.push(GeomTag::LineString);
                }
                "MultiLineString" => {
                    let lines = raw_coords.as_array().ok_or("坐标必须为 XY 或 XYZ 数组")?;
                    for line in lines {
                        let pts = line.as_array().ok_or("坐标必须为 XY 或 XYZ 数组")?;
                        for pt in pts {
                            let (x, y, z) = parse_coord_entry(pt, &mut dim)?;
                            push_vertex(
                                &mut coords_xy,
                                &mut coords_z,
                                &mut coord_count,
                                &mut bbox,
                                x,
                                y,
                                z,
                            );
                        }
                        push_offset(&mut ring_offsets, coord_count)?;
                    }
                    push_offset(&mut part_offsets, ring_offsets.len() - 1)?;
                    push_offset(&mut geom_offsets, part_offsets.len() - 1)?;
                    geometry_types.push(GeomTag::MultiLineString);
                }
                "Polygon" => {
                    let rings = raw_coords.as_array().ok_or("面坐标必须为数组")?;
                    for ring in rings {
                        let pts = ring.as_array().ok_or("面环坐标必须为数组")?;
                        for pt in pts {
                            let (x, y, z) = parse_coord_entry(pt, &mut dim)?;
                            push_vertex(
                                &mut coords_xy,
                                &mut coords_z,
                                &mut coord_count,
                                &mut bbox,
                                x,
                                y,
                                z,
                            );
                        }
                        push_offset(&mut ring_offsets, coord_count)?;
                    }
                    push_offset(&mut part_offsets, ring_offsets.len() - 1)?;
                    push_offset(&mut geom_offsets, part_offsets.len() - 1)?;
                    geometry_types.push(GeomTag::Polygon);
                }
                "MultiPolygon" => {
                    let polys = raw_coords.as_array().ok_or("多面坐标必须为数组")?;
                    for poly in polys {
                        let rings = poly.as_array().ok_or("面坐标必须为数组")?;
                        for ring in rings {
                            let pts = ring.as_array().ok_or("面环坐标必须为数组")?;
                            for pt in pts {
                                let (x, y, z) = parse_coord_entry(pt, &mut dim)?;
                                push_vertex(
                                    &mut coords_xy,
                                    &mut coords_z,
                                    &mut coord_count,
                                    &mut bbox,
                                    x,
                                    y,
                                    z,
                                );
                            }
                            push_offset(&mut ring_offsets, coord_count)?;
                        }
                        push_offset(&mut part_offsets, ring_offsets.len() - 1)?;
                    }
                    push_offset(&mut geom_offsets, part_offsets.len() - 1)?;
                    geometry_types.push(GeomTag::MultiPolygon);
                }
                other => return Err(format!("要素 {i}: 不支持的几何类型 {other}")),
            }

            let added_coords = coord_count - before_coords;
            let bytes_per_coord = if dim == Some(3) { 36usize } else { 24usize };
            estimated_json_bytes = estimated_json_bytes
                .saturating_add(added_coords.saturating_mul(bytes_per_coord) + 32);

            feature_has_z.push(dim == Some(3));
            bboxes.push(bbox);
        }

        // 若全层无任何 3D 顶点，保持 coords_z = None
        if !feature_has_z.iter().any(|&z| z) {
            coords_z = None;
        }

        Ok(Self {
            geometry_types,
            coords_xy,
            coords_z,
            feature_has_z,
            ring_offsets,
            part_offsets,
            geom_offsets,
            bboxes,
            properties,
            ids,
            valid_verified: false,
            version,
            coord_count,
            estimated_json_bytes,
            rtree: OnceLock::new(),
        })
    }

    #[inline]
    fn vertex_json(&self, vertex_index: usize, include_z: bool) -> Value {
        let x = self.coords_xy[vertex_index * 2];
        let y = self.coords_xy[vertex_index * 2 + 1];
        if include_z {
            let z = self
                .coords_z
                .as_ref()
                .map_or(0.0, |zs| zs[vertex_index]);
            Value::Array(vec![num_value(x), num_value(y), num_value(z)])
        } else {
            Value::Array(vec![num_value(x), num_value(y)])
        }
    }

    /// 按索引重建单个 GeoJSON Feature，精确保留 2D/3D、id 与属性。
    pub fn to_feature(&self, index: usize) -> Option<Value> {
        if index >= self.geometry_types.len() {
            return None;
        }
        let tag = self.geometry_types[index];
        let include_z = self.feature_has_z[index] && self.coords_z.is_some();
        let p_start = self.geom_offsets[index] as usize;
        let p_end = self.geom_offsets[index + 1] as usize;

        let geometry = match tag {
            GeomTag::Null => Value::Null,
            GeomTag::Point => {
                let r_start = self.part_offsets[p_start] as usize;
                let v_start = self.ring_offsets[r_start] as usize;
                let v_end = self.ring_offsets[r_start + 1] as usize;
                let coords = if v_start < v_end {
                    self.vertex_json(v_start, include_z)
                } else {
                    Value::Array(Vec::new())
                };
                json!({ "type": "Point", "coordinates": coords })
            }
            GeomTag::MultiPoint => {
                let r_start = self.part_offsets[p_start] as usize;
                let v_start = self.ring_offsets[r_start] as usize;
                let v_end = self.ring_offsets[r_start + 1] as usize;
                let coords: Vec<Value> = (v_start..v_end)
                    .map(|v| self.vertex_json(v, include_z))
                    .collect();
                json!({ "type": "MultiPoint", "coordinates": coords })
            }
            GeomTag::LineString => {
                let r_start = self.part_offsets[p_start] as usize;
                let v_start = self.ring_offsets[r_start] as usize;
                let v_end = self.ring_offsets[r_start + 1] as usize;
                let coords: Vec<Value> = (v_start..v_end)
                    .map(|v| self.vertex_json(v, include_z))
                    .collect();
                json!({ "type": "LineString", "coordinates": coords })
            }
            GeomTag::MultiLineString => {
                let r_start = self.part_offsets[p_start] as usize;
                let r_end = self.part_offsets[p_start + 1] as usize;
                let lines: Vec<Value> = (r_start..r_end)
                    .map(|r| {
                        let v_start = self.ring_offsets[r] as usize;
                        let v_end = self.ring_offsets[r + 1] as usize;
                        Value::Array(
                            (v_start..v_end)
                                .map(|v| self.vertex_json(v, include_z))
                                .collect(),
                        )
                    })
                    .collect();
                json!({ "type": "MultiLineString", "coordinates": lines })
            }
            GeomTag::Polygon => {
                let r_start = self.part_offsets[p_start] as usize;
                let r_end = self.part_offsets[p_start + 1] as usize;
                let rings: Vec<Value> = (r_start..r_end)
                    .map(|r| {
                        let v_start = self.ring_offsets[r] as usize;
                        let v_end = self.ring_offsets[r + 1] as usize;
                        Value::Array(
                            (v_start..v_end)
                                .map(|v| self.vertex_json(v, include_z))
                                .collect(),
                        )
                    })
                    .collect();
                json!({ "type": "Polygon", "coordinates": rings })
            }
            GeomTag::MultiPolygon => {
                let polys: Vec<Value> = (p_start..p_end)
                    .map(|p| {
                        let r_start = self.part_offsets[p] as usize;
                        let r_end = self.part_offsets[p + 1] as usize;
                        let rings: Vec<Value> = (r_start..r_end)
                            .map(|r| {
                                let v_start = self.ring_offsets[r] as usize;
                                let v_end = self.ring_offsets[r + 1] as usize;
                                Value::Array(
                                    (v_start..v_end)
                                        .map(|v| self.vertex_json(v, include_z))
                                        .collect(),
                                )
                            })
                            .collect();
                        Value::Array(rings)
                    })
                    .collect();
                json!({ "type": "MultiPolygon", "coordinates": polys })
            }
        };

        let mut obj = Map::with_capacity(4);
        obj.insert("type".into(), Value::String("Feature".into()));
        if let Some(id) = &self.ids[index] {
            obj.insert("id".into(), id.clone());
        }
        obj.insert("geometry".into(), geometry);
        obj.insert(
            "properties".into(),
            Value::Object((*self.properties[index]).clone()),
        );
        Some(Value::Object(obj))
    }

    /// 重建完整 GeoJSON Feature 列表，保留 2D/3D、id 与属性。
    pub fn to_features(&self) -> Vec<Value> {
        (0..self.len())
            .filter_map(|i| self.to_feature(i))
            .collect()
    }

    /// 直接从连续 XY 缓冲构造 `geo::Geometry<f64>`，无需经过 JSON 反序列化。
    pub fn to_geo_geometry(&self, index: usize) -> Option<Geometry<f64>> {
        if index >= self.geometry_types.len() {
            return None;
        }
        let tag = self.geometry_types[index];
        let p_start = self.geom_offsets[index] as usize;
        let p_end = self.geom_offsets[index + 1] as usize;

        let read_ring_coords = |r: usize| -> Vec<Coord<f64>> {
            let v_start = self.ring_offsets[r] as usize;
            let v_end = self.ring_offsets[r + 1] as usize;
            let mut coords = Vec::with_capacity(v_end - v_start);
            for v in v_start..v_end {
                coords.push(Coord {
                    x: self.coords_xy[v * 2],
                    y: self.coords_xy[v * 2 + 1],
                });
            }
            coords
        };

        match tag {
            GeomTag::Null => None,
            GeomTag::Point => {
                let r_start = self.part_offsets[p_start] as usize;
                let v_start = self.ring_offsets[r_start] as usize;
                let v_end = self.ring_offsets[r_start + 1] as usize;
                if v_start < v_end {
                    Some(Geometry::Point(Point::new(
                        self.coords_xy[v_start * 2],
                        self.coords_xy[v_start * 2 + 1],
                    )))
                } else {
                    None
                }
            }
            GeomTag::MultiPoint => {
                let r_start = self.part_offsets[p_start] as usize;
                let pts = read_ring_coords(r_start)
                    .into_iter()
                    .map(Point::from)
                    .collect();
                Some(Geometry::MultiPoint(MultiPoint(pts)))
            }
            GeomTag::LineString => {
                let r_start = self.part_offsets[p_start] as usize;
                Some(Geometry::LineString(LineString(read_ring_coords(r_start))))
            }
            GeomTag::MultiLineString => {
                let r_start = self.part_offsets[p_start] as usize;
                let r_end = self.part_offsets[p_start + 1] as usize;
                let lines = (r_start..r_end)
                    .map(|r| LineString(read_ring_coords(r)))
                    .collect();
                Some(Geometry::MultiLineString(MultiLineString(lines)))
            }
            GeomTag::Polygon => {
                let r_start = self.part_offsets[p_start] as usize;
                let r_end = self.part_offsets[p_start + 1] as usize;
                if r_start >= r_end {
                    return None;
                }
                let exterior = LineString(read_ring_coords(r_start));
                let interiors = ((r_start + 1)..r_end)
                    .map(|r| LineString(read_ring_coords(r)))
                    .collect();
                Some(Geometry::Polygon(Polygon::new(exterior, interiors)))
            }
            GeomTag::MultiPolygon => {
                let mut polys = Vec::with_capacity(p_end.saturating_sub(p_start));
                for p in p_start..p_end {
                    let r_start = self.part_offsets[p] as usize;
                    let r_end = self.part_offsets[p + 1] as usize;
                    if r_start >= r_end {
                        continue;
                    }
                    let exterior = LineString(read_ring_coords(r_start));
                    let interiors = ((r_start + 1)..r_end)
                        .map(|r| LineString(read_ring_coords(r)))
                        .collect();
                    polys.push(Polygon::new(exterior, interiors));
                }
                Some(Geometry::MultiPolygon(MultiPolygon(polys)))
            }
        }
    }

    pub fn len(&self) -> usize {
        self.geometry_types.len()
    }

    pub fn is_empty(&self) -> bool {
        self.geometry_types.is_empty()
    }

    pub fn coord_count(&self) -> usize {
        self.coord_count
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn valid_verified(&self) -> bool {
        self.valid_verified
    }

    pub fn set_valid_verified(&mut self, verified: bool) {
        self.valid_verified = verified;
    }

    pub fn has_z(&self) -> bool {
        self.coords_z.is_some()
    }

    pub fn estimated_json_bytes(&self) -> usize {
        self.estimated_json_bytes
    }

    pub fn geometry_types(&self) -> &[GeomTag] {
        &self.geometry_types
    }

    pub fn coords_xy(&self) -> &[f64] {
        &self.coords_xy
    }

    pub fn coords_z(&self) -> Option<&[f64]> {
        self.coords_z.as_deref()
    }

    pub fn ring_offsets(&self) -> &[u32] {
        &self.ring_offsets
    }

    pub fn part_offsets(&self) -> &[u32] {
        &self.part_offsets
    }

    pub fn geom_offsets(&self) -> &[u32] {
        &self.geom_offsets
    }

    pub fn bboxes(&self) -> &[Option<[f64; 4]>] {
        &self.bboxes
    }

    pub fn layer_bbox(&self) -> Option<[f64; 4]> {
        self.bboxes
            .iter()
            .flatten()
            .copied()
            .reduce(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])])
    }

    pub fn properties(&self) -> &[Arc<Map<String, Value>>] {
        &self.properties
    }

    pub fn ids(&self) -> &[Option<Value>] {
        &self.ids
    }

    /// 返回每个要素的顶点数（O(1) 通过偏移表计算）。
    pub fn feature_coord_count(&self, index: usize) -> usize {
        if index >= self.len() {
            return 0;
        }
        let p_start = self.geom_offsets[index] as usize;
        let p_end = self.geom_offsets[index + 1] as usize;
        if p_start >= p_end {
            return 0;
        }
        let r_start = self.part_offsets[p_start] as usize;
        let r_end = self.part_offsets[p_end] as usize;
        if r_start >= r_end {
            return 0;
        }
        let v_start = self.ring_offsets[r_start] as usize;
        let v_end = self.ring_offsets[r_end] as usize;
        v_end.saturating_sub(v_start)
    }

    /// 返回可变 XY 坐标切片；同时自动失效已缓存的 R-tree 与校验标记。
    /// 修改完成后请调用 `recompute_bboxes()` 更新包围盒。
    pub fn coords_xy_mut(&mut self) -> &mut [f64] {
        self.rtree = OnceLock::new();
        self.valid_verified = false;
        &mut self.coords_xy
    }

    /// 根据当前 `coords_xy` 重新计算全部要素包围盒并重置惰性 R-tree。
    pub fn recompute_bboxes(&mut self) {
        self.rtree = OnceLock::new();
        for i in 0..self.len() {
            let p_start = self.geom_offsets[i] as usize;
            let p_end = self.geom_offsets[i + 1] as usize;
            let mut bbox: Option<[f64; 4]> = None;
            if p_start < p_end {
                let r_start = self.part_offsets[p_start] as usize;
                let r_end = self.part_offsets[p_end] as usize;
                if r_start < r_end {
                    let v_start = self.ring_offsets[r_start] as usize;
                    let v_end = self.ring_offsets[r_end] as usize;
                    for v in v_start..v_end {
                        update_bbox(&mut bbox, self.coords_xy[v * 2], self.coords_xy[v * 2 + 1]);
                    }
                }
            }
            self.bboxes[i] = bbox;
        }
    }

    /// 以重投影后的 XY 数组构造新 `ColumnarLayer`（属性零拷贝 `Arc` 共享，自动重算包围盒与失效旧 R-tree）。
    pub fn with_reprojected_xy(&self, xs: &[f64], ys: &[f64]) -> Result<Self, String> {
        if xs.len() != self.coord_count || ys.len() != self.coord_count {
            return Err("非法坐标".into());
        }
        let mut new_xy = Vec::with_capacity(self.coord_count * 2);
        for (&x, &y) in xs.iter().zip(ys.iter()) {
            if !x.is_finite() || !y.is_finite() {
                return Err("非法坐标".into());
            }
            new_xy.push(x);
            new_xy.push(y);
        }
        let mut next = Self {
            geometry_types: self.geometry_types.clone(),
            coords_xy: new_xy,
            coords_z: self.coords_z.clone(),
            feature_has_z: self.feature_has_z.clone(),
            ring_offsets: self.ring_offsets.clone(),
            part_offsets: self.part_offsets.clone(),
            geom_offsets: self.geom_offsets.clone(),
            bboxes: vec![None; self.len()],
            properties: self.properties.clone(),
            ids: self.ids.clone(),
            valid_verified: false,
            version: self.version.saturating_add(1),
            coord_count: self.coord_count,
            estimated_json_bytes: self.estimated_json_bytes,
            rtree: OnceLock::new(),
        };
        next.recompute_bboxes();
        Ok(next)
    }

    /// 计算当前列式图层在内存中的字节占用（按唯一 `Arc` 属性指针去重统计）。
    pub fn memory_bytes(&self) -> usize {
        let mut bytes = std::mem::size_of::<Self>()
            + self.geometry_types.capacity() * std::mem::size_of::<GeomTag>()
            + self.coords_xy.capacity() * std::mem::size_of::<f64>()
            + self
                .coords_z
                .as_ref()
                .map_or(0, |zs| zs.capacity() * std::mem::size_of::<f64>())
            + self.feature_has_z.capacity() * std::mem::size_of::<bool>()
            + self.ring_offsets.capacity() * std::mem::size_of::<u32>()
            + self.part_offsets.capacity() * std::mem::size_of::<u32>()
            + self.geom_offsets.capacity() * std::mem::size_of::<u32>()
            + self.bboxes.capacity() * std::mem::size_of::<Option<[f64; 4]>>()
            + self.properties.capacity() * std::mem::size_of::<Arc<Map<String, Value>>>()
            + self.ids.capacity() * std::mem::size_of::<Option<Value>>();

        let mut seen_props = HashSet::with_capacity(self.properties.len());
        for arc_map in &self.properties {
            let ptr = Arc::as_ptr(arc_map) as usize;
            if seen_props.insert(ptr) {
                bytes += estimate_map_memory_bytes(arc_map);
            }
        }
        for id in self.ids.iter().flatten() {
            bytes += estimate_value_memory_bytes(id).saturating_sub(std::mem::size_of::<Value>());
        }
        if self.rtree.get().is_some() {
            let indexed_count = self.bboxes.iter().filter(|b| b.is_some()).count();
            bytes += indexed_count * (std::mem::size_of::<IndexedEnvelope>() + 16);
        }
        bytes
    }

    /// 获取或惰性构建持久化 R-tree 空间索引（首次空间查询构建一次，后续复用）。
    pub fn rtree(&self) -> &RTree<IndexedEnvelope> {
        self.rtree
            .get_or_init(|| {
                let items: Vec<IndexedEnvelope> = self
                    .bboxes
                    .iter()
                    .enumerate()
                    .filter_map(|(i, b)| b.map(|bbox| IndexedEnvelope::new(i, bbox)))
                    .collect();
                Arc::new(RTree::bulk_load(items))
            })
            .as_ref()
    }

    /// 查询与 `bbox = [min_x, min_y, max_x, max_y]` 相交的候选要素索引（升序去重）。
    pub fn query_bbox_candidates(&self, bbox: [f64; 4]) -> Vec<usize> {
        if !bbox.iter().all(|v| v.is_finite()) || bbox[0] > bbox[2] || bbox[1] > bbox[3] {
            return Vec::new();
        }
        let env = AABB::from_corners([bbox[0], bbox[1]], [bbox[2], bbox[3]]);
        let mut out: Vec<usize> = self
            .rtree()
            .locate_in_envelope_intersecting(&env)
            .map(|entry| entry.feature_index)
            .collect();
        out.sort_unstable();
        out
    }

    /// 生成面向 GPU/WebGL 传输的紧凑 `f32` 顶点与偏移缓冲。
    pub fn to_flat_render_buffers(&self) -> FlatRenderBuffers {
        let positions_xy = self.coords_xy.iter().map(|&v| v as f32).collect();
        FlatRenderBuffers {
            positions_xy,
            geometry_types: self.geometry_types.clone(),
            ring_offsets: self.ring_offsets.clone(),
            part_offsets: self.part_offsets.clone(),
            geom_offsets: self.geom_offsets.clone(),
            vertex_count: self.coord_count,
            feature_count: self.len(),
        }
    }

    /// O(changed) 属性补丁：仅克隆受影响要素的属性 `Map`，其余属性 `Arc` 指针零拷贝复用，
    /// 零坐标重解析且直接复用已构建的持久化 R-tree。
    pub fn patch_properties(
        &self,
        updates: &[(usize, Map<String, Value>)],
        new_version: u64,
    ) -> Self {
        let mut next_props = self.properties.clone();
        let mut est_bytes = self.estimated_json_bytes;
        for (idx, map) in updates {
            if let Some(slot) = next_props.get_mut(*idx) {
                let old_bytes = estimate_value_json_bytes(&Value::Object((**slot).clone()));
                let new_bytes = estimate_value_json_bytes(&Value::Object(map.clone()));
                est_bytes = est_bytes.saturating_sub(old_bytes).saturating_add(new_bytes);
                *slot = Arc::new(map.clone());
            }
        }
        let rtree = OnceLock::new();
        if let Some(tree) = self.rtree.get() {
            let _ = rtree.set(Arc::clone(tree));
        }
        Self {
            geometry_types: self.geometry_types.clone(),
            coords_xy: self.coords_xy.clone(),
            coords_z: self.coords_z.clone(),
            feature_has_z: self.feature_has_z.clone(),
            ring_offsets: self.ring_offsets.clone(),
            part_offsets: self.part_offsets.clone(),
            geom_offsets: self.geom_offsets.clone(),
            bboxes: self.bboxes.clone(),
            properties: next_props,
            ids: self.ids.clone(),
            valid_verified: self.valid_verified,
            version: new_version,
            coord_count: self.coord_count,
            estimated_json_bytes: est_bytes,
            rtree,
        }
    }

    /// 按索引子集切片为新 `ColumnarLayer`（属性 `Arc` 零拷贝共享，紧凑坐标按需拷贝）。
    pub fn select_indices(&self, indices: &[usize], new_version: u64) -> Self {
        let cap = indices.len();
        let mut geometry_types = Vec::with_capacity(cap);
        let mut coords_xy = Vec::new();
        let mut coords_z: Option<Vec<f64>> = self.coords_z.as_ref().map(|_| Vec::new());
        let mut feature_has_z = Vec::with_capacity(cap);
        let mut ring_offsets = vec![0u32];
        let mut part_offsets = vec![0u32];
        let mut geom_offsets = vec![0u32];
        let mut bboxes = Vec::with_capacity(cap);
        let mut properties = Vec::with_capacity(cap);
        let mut ids = Vec::with_capacity(cap);
        let mut coord_count = 0usize;
        let mut any_z = false;

        for &idx in indices {
            if idx >= self.len() {
                continue;
            }
            let tag = self.geometry_types[idx];
            let has_z = self.feature_has_z[idx];
            any_z |= has_z;
            geometry_types.push(tag);
            feature_has_z.push(has_z);
            bboxes.push(self.bboxes[idx]);
            properties.push(Arc::clone(&self.properties[idx]));
            ids.push(self.ids[idx].clone());

            let p_start = self.geom_offsets[idx] as usize;
            let p_end = self.geom_offsets[idx + 1] as usize;
            for p in p_start..p_end {
                let r_start = self.part_offsets[p] as usize;
                let r_end = self.part_offsets[p + 1] as usize;
                for r in r_start..r_end {
                    let v_start = self.ring_offsets[r] as usize;
                    let v_end = self.ring_offsets[r + 1] as usize;
                    coords_xy.extend_from_slice(&self.coords_xy[v_start * 2..v_end * 2]);
                    if let (Some(dst_z), Some(src_z)) = (coords_z.as_mut(), self.coords_z.as_ref()) {
                        dst_z.extend_from_slice(&src_z[v_start..v_end]);
                    }
                    coord_count += v_end - v_start;
                    ring_offsets.push(coord_count as u32);
                }
                part_offsets.push((ring_offsets.len() - 1) as u32);
            }
            geom_offsets.push((part_offsets.len() - 1) as u32);
        }

        if !any_z {
            coords_z = None;
        }
        let estimated_json_bytes = coord_count
            .saturating_mul(if any_z { 36 } else { 24 })
            .saturating_add(cap.saturating_mul(96));

        Self {
            geometry_types,
            coords_xy,
            coords_z,
            feature_has_z,
            ring_offsets,
            part_offsets,
            geom_offsets,
            bboxes,
            properties,
            ids,
            valid_verified: self.valid_verified,
            version: new_version,
            coord_count,
            estimated_json_bytes,
            rtree: OnceLock::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_mixed_features() -> Vec<Value> {
        vec![
            json!({
                "type": "Feature",
                "id": "pt-1",
                "geometry": { "type": "Point", "coordinates": [114.3, 30.5] },
                "properties": { "name": "武汉", "score": 95 }
            }),
            json!({
                "type": "Feature",
                "id": 2,
                "geometry": { "type": "LineString", "coordinates": [[114.0, 30.0, 10.5], [114.1, 30.1, 20.5]] },
                "properties": { "kind": "road" }
            }),
            json!({
                "type": "Feature",
                "geometry": {
                    "type": "Polygon",
                    "coordinates": [
                        [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0], [0.0, 0.0]],
                        [[2.0, 2.0], [2.0, 4.0], [4.0, 4.0], [4.0, 2.0], [2.0, 2.0]]
                    ]
                },
                "properties": { "area": 96 }
            }),
            json!({
                "type": "Feature",
                "geometry": {
                    "type": "MultiPoint",
                    "coordinates": [[1.0, 2.0], [3.0, 4.0]]
                },
                "properties": {}
            }),
            json!({
                "type": "Feature",
                "geometry": {
                    "type": "MultiLineString",
                    "coordinates": [[[0.0, 0.0], [1.0, 1.0]], [[2.0, 2.0], [3.0, 3.0]]]
                },
                "properties": { "n": 2 }
            }),
            json!({
                "type": "Feature",
                "geometry": {
                    "type": "MultiPolygon",
                    "coordinates": [
                        [[[0.0, 0.0, 5.0], [1.0, 0.0, 5.0], [1.0, 1.0, 5.0], [0.0, 1.0, 5.0], [0.0, 0.0, 5.0]]],
                        [[[5.0, 5.0, 8.0], [6.0, 5.0, 8.0], [6.0, 6.0, 8.0], [5.0, 6.0, 8.0], [5.0, 5.0, 8.0]]]
                    ]
                },
                "properties": { "multi": true }
            }),
            json!({
                "type": "Feature",
                "geometry": null,
                "properties": { "table_only": "ok" }
            }),
        ]
    }

    #[test]
    fn roundtrip_preserves_all_geometry_types_2d_3d_ids_and_properties() {
        let features = sample_mixed_features();
        let layer = ColumnarLayer::from_features(&features, 7).unwrap();
        assert_eq!(layer.len(), features.len());
        assert_eq!(layer.version(), 7);
        assert!(layer.has_z());
        assert_eq!(layer.coord_count(), 1 + 2 + 10 + 2 + 4 + 10);

        let rebuilt = layer.to_features();
        assert_eq!(rebuilt.len(), features.len());
        for (orig, got) in features.iter().zip(rebuilt.iter()) {
            assert_eq!(orig["id"], got["id"]);
            assert_eq!(orig["properties"], got["properties"]);
            assert_eq!(orig["geometry"]["type"], got["geometry"]["type"]);
            // 数值按 f64 语义一致
            assert_eq!(orig["geometry"], got["geometry"]);
        }
    }

    #[test]
    fn rejects_4d_m_zm_and_non_finite_coordinates() {
        let bad_4d = vec![json!({
            "type": "Feature",
            "geometry": { "type": "Point", "coordinates": [114.0, 30.0, 10.0, 1.0] },
            "properties": {}
        })];
        assert!(ColumnarLayer::from_features(&bad_4d, 1)
            .unwrap_err()
            .contains("不支持 M/ZM"));

        let bad_mixed = vec![json!({
            "type": "Feature",
            "geometry": { "type": "LineString", "coordinates": [[114.0, 30.0], [114.1, 30.1, 5.0]] },
            "properties": {}
        })];
        assert!(ColumnarLayer::from_features(&bad_mixed, 1)
            .unwrap_err()
            .contains("混合 XY 与 XYZ"));
    }

    #[test]
    fn memory_footprint_is_under_25_percent_of_json_value_heap() {
        // 构造 200 个多顶点面（每个 65 顶点），验证列式存储内存远小于 serde_json::Value 堆占用
        let mut features = Vec::with_capacity(200);
        for i in 0..200 {
            let cx = 114.0 + (i % 20) as f64 * 0.05;
            let cy = 30.0 + (i / 20) as f64 * 0.05;
            let mut ring = Vec::with_capacity(65);
            for k in 0..64 {
                let angle = (k as f64) * std::f64::consts::TAU / 64.0;
                ring.push(json!([cx + 0.01 * angle.cos(), cy + 0.01 * angle.sin()]));
            }
            ring.push(ring[0].clone());
            features.push(json!({
                "type": "Feature",
                "geometry": { "type": "Polygon", "coordinates": [ring] },
                "properties": { "id": i }
            }));
        }

        let json_heap: usize = features.iter().map(estimate_value_memory_bytes).sum();
        let layer = ColumnarLayer::from_features(&features, 1).unwrap();
        assert!(!layer.has_z());
        let col_bytes = layer.memory_bytes();
        assert!(
            col_bytes * 4 < json_heap,
            "expected columnar memory ({col_bytes}) < 25% of Value heap ({json_heap})"
        );
    }

    #[test]
    fn rtree_is_lazily_built_once_and_reused_across_queries_and_property_patches() {
        let features: Vec<Value> = (0..100)
            .map(|i| {
                json!({
                    "type": "Feature",
                    "geometry": { "type": "Point", "coordinates": [i as f64 * 0.1, i as f64 * 0.1] },
                    "properties": { "idx": i }
                })
            })
            .collect();
        let layer = ColumnarLayer::from_features(&features, 1).unwrap();
        let ptr1 = layer.rtree() as *const RTree<IndexedEnvelope>;
        let hits = layer.query_bbox_candidates([0.95, 0.95, 2.05, 2.05]);
        assert_eq!(hits, (10..=20).collect::<Vec<_>>());
        let ptr2 = layer.rtree() as *const RTree<IndexedEnvelope>;
        assert_eq!(ptr1, ptr2, "RTree must be reused across queries");

        let mut updated_map = Map::new();
        updated_map.insert("idx".into(), json!(999));
        let patched = layer.patch_properties(&[(5, updated_map)], 2);
        assert_eq!(patched.version(), 2);
        assert_eq!(patched.properties()[5]["idx"], json!(999));
        assert!(Arc::ptr_eq(&layer.properties()[0], &patched.properties()[0]));
        assert!(!Arc::ptr_eq(&layer.properties()[5], &patched.properties()[5]));
        let ptr3 = patched.rtree() as *const RTree<IndexedEnvelope>;
        assert_eq!(ptr1, ptr3, "patch_properties must reuse persistent RTree");
    }

    #[test]
    fn reproject_and_flat_render_buffers_work_cleanly() {
        let features = vec![
            json!({
                "type": "Feature",
                "geometry": { "type": "Point", "coordinates": [114.0, 30.0] },
                "properties": { "a": 1 }
            }),
            json!({
                "type": "Feature",
                "geometry": { "type": "LineString", "coordinates": [[114.0, 30.0], [115.0, 31.0]] },
                "properties": { "a": 2 }
            }),
        ];
        let layer = ColumnarLayer::from_features(&features, 1).unwrap();
        let reprojected = layer
            .with_reprojected_xy(&[1000.0, 2000.0, 3000.0], &[4000.0, 5000.0, 6000.0])
            .unwrap();
        assert_eq!(reprojected.version(), 2);
        assert_eq!(reprojected.bboxes()[0], Some([1000.0, 4000.0, 1000.0, 4000.0]));
        assert_eq!(reprojected.bboxes()[1], Some([2000.0, 5000.0, 3000.0, 6000.0]));
        assert!(Arc::ptr_eq(&layer.properties()[0], &reprojected.properties()[0]));

        let buffers = reprojected.to_flat_render_buffers();
        assert_eq!(buffers.vertex_count, 3);
        assert_eq!(buffers.feature_count, 2);
        assert_eq!(
            buffers.positions_xy,
            vec![1000.0f32, 4000.0, 2000.0, 5000.0, 3000.0, 6000.0]
        );
    }
}
