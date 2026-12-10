use serde_json::{json, Value};
use spatial_core::{analyze, input};

fn square(x: f64, y: f64, size: f64, props: Value) -> Value {
    json!({
        "type": "Feature",
        "geometry": {
            "type": "Polygon",
            "coordinates": [[[x, y], [x + size, y], [x + size, y + size], [x, y + size], [x, y]]]
        },
        "properties": props
    })
}

fn mask_with_hole() -> Value {
    json!({
        "type": "Feature",
        "geometry": {
            "type": "Polygon",
            "coordinates": [
                [[0.0, 0.0], [4.0, 0.0], [4.0, 4.0], [0.0, 4.0], [0.0, 0.0]],
                [[1.0, 1.0], [1.0, 3.0], [3.0, 3.0], [3.0, 1.0], [1.0, 1.0]]
            ]
        },
        "properties": {"zone": "ring_city"}
    })
}

#[test]
fn clip_intersection_difference_support_points_and_multipoints_with_xyz() {
    let mask = vec![mask_with_hole()];
    let pts = vec![
        json!({"type":"Feature","id":"p1","geometry":{"type":"Point","coordinates":[0.5, 0.5, 12.5]},"properties":{"name":"inside"}}),
        json!({"type":"Feature","id":"p2","geometry":{"type":"Point","coordinates":[2.0, 2.0, 33.0]},"properties":{"name":"in_hole"}}),
        json!({"type":"Feature","id":"p3","geometry":{"type":"Point","coordinates":[5.0, 5.0, 44.0]},"properties":{"name":"outside"}}),
        json!({"type":"Feature","id":"mp","geometry":{"type":"MultiPoint","coordinates":[[0.5, 0.5, 10.0],[2.0, 2.0, 20.0],[3.5, 3.5, 30.0]]},"properties":{"name":"multi"}}),
    ];

    // Clip
    let clipped = input::execute("clip", &json!({}), &pts, Some(&mask)).unwrap();
    let feats = clipped["features"].as_array().unwrap();
    assert_eq!(feats.len(), 2);
    assert_eq!(feats[0]["id"], "p1");
    assert_eq!(feats[0]["geometry"]["coordinates"], json!([0.5, 0.5, 12.5]));
    assert_eq!(
        feats[1]["geometry"]["coordinates"],
        json!([[0.5, 0.5, 10.0], [3.5, 3.5, 30.0]])
    );

    // Intersection attaches target_ properties and drops id
    let inter = input::execute("intersection", &json!({}), &pts, Some(&mask)).unwrap();
    let ifeats = inter["features"].as_array().unwrap();
    assert_eq!(ifeats.len(), 2);
    assert_eq!(ifeats[0]["properties"]["name"], "inside");
    assert_eq!(ifeats[0]["properties"]["target_zone"], "ring_city");
    assert_eq!(ifeats[0]["geometry"]["coordinates"], json!([0.5, 0.5, 12.5]));
    assert!(ifeats[0].get("id").is_none());

    // Difference keeps points outside mask (including hole!)
    let diff = input::execute("difference", &json!({}), &pts, Some(&mask)).unwrap();
    let dfeats = diff["features"].as_array().unwrap();
    assert_eq!(dfeats.len(), 3);
    assert_eq!(dfeats[0]["id"], "p2");
    assert_eq!(dfeats[0]["geometry"]["coordinates"], json!([2.0, 2.0, 33.0]));
    assert_eq!(dfeats[1]["id"], "p3");
    assert_eq!(dfeats[2]["geometry"]["coordinates"], json!([[2.0, 2.0, 20.0]]));
}

