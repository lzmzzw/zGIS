use geo::{Distance, Geodesic, Geometry, Intersects, LineString, Point, Polygon, Relate};
use proptest::prelude::*;
use serde_json::{json, Value};
use spatial_core::{
    analyze,
    columnar::ColumnarLayer,
    expression::{CompiledExpr, CompiledExpression, EvalContext, MAX_STRING_OUTPUT_BYTES},
    split::{group_features_by_attribute, sanitize_split_filename, DEFAULT_MAX_FILENAME_CHARS},
};
use std::collections::HashSet;

// ---------------------------------------------------------------------------
// 1. spatial_query R-tree index === brute-force exact oracle
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum SimpleGeom {
    Pt(f64, f64),
    Rect(f64, f64, f64, f64),
}

impl SimpleGeom {
    fn to_feature(&self, id: usize) -> Value {
        let geom = match *self {
            Self::Pt(x, y) => json!({ "type": "Point", "coordinates": [x, y] }),
            Self::Rect(x0, y0, x1, y1) => json!({
                "type": "Polygon",
                "coordinates": [[[x0, y0], [x1, y0], [x1, y1], [x0, y1], [x0, y0]]]
            }),
        };
        json!({
            "type": "Feature",
            "id": id,
            "geometry": geom,
            "properties": { "idx": id }
        })
    }

    fn to_geo(&self) -> Geometry<f64> {
        match *self {
            Self::Pt(x, y) => Geometry::Point(Point::new(x, y)),
            Self::Rect(x0, y0, x1, y1) => Geometry::Polygon(Polygon::new(
                LineString::from(vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1), (x0, y0)]),
                vec![],
            )),
        }
    }
}

fn arb_simple_geom() -> impl Strategy<Value = SimpleGeom> {
    let pt = (0i32..=16, 0i32..=16).prop_map(|(x, y)| SimpleGeom::Pt(x as f64 * 0.25, y as f64 * 0.25));
    let rect = (0i32..=12, 0i32..=12, 1i32..=4, 1i32..=4).prop_map(|(x, y, w, h)| {
        let x0 = x as f64 * 0.25;
        let y0 = y as f64 * 0.25;
        SimpleGeom::Rect(x0, y0, x0 + w as f64 * 0.25, y0 + h as f64 * 0.25)
    });
    prop_oneof![pt, rect]
}