#[test]
fn clip_intersection_difference_support_lines_and_preserve_original_z() {
    let mask = vec![square(1.0, 0.0, 2.0, json!({"zone": "mid"}))];
    // Line passes from (0,1,z=15) -> (2,1,z=25) -> (4,1,z=35)
    // Inside [1,3]x[0,2]: (1,1,z=0) -> (2,1,z=25) -> (3,1,z=0)
    // Outside: (0,1,z=15)->(1,1,z=0) and (3,1,z=0)->(4,1,z=35)
    let line = vec![json!({
        "type": "Feature",
        "id": "road-1",
        "geometry": {
            "type": "LineString",
            "coordinates": [[0.0, 1.0, 15.0], [2.0, 1.0, 25.0], [4.0, 1.0, 35.0]]
        },
        "properties": {"road": "G107"}
    })];

    let clipped = input::execute("clip", &json!({}), &line, Some(&mask)).unwrap();
    let cfeats = clipped["features"].as_array().unwrap();
    assert_eq!(cfeats.len(), 1);
    assert_eq!(cfeats[0]["properties"]["road"], "G107");
    let coords = cfeats[0]["geometry"]["coordinates"].as_array().unwrap();
    assert!(
        coords.iter().any(|c| (c[0].as_f64().unwrap() - 2.0).abs() < 1e-9 && c[2] == 25.0),
        "original interior vertex Z=25 must be preserved: {coords:?}"
    );
    assert!(
        coords.iter().any(|c| (c[0].as_f64().unwrap() - 1.0).abs() < 1e-9 && c[2] == 0),
        "new intersection vertex must have Z=0: {coords:?}"
    );

    let inter = input::execute("intersection", &json!({}), &line, Some(&mask)).unwrap();
    assert_eq!(inter["features"][0]["properties"]["target_zone"], "mid");
    assert_eq!(inter["features"][0]["properties"]["road"], "G107");

    let diff = input::execute("difference", &json!({}), &line, Some(&mask)).unwrap();
    let dfeats = diff["features"].as_array().unwrap();
    assert_eq!(dfeats.len(), 1);
    assert_eq!(dfeats[0]["geometry"]["type"], "MultiLineString");
    let segments = dfeats[0]["geometry"]["coordinates"].as_array().unwrap();
    assert_eq!(segments.len(), 2);
    let all_pts: Vec<&Value> = segments
        .iter()
        .flat_map(|s| s.as_array().unwrap().iter())
        .collect();
    assert!(all_pts.iter().any(|c| c[2] == 15.0));
    assert!(all_pts.iter().any(|c| c[2] == 35.0));
    assert!(all_pts.iter().any(|c| c[2] == 0));
}

#[test]
fn calculate_field_evaluates_expressions_handles_overwrite_and_on_error() {
    let features = vec![
        square(114.0, 30.0, 0.01, json!({"name": "a", "num": 10, "den": 2})),
        square(114.02, 30.0, 0.01, json!({"name": "b", "num": 10, "den": 0})),
    ];

    // Default onError=fail rejects division by zero
    let err = input::execute(
        "calculate_field",
        &json!({"outputField": "ratio", "expression": "[num] / [den]"}),
        &features,
        None,
    )
    .unwrap_err();
    assert!(err.contains("除数不能为零"), "{err}");

    // onError=null writes null for failing feature
    let res = input::execute(
        "calculate_field",
        &json!({"outputField": "ratio", "expression": "[num] / [den]", "onError": "null"}),
        &features,
        None,
    )
    .unwrap();
    assert_eq!(res["features"][0]["properties"]["ratio"], 5);
    assert!(res["features"][1]["properties"]["ratio"].is_null());
    assert_eq!(res["analysis"]["errorCount"], 1);

    // overwriteExisting=false rejects existing field
    assert!(input::execute(
        "calculate_field",
        &json!({"outputField": "name", "expression": "upper([name])"}),
        &features,
        None,
    )
    .is_err());

    // overwriteExisting=true succeeds
    let updated = input::execute(
        "calculate_field",
        &json!({"outputField": "name", "expression": "upper([name])", "overwriteExisting": true}),
        &features,
        None,
    )
    .unwrap();
    assert_eq!(updated["features"][0]["properties"]["name"], "A");
    assert_eq!(updated["features"][1]["properties"]["name"], "B");
}

#[test]
fn fix_geometries_repairs_unclosed_reversed_duplicate_and_bowtie_and_applies_policies() {
    let features = vec![
        // 0: valid CCW square -> unchanged
        square(0.0, 0.0, 1.0, json!({"k": "ok"})),
        // 1: unclosed + consecutive duplicate + CW winding -> repaired
        json!({
            "type": "Feature",
            "id": "f-unclosed",
            "geometry": {
                "type": "Polygon",
                "coordinates": [[[0.0, 0.0], [0.0, 2.0], [0.0, 2.0], [2.0, 2.0], [2.0, 0.0]]]
            },
            "properties": {"k": "cw_dup_unclosed"}
        }),
        // 2: self-intersecting bowtie with XYZ -> repaired into valid MultiPolygon preserving Z
        json!({
            "type": "Feature",
            "id": "f-bowtie",
            "geometry": {
                "type": "Polygon",
                "coordinates": [[[0.0, 0.0, 10.0], [2.0, 2.0, 20.0], [0.0, 2.0, 30.0], [2.0, 0.0, 40.0], [0.0, 0.0, 10.0]]]
            },
            "properties": {"k": "bowtie"}
        }),
        // 3: null geometry -> unfixable
        json!({
            "type": "Feature",
            "id": "f-null",
            "geometry": null,
            "properties": {"k": "null"}
        }),
    ];

    // Default invalidPolicy = drop
    let dropped = analyze("fix_geometries", &json!({}), &features, None).unwrap();
    assert_eq!(dropped["features"].as_array().unwrap().len(), 3);
    assert_eq!(dropped["analysis"]["unchangedCount"], 1);
    assert_eq!(dropped["analysis"]["repairedCount"], 2);
    assert_eq!(dropped["analysis"]["unfixableCount"], 1);
    assert_eq!(dropped["analysis"]["droppedCount"], 1);
    // Repaired bowtie should now pass topology_check!
    let topo = analyze(
        "topology_check",
        &json!({}),
        &[dropped["features"][2].clone()],
        None,
    )
    .unwrap();
    assert_eq!(topo["valid"], true);

    // invalidPolicy = keep
    let kept = analyze(
        "fix_geometries",
        &json!({"invalidPolicy": "keep"}),
        &features,
        None,
    )
    .unwrap();
    assert_eq!(kept["features"].as_array().unwrap().len(), 4);
    assert_eq!(kept["analysis"]["droppedCount"], 0);
    assert_eq!(kept["analysis"]["unfixableCount"], 1);
    assert!(kept["features"][3]["geometry"].is_null());

    // invalidPolicy = fail
    assert!(analyze(
        "fix_geometries",
        &json!({"invalidPolicy": "fail"}),
        &features,
        None,
    )
    .is_err());
}

#[test]
fn union_produces_non_overlapping_mosaic_with_exact_area_and_attributes() {
    let a = vec![square(0.0, 0.0, 2.0, json!({"a_id": "A1", "shared": "from_a"}))];
    let b = vec![square(1.0, 0.0, 2.0, json!({"b_id": "B1", "shared": "from_b"}))];

    let res = input::execute("union", &json!({}), &a, Some(&b)).unwrap();
    let feats = res["features"].as_array().unwrap();
    // Expect 3 pieces: A∩B (area 2), A\B (area 2), B\A (area 2), total = 6
    assert_eq!(feats.len(), 3);

    let topo = analyze("topology_check", &json!({}), feats, None).unwrap();
    assert_eq!(topo["valid"], true, "union output must be non-overlapping: {topo}");

    let inter_feat = feats
        .iter()
        .find(|f| f["properties"].get("a_id").is_some() && f["properties"].get("target_b_id").is_some())
        .expect("missing A ∩ B piece");
    assert_eq!(inter_feat["properties"]["shared"], "from_a");
    assert_eq!(inter_feat["properties"]["target_shared"], "from_b");

    let a_only = feats
        .iter()
        .find(|f| f["properties"].get("a_id").is_some() && f["properties"].get("target_b_id").is_none())
        .expect("missing A \\ B piece");
    assert_eq!(a_only["properties"]["a_id"], "A1");

    let b_only = feats
        .iter()
        .find(|f| f["properties"].get("b_id").is_some())
        .expect("missing B \\ A piece");
    assert_eq!(b_only["properties"]["b_id"], "B1");
}