fn oracle_matches(a: &Geometry<f64>, targets: &[Geometry<f64>], predicate: &str) -> bool {
    match predicate {
        "intersects" => targets.iter().any(|b| a.intersects(b)),
        "contains" => targets.iter().any(|b| a.relate(b).is_contains()),
        "within" => targets.iter().any(|b| a.relate(b).is_within()),
        "disjoint" => targets.iter().all(|b| !a.intersects(b)),
        other => panic!("unexpected predicate: {other}"),
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn prop_spatial_query_matches_bruteforce_oracle(
        sources in prop::collection::vec(arb_simple_geom(), 1..=20),
        targets in prop::collection::vec(arb_simple_geom(), 1..=20),
    ) {
        let source_features: Vec<Value> = sources
            .iter()
            .enumerate()
            .map(|(i, g)| g.to_feature(i))
            .collect();
        let target_features: Vec<Value> = targets
            .iter()
            .enumerate()
            .map(|(i, g)| g.to_feature(i))
            .collect();
        let source_geo: Vec<Geometry<f64>> = sources.iter().map(SimpleGeom::to_geo).collect();
        let target_geo: Vec<Geometry<f64>> = targets.iter().map(SimpleGeom::to_geo).collect();

        for predicate in ["intersects", "contains", "within", "disjoint"] {
            let actual = analyze(
                "spatial_query",
                &json!({ "predicate": predicate }),
                &source_features,
                Some(&target_features),
            )
            .expect("spatial_query should succeed on valid inputs");

            let actual_ids: Vec<usize> = actual["features"]
                .as_array()
                .expect("features array")
                .iter()
                .map(|f| f["id"].as_u64().expect("numeric id") as usize)
                .collect();

            let expected_ids: Vec<usize> = source_geo
                .iter()
                .enumerate()
                .filter(|(_, g)| oracle_matches(g, &target_geo, predicate))
                .map(|(i, _)| i)
                .collect();

            prop_assert_eq!(actual_ids, expected_ids, "mismatch for predicate={}", predicate);
        }
    }
}

// ---------------------------------------------------------------------------
// 2. WGS84 geodesic chord lower-bound admissibility & nearest oracle
// ---------------------------------------------------------------------------

fn unit_sphere(p: Point<f64>) -> [f64; 3] {
    let (lat_sin, lat_cos) = p.y().to_radians().sin_cos();
    let (lon_sin, lon_cos) = p.x().to_radians().sin_cos();
    [lat_cos * lon_cos, lat_cos * lon_sin, lat_sin]
}

fn unit_chord(p: Point<f64>, q: Point<f64>) -> f64 {
    let a = unit_sphere(p);
    let b = unit_sphere(q);
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn prop_wgs84_geodesic_chord_lower_bound_is_admissible(
        lon1 in -180.0f64..=180.0,
        lat1 in -89.9f64..=89.9,
        lon2 in -180.0f64..=180.0,
        lat2 in -89.9f64..=89.9,
    ) {
        let p = Point::new(lon1, lat1);
        let q = Point::new(lon2, lat2);
        let lower = unit_chord(p, q) * 6_335_000.0;
        let exact = Geodesic.distance(p, q);
        prop_assert!(
            lower <= exact + 1e-6,
            "chord lower bound violated: p=({}, {}), q=({}, {}), lower={}, exact={}",
            lon1, lat1, lon2, lat2, lower, exact
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn prop_nearest_points_matches_geodesic_bruteforce(
        sources in prop::collection::vec((-180.0f64..=180.0, -89.9f64..=89.9), 1..=10),
        targets in prop::collection::vec((-180.0f64..=180.0, -89.9f64..=89.9), 1..=15),
    ) {
        let src_feats: Vec<Value> = sources
            .iter()
            .map(|&(x, y)| json!({"type":"Feature","geometry":{"type":"Point","coordinates":[x, y]},"properties":{}}))
            .collect();
        let tgt_feats: Vec<Value> = targets
            .iter()
            .map(|&(x, y)| json!({"type":"Feature","geometry":{"type":"Point","coordinates":[x, y]},"properties":{}}))
            .collect();

        let res = analyze("nearest", &json!({}), &src_feats, Some(&tgt_feats))
            .expect("nearest should succeed");
        let out_feats = res["features"].as_array().expect("features array");
        prop_assert_eq!(out_feats.len(), sources.len());

        for (i, &(sx, sy)) in sources.iter().enumerate() {
            let a = Point::new(sx, sy);
            let (expected_idx, expected_dist) = targets
                .iter()
                .enumerate()
                .map(|(j, &(tx, ty))| (j, Geodesic.distance(a, Point::new(tx, ty))))
                .min_by(|l, r| l.1.total_cmp(&r.1).then(l.0.cmp(&r.0)))
                .unwrap();
            let info = &out_feats[i]["properties"]["_zgis_nearest"];
            prop_assert_eq!(info["targetIndex"].as_u64().unwrap() as usize, expected_idx);
            let got_dist = info["distanceMeters"].as_f64().unwrap();
            prop_assert!((got_dist - expected_dist).abs() <= 1e-6);
        }
    }
}

// ---------------------------------------------------------------------------
// 3. XYZ homogeneity & elevation preservation across Union, SymDiff, Intersection, Clip, FixGeometries
// ---------------------------------------------------------------------------

fn collect_coords(v: &Value, out: &mut Vec<Vec<f64>>) {
    let Some(arr) = v.as_array() else {
        return;
    };
    if arr.first().is_some_and(Value::is_number) {
        let nums: Vec<f64> = arr
            .iter()
            .map(|n| n.as_f64().expect("coordinate must be finite f64"))
            .collect();
        out.push(nums);
    } else {
        for item in arr {
            collect_coords(item, out);
        }
    }
}

fn rect_feature(x0: f64, y0: f64, x1: f64, y1: f64, z: Option<f64>, origin: &str) -> Value {
    let pt = |x: f64, y: f64| match z {
        Some(zv) => json!([x, y, zv]),
        None => json!([x, y]),
    };
    json!({
        "type": "Feature",
        "geometry": {
            "type": "Polygon",
            "coordinates": [[pt(x0, y0), pt(x1, y0), pt(x1, y1), pt(x0, y1), pt(x0, y0)]]
        },
        "properties": { "origin": origin }
    })
}

fn rect_corners(x0: f64, y0: f64, x1: f64, y1: f64) -> [(f64, f64); 4] {
    [(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
}

fn matches_any_corner(x: f64, y: f64, corners: &[(f64, f64)]) -> bool {
    corners
        .iter()
        .any(|&(cx, cy)| (x - cx).abs() < 1e-7 && (y - cy).abs() < 1e-7)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn prop_overlay_xyz_homogeneity_and_elevation_preservation(
        sx in 0i32..=6,
        sy in 0i32..=6,
        sw in 1i32..=4,
        sh in 1i32..=4,
        tx in 0i32..=6,
        ty in 0i32..=6,
        tw in 1i32..=4,
        th in 1i32..=4,
        z_src in prop::option::of(1i32..=500),
        z_tgt in prop::option::of(501i32..=1000),
    ) {
        let (sx0, sy0, sx1, sy1) = (
            sx as f64 * 0.25,
            sy as f64 * 0.25,
            (sx + sw) as f64 * 0.25,
            (sy + sh) as f64 * 0.25,
        );
        let (tx0, ty0, tx1, ty1) = (
            tx as f64 * 0.25,
            ty as f64 * 0.25,
            (tx + tw) as f64 * 0.25,
            (ty + th) as f64 * 0.25,
        );
        let zs = z_src.map(f64::from);
        let zt = z_tgt.map(f64::from);
        let src = vec![rect_feature(sx0, sy0, sx1, sy1, zs, "source")];
        let tgt = vec![rect_feature(tx0, ty0, tx1, ty1, zt, "target")];
        let s_corners = rect_corners(sx0, sy0, sx1, sy1);
        let t_corners = rect_corners(tx0, ty0, tx1, ty1);

        let expect_dim = if zs.is_some() || zt.is_some() { 3 } else { 2 };

        for op in ["union", "symmetric_difference", "intersection", "clip"] {
            let res = analyze(op, &json!({}), &src, Some(&tgt))
                .unwrap_or_else(|e| panic!("{op} failed: {e}"));
            let features = res["features"].as_array().expect("features array");

            for f in features {
                let mut coords = Vec::new();
                collect_coords(&f["geometry"]["coordinates"], &mut coords);
                prop_assert!(!coords.is_empty(), "{} produced empty geometry", op);
                for c in &coords {
                    prop_assert_eq!(
                        c.len(),
                        expect_dim,
                        "{} violated XYZ homogeneity: expected dim {}, got {:?}",
                        op,
                        expect_dim,
                        c
                    );
                    prop_assert!(c.iter().all(|v| v.is_finite()));
                }

                // 当源与目标均含 Z 时，验证源优先胜出、目标独有顶点保留原 Z（不丢为 0.0）
                if let (Some(sz), Some(tz)) = (zs, zt) {
                    let is_target_primary = f["properties"]["origin"] == "target";
                    for c in &coords {
                        let (x, y, z) = (c[0], c[1], c[2]);
                        let in_s = matches_any_corner(x, y, &s_corners);
                        let in_t = matches_any_corner(x, y, &t_corners);
                        if !is_target_primary {
                            if in_s {
                                prop_assert_eq!(
                                    z,
                                    sz,
                                    "{} source vertex ({},{}) lost Z: expected {}, got {}",
                                    op,
                                    x,
                                    y,
                                    sz,
                                    z
                                );
                            } else if in_t {
                                prop_assert_eq!(
                                    z,
                                    tz,
                                    "{} target-only vertex ({},{}) lost Z: expected {}, got {}",
                                    op,
                                    x,
                                    y,
                                    tz,
                                    z
                                );
                            }
                        } else if in_t {
                            prop_assert_eq!(
                                z,
                                tz,
                                "{} target-owned vertex ({},{}) lost Z: expected {}, got {}",
                                op,
                                x,
                                y,
                                tz,
                                z
                            );
                        } else if in_s {
                            prop_assert_eq!(
                                z,
                                sz,
                                "{} source cut vertex ({},{}) lost Z: expected {}, got {}",
                                op,
                                x,
                                y,
                                sz,
                                z
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn prop_fix_geometries_preserves_xyz_and_distinct_z_vertices(
        x0 in 0i32..=10,
        y0 in 0i32..=10,
        w in 1i32..=4,
        h in 1i32..=4,
        z1 in 1i32..=500,
        z2 in 501i32..=1000,
        unclosed in any::<bool>(),
        clockwise in any::<bool>(),
    ) {
        let fx0 = x0 as f64 * 0.1;
        let fy0 = y0 as f64 * 0.1;
        let fx1 = (x0 + w) as f64 * 0.1;
        let fy1 = (y0 + h) as f64 * 0.1;
        let fz1 = f64::from(z1);
        let fz2 = f64::from(z2);

        // 1. 3D Polygon：测试闭合/未闭合、绕向修复与已有 Z 保留
        let mut ring = vec![
            json!([fx0, fy0, fz1]),
            json!([fx1, fy0, fz1]),
            json!([fx1, fy1, fz2]),
            json!([fx0, fy1, fz2]),
        ];
        if clockwise {
            ring.reverse();
        }
        if !unclosed {
            let first = ring[0].clone();
            ring.push(first);
        }
        let poly = json!({
            "type": "Feature",
            "geometry": { "type": "Polygon", "coordinates": [ring] },
            "properties": {}
        });
        let fixed_poly = analyze("fix_geometries", &json!({}), &[poly], None)
            .expect("fix_geometries polygon should succeed");
        let mut poly_coords = Vec::new();
        collect_coords(&fixed_poly["features"][0]["geometry"]["coordinates"], &mut poly_coords);
        prop_assert!(poly_coords.len() >= 4);
        for c in &poly_coords {
            prop_assert_eq!(c.len(), 3);
            prop_assert!(c[2] == fz1 || c[2] == fz2);
        }
        prop_assert_eq!(&poly_coords[0], poly_coords.last().unwrap());

        // 2. 3D LineString：连续相同 XY 但不同 Z 的顶点不得被错误去重丢弃
        let line = json!({
            "type": "Feature",
            "geometry": {
                "type": "LineString",
                "coordinates": [
                    [fx0, fy0, fz1],
                    [fx0, fy0, fz2],
                    [fx1, fy1, fz2]
                ]
            },
            "properties": {}
        });
        let fixed_line = analyze("fix_geometries", &json!({}), &[line], None)
            .expect("fix_geometries linestring should succeed");
        let mut line_coords = Vec::new();
        collect_coords(&fixed_line["features"][0]["geometry"]["coordinates"], &mut line_coords);
        prop_assert_eq!(line_coords.len(), 3);
        prop_assert_eq!(line_coords[0][2], fz1);
        prop_assert_eq!(line_coords[1][2], fz2);
        prop_assert_eq!(line_coords[2][2], fz2);
    }
}

// ---------------------------------------------------------------------------
// 4. expression.rs random valid AST generator (depth <= 16, nodes <= 128)
// ---------------------------------------------------------------------------

fn arb_expr_string() -> impl Strategy<Value = String> {
    let leaf = prop_oneof![
        (-10_000i64..=10_000).prop_map(|n| n.to_string()),
        Just("0".to_string()),
        Just("3.14".to_string()),
        Just("true".to_string()),
        Just("false".to_string()),
        Just("null".to_string()),
        Just("'hello'".to_string()),
        Just("'武汉_GIS'".to_string()),
        Just("[num]".to_string()),
        Just("[text]".to_string()),
        Just("[flag]".to_string()),
        Just("[missing]".to_string()),
        Just("$area".to_string()),
        Just("$length".to_string()),
        Just("$perimeter".to_string()),
        Just("$x".to_string()),
        Just("$y".to_string()),
        Just("$z".to_string()),
        Just("$geom_type".to_string()),
        Just("$vertex_count".to_string()),
        Just("$feature_index".to_string()),
    ];

    leaf.prop_recursive(
        6,  // depth well within MAX_AST_DEPTH (16)
        48, // node budget well within MAX_AST_NODES (128)
        3,  // max items per recursive call
        |inner| {
            prop_oneof![
                inner.clone().prop_map(|e| format!("(-({e}))")),
                inner.clone().prop_map(|e| format!("(!({e}))")),
                (
                    inner.clone(),
                    prop::sample::select(vec![
                        "+", "-", "*", "/", "%", "==", "!=", "<", "<=", ">", ">=", "&&", "||"
                    ]),
                    inner.clone()
                )
                    .prop_map(|(l, op, r)| format!("(({l}) {op} ({r}))")),
                (inner.clone(), inner.clone(), inner.clone())
                    .prop_map(|(c, t, f)| format!("if({c}, {t}, {f})")),
                (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("coalesce({a}, {b})")),
                (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("min({a}, {b})")),
                (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("max({a}, {b})")),
                (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("concat({a}, {b})")),
                inner.clone().prop_map(|e| format!("round({e}, 2)")),
                inner.clone().prop_map(|e| format!("abs({e})")),
                inner.clone().prop_map(|e| format!("floor({e})")),
                inner.clone().prop_map(|e| format!("ceil({e})")),
                inner.clone().prop_map(|e| format!("lower({e})")),
                inner.clone().prop_map(|e| format!("upper({e})")),
                inner.clone().prop_map(|e| format!("trim({e})")),
                inner.clone().prop_map(|e| format!("len({e})")),
                inner.clone().prop_map(|e| format!("to_number({e})")),
                inner.clone().prop_map(|e| format!("to_string({e})")),
                (inner.clone(), 0usize..=5, 0usize..=5)
                    .prop_map(|(s, st, l)| format!("substr({s}, {st}, {l})")),
                (inner.clone(), inner.clone(), inner)
                    .prop_map(|(s, a, b)| format!("replace({s}, {a}, {b})")),
            ]
        },
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn prop_expression_ast_terminates_without_panic_and_respects_bounds(expr in arb_expr_string()) {
        let feat = json!({
            "type": "Feature",
            "geometry": {
                "type": "Polygon",
                "coordinates": [[[114.3, 30.5, 25.0], [114.31, 30.5, 25.0], [114.31, 30.51, 25.0], [114.3, 30.51, 25.0], [114.3, 30.5, 25.0]]]
            },
            "properties": {
                "num": 42.5,
                "text": "  Wuhan_GIS  ",
                "flag": true
            }
        });
        let geom = Geometry::Polygon(Polygon::new(
            LineString::from(vec![
                (114.3, 30.5),
                (114.31, 30.5),
                (114.31, 30.51),
                (114.3, 30.51),
                (114.3, 30.5),
            ]),
            vec![],
        ));
        let ctx = EvalContext {
            feature: &feat,
            geometry: Some(&geom),
            feature_index: 0,
        };

        if let Ok(compiled) = CompiledExpression::parse(&expr) {
            match compiled.eval(&ctx) {
                Ok(Value::Number(n)) => {
                    prop_assert!(
                        n.as_f64().is_some_and(f64::is_finite),
                        "non-finite number: {}",
                        n
                    );
                }
                Ok(Value::String(s)) => {
                    prop_assert!(
                        s.len() <= MAX_STRING_OUTPUT_BYTES,
                        "string exceeded 64 KiB: {}",
                        s.len()
                    );
                }
                Ok(Value::Null | Value::Bool(_)) | Err(_) => {}
                Ok(other) => prop_assert!(false, "unexpected JSON type from expression: {}", other),
            }
        }
    }

    #[test]
    fn prop_expression_parser_never_panics_on_arbitrary_input(raw in "\\PC{0,160}") {
        let _ = CompiledExpression::parse(&raw);
        let _ = CompiledExpr::compile(&raw);
    }

    #[test]
    fn prop_compiled_bytecode_matches_recursive_ast_exactly(expr in arb_expr_string()) {
        let feat = json!({
            "type": "Feature",
            "geometry": {
                "type": "Polygon",
                "coordinates": [[[114.3, 30.5, 25.0], [114.31, 30.5, 25.0], [114.31, 30.51, 25.0], [114.3, 30.51, 25.0], [114.3, 30.5, 25.0]]]
            },
            "properties": {
                "num": 42.5,
                "text": "  Wuhan_GIS  ",
                "flag": true
            }
        });
        let geom = Geometry::Polygon(Polygon::new(
            LineString::from(vec![
                (114.3, 30.5),
                (114.31, 30.5),
                (114.31, 30.51),
                (114.3, 30.51),
                (114.3, 30.5),
            ]),
            vec![],
        ));
        let ctx = EvalContext {
            feature: &feat,
            geometry: Some(&geom),
            feature_index: 3,
        };

        let ast_parsed = CompiledExpression::parse(&expr);
        let vm_compiled = CompiledExpr::compile(&expr);
        prop_assert_eq!(
            ast_parsed.is_ok(),
            vm_compiled.is_ok(),
            "compile parity failed for {}",
            expr
        );

        if let (Ok(ast), Ok(vm)) = (ast_parsed, vm_compiled) {
            let ast_val = ast.eval_value(&ctx);
            let vm_val = vm.eval(&ctx);
            prop_assert_eq!(ast_val, vm_val, "ExprValue mismatch for {}", expr);

            let ast_json = ast.eval(&ctx);
            let vm_json = vm.eval_json(&ctx);
            prop_assert_eq!(ast_json, vm_json, "JSON Value mismatch for {}", expr);
        }
    }

    #[test]
    fn prop_columnar_rtree_bbox_query_matches_bruteforce(
        geoms in prop::collection::vec(arb_simple_geom(), 1..=30),
        qx0 in 0i32..=12,
        qy0 in 0i32..=12,
        qw in 1i32..=4,
        qh in 1i32..=4,
    ) {
        let features: Vec<Value> = geoms
            .iter()
            .enumerate()
            .map(|(i, g)| g.to_feature(i))
            .collect();
        let layer = ColumnarLayer::from_features(&features, 1).expect("columnar build");
        let bbox = [
            qx0 as f64 * 0.25,
            qy0 as f64 * 0.25,
            (qx0 + qw) as f64 * 0.25,
            (qy0 + qh) as f64 * 0.25,
        ];
        let actual = layer.query_bbox_candidates(bbox);
        let expected: Vec<usize> = layer
            .bboxes()
            .iter()
            .enumerate()
            .filter_map(|(i, b)| {
                let b = (*b)?;
                let overlaps = b[0] <= bbox[2] && b[2] >= bbox[0] && b[1] <= bbox[3] && b[3] >= bbox[1];
                overlaps.then_some(i)
            })
            .collect();
        prop_assert_eq!(actual, expected);
    }
}

// ---------------------------------------------------------------------------
// 5. split.rs filename sanitizer & Unicode case-folding deduplicator
// ---------------------------------------------------------------------------

fn is_forbidden_windows_name(name: &str) -> bool {
    let base = name
        .split('.')
        .next()
        .unwrap_or(name)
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

fn assert_safe_filename(name: &str, max_chars: usize) -> Result<(), TestCaseError> {
    prop_assert!(!name.is_empty(), "sanitized name must not be empty");
    prop_assert!(
        name.chars().count() <= max_chars,
        "length {} exceeded max_chars {} for {:?}",
        name.chars().count(),
        max_chars,
        name
    );
    prop_assert!(!name.contains(".."), "must not contain '..': {:?}", name);
    for ch in name.chars() {
        prop_assert!(!ch.is_control(), "must not contain control char: {:?}", name);
        prop_assert!(
            !matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'),
            "must not contain illegal char {:?} in {:?}",
            ch,
            name
        );
    }
    prop_assert!(
        !name.starts_with('.') && !name.ends_with('.'),
        "must not start or end with dot: {:?}",
        name
    );
    prop_assert!(
        !name.chars().next().unwrap().is_whitespace()
            && !name.chars().last().unwrap().is_whitespace(),
        "must not start or end with whitespace: {:?}",
        name
    );
    prop_assert!(
        !is_forbidden_windows_name(name),
        "must not be a Windows reserved device name: {:?}",
        name
    );
    if max_chars >= 6 {
        prop_assert!(
            !name.chars().all(|c| c == '_'),
            "must not be all underscores: {:?}",
            name
        );
    }
    Ok(())
}

fn arb_tricky_name() -> impl Strategy<Value = String> {
    prop_oneof![
        "\\PC{0,120}",
        prop::sample::select(vec![
            "CON".to_string(),
            "CON .txt".to_string(),
            "con.geojson".to_string(),
            "CONIN$".to_string(),
            "CONOUT$".to_string(),
            "CONIN$.txt".to_string(),
            "NUL.".to_string(),
            "NUL   .   ".to_string(),
            "COM1 .shp".to_string(),
            "LPT9".to_string(),
            "___".to_string(),
            "///".to_string(),
            "../../etc/passwd".to_string(),
            "Ä".to_string(),
            "ä".to_string(),
            "Ö".to_string(),
            "ö".to_string(),
            "Ü".to_string(),
            "ü".to_string(),
            "   ...  ".to_string(),
            "".to_string(),
            "a\x00b\nc".to_string(),
        ]),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn prop_split_sanitizer_invariants(
        raw in arb_tricky_name(),
        max_chars in 6usize..=120,
    ) {
        let safe = sanitize_split_filename(&raw, max_chars);
        assert_safe_filename(&safe, max_chars)?;
    }

    #[test]
    fn prop_split_group_dedup_is_unique_under_unicode_lowercase(
        names in prop::collection::vec(arb_tricky_name(), 1..=40),
    ) {
        let features: Vec<Value> = names
            .iter()
            .map(|k| json!({
                "type": "Feature",
                "geometry": { "type": "Point", "coordinates": [0.0, 0.0] },
                "properties": { "k": k }
            }))
            .collect();

        let groups = group_features_by_attribute(&features, "k", 200)
            .expect("group_features_by_attribute should succeed");

        let mut seen_lower = HashSet::with_capacity(groups.len());
        let mut total_features = 0usize;
        for g in &groups {
            assert_safe_filename(&g.sanitized_name, DEFAULT_MAX_FILENAME_CHARS)?;
            let folded = g.sanitized_name.to_lowercase();
            prop_assert!(
                seen_lower.insert(folded),
                "duplicate filename under Unicode .to_lowercase(): {:?}",
                g.sanitized_name
            );
            total_features += g.feature_indices.len();
        }
        prop_assert_eq!(total_features, features.len());
    }
}