#[test]
fn table_join_supports_null_geometry_targets_left_inner_all_case_and_coercion() {
    let source = vec![
        json!({"type":"Feature","id":"s1","geometry":{"type":"Point","coordinates":[114.3, 30.5, 10.0]},"properties":{"code":"420100","name":"Wuhan"}}),
        json!({"type":"Feature","id":"s2","geometry":{"type":"Point","coordinates":[114.4, 30.6, 20.0]},"properties":{"code":"HB","name":"Hubei"}}),
        json!({"type":"Feature","id":"s3","geometry":{"type":"Point","coordinates":[114.5, 30.7, 30.0]},"properties":{"code":null,"name":"NullCode"}}),
    ];
    // Pure attribute table (geometry: null) — like Excel/CSV
    let target = vec![
        json!({"type":"Feature","geometry":null,"properties":{"adcode":420100,"pop":1360,"tag":"t1"}}),
        json!({"type":"Feature","geometry":null,"properties":{"adcode":420100,"pop":1370,"tag":"t2"}}),
        json!({"type":"Feature","geometry":null,"properties":{"adcode":"hb","pop":5800,"tag":"t3"}}),
        json!({"type":"Feature","geometry":null,"properties":{"adcode":null,"pop":999,"tag":"bad"}}),
    ];

    // Left join + first + coerceStringNumber + caseSensitive=false + targetFields + prefix
    let left = input::execute(
        "table_join",
        &json!({
            "sourceField": "code",
            "targetField": "adcode",
            "joinType": "left",
            "matchStrategy": "first",
            "targetFields": ["pop"],
            "prefix": "tbl_",
            "caseSensitive": false,
            "coerceStringNumber": true
        }),
        &source,
        Some(&target),
    )
    .unwrap();
    let lfeats = left["features"].as_array().unwrap();
    assert_eq!(lfeats.len(), 3);
    assert_eq!(lfeats[0]["properties"]["tbl_pop"], 1360);
    assert!(lfeats[0]["properties"].get("tbl_tag").is_none());
    assert_eq!(lfeats[1]["properties"]["tbl_pop"], 5800);
    // Null never matches null!
    assert!(lfeats[2]["properties"].get("tbl_pop").is_none());
    assert_eq!(lfeats[0]["geometry"]["coordinates"], json!([114.3, 30.5, 10.0]));

    // Inner join + matchStrategy=all expands 1:N matches
    let inner_all = input::execute(
        "table_join",
        &json!({
            "sourceField": "code",
            "targetField": "adcode",
            "joinType": "inner",
            "matchStrategy": "all",
            "caseSensitive": true,
            "coerceStringNumber": true
        }),
        &source,
        Some(&target),
    )
    .unwrap();
    let ifeats = inner_all["features"].as_array().unwrap();
    assert_eq!(ifeats.len(), 2);
    assert_eq!(ifeats[0]["properties"]["join_tag"], "t1");
    assert_eq!(ifeats[1]["properties"]["join_tag"], "t2");
    assert!(ifeats[0].get("id").is_none());
}

#[test]
fn split_by_attribute_preview_returns_table_with_sanitized_filenames() {
    let features = vec![
        json!({"type":"Feature","geometry":{"type":"Point","coordinates":[0,0]},"properties":{"district":"洪山区/东湖"}}),
        json!({"type":"Feature","geometry":{"type":"Point","coordinates":[1,1]},"properties":{"district":"CON"}}),
        json!({"type":"Feature","geometry":{"type":"Point","coordinates":[2,2]},"properties":{"district":"con"}}),
        json!({"type":"Feature","geometry":{"type":"Point","coordinates":[3,3]},"properties":{"district":null}}),
        json!({"type":"Feature","geometry":{"type":"Point","coordinates":[4,4]},"properties":{}}),
    ];

    let report = input::execute(
        "split_by_attribute",
        &json!({"field": "district"}),
        &features,
        None,
    )
    .unwrap();
    assert_eq!(report["type"], "table");
    assert_eq!(report["groupCount"], 5);
    let groups = report["groups"].as_array().unwrap();
    assert_eq!(groups[0]["filename"], "洪山区_东湖");
    assert_eq!(groups[1]["filename"], "_CON");
    assert_eq!(groups[2]["filename"], "_con_2");
    assert_eq!(groups[3]["filename"], "_null");
    assert_eq!(groups[4]["filename"], "_missing");
}
