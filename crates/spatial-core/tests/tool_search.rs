use spatial_core::registry;
use spatial_core::tool_search::{default_tool_entries, search_tools, SearchRequest};
use std::collections::HashSet;

#[test]
fn extract_by_attribute_schema_is_compact_and_complete() {
    let spec = registry::find("extract_by_attribute").expect("extract_by_attribute must exist");
    let param_schema = spec.parameter_schema();
    let param_bytes = serde_json::to_string(&param_schema).unwrap().len();
    assert!(
        param_bytes <= 2500,
        "extract_by_attribute parameter_schema too large: {param_bytes} bytes"
    );

    let cond = &param_schema["properties"]["condition"];
    let cond_bytes = serde_json::to_string(cond).unwrap().len();
    println!(
        "extract_by_attribute schema bytes: condition={cond_bytes}, parameter_schema={param_bytes}"
    );
    assert!(
        cond_bytes <= 1500,
        "condition_schema too large: {cond_bytes} bytes"
    );
    assert_eq!(cond["type"], "object");
    assert_eq!(cond["additionalProperties"], false);
    for key in ["field", "op", "value", "all", "any"] {
        assert!(
            cond["properties"].get(key).is_some(),
            "condition_schema missing property {key}"
        );
    }
    let ops = cond["properties"]["op"]["enum"]
        .as_array()
        .expect("op enum must be array");
    assert_eq!(ops.len(), 10);
}

#[test]
fn default_catalog_covers_all_53_tools_without_duplicates() {
    let entries = default_tool_entries();
    assert_eq!(entries.len(), 53, "expected 23 host + 30 spatial tools");

    let mut names = HashSet::new();
    for entry in &entries {
        assert!(names.insert(entry.name.as_str()), "duplicate tool {}", entry.name);
        assert!(!entry.zh_title.is_empty());
        assert!(!entry.en_title.is_empty());
        assert!(!entry.category.is_empty());
        assert!(matches!(entry.risk_level.as_str(), "L0" | "L1" | "L2" | "L3"));
        assert!(!entry.description.is_empty());
        // Verify serde::Serialize works cleanly
        let json = serde_json::to_value(entry).unwrap();
        assert_eq!(json["name"], entry.name);
    }

    for host_tool in [
        "list_layers",
        "describe_layer",
        "read_features",
        "load_vector_file",
        "read_result",
        "list_results",
        "publish_result",
        "release_result",
        "reproject",
        "zgis_batch",
        "inspect_gdb_layers",
        "inspect_excel_sheets",
        "export_split_by_attribute",
        "set_layer_visibility",
        "set_layer_style",
        "zoom_to_layer",
        "select_features",
        "set_basemap",
        "rename_layer",
        "update_feature_attributes",
        "delete_features",
        "split_layer_to_memory",
        "export_layer",
    ] {
        assert!(names.contains(host_tool), "missing host tool {host_tool}");
    }
    for (tool, expected_cat, expected_level) in [
        ("set_layer_visibility", "view", "L1"),
        ("set_layer_style", "style", "L1"),
        ("zoom_to_layer", "view", "L1"),
        ("select_features", "view", "L1"),
        ("set_basemap", "view", "L1"),
        ("rename_layer", "view", "L1"),
        ("update_feature_attributes", "edit", "L2"),
        ("delete_features", "edit", "L2"),
        ("split_layer_to_memory", "edit", "L2"),
        ("export_layer", "export", "L3"),
        ("export_split_by_attribute", "export", "L3"),
    ] {
        let entry = entries.iter().find(|e| e.name == tool).unwrap();
        assert_eq!(entry.category, expected_cat, "category mismatch for {tool}");
        assert_eq!(entry.risk_level, expected_level, "risk_level mismatch for {tool}");
    }
    for spec in registry::ANALYSES {
        assert!(names.contains(spec.id()), "missing spatial tool {}", spec.id());
    }
}

#[test]
fn forty_chinese_and_mixed_queries_meet_top3_accuracy_target() {
    let entries = default_tool_entries();

    // 40 条纯中文与中英混排真实 GIS 任务检索用例：(查询文本, 可选当前几何类型, 期望命中的工具名)
    let cases: [(&str, Option<&str>, &str); 40] = [
        ("帮我给道路做500米缓冲区", Some("line"), "buffer"),
        ("用行政区边界裁剪土地利用图层", Some("polygon"), "clip"),
        ("把相邻相同地类的图斑按字段融合", Some("polygon"), "dissolve"),
        ("把两个面图层合并成一个图层", Some("polygon"), "merge"),
        ("求两个多边形图层的相交重叠区域", Some("polygon"), "intersection"),
        ("从建设用地里挖空擦除生态红线范围", Some("polygon"), "difference"),
        ("计算两个图层的对称差异或非重叠区域", Some("polygon"), "symmetric_difference"),
        ("找出落在规划区范围内的所有要素做空间筛选", Some("point"), "spatial_query"),
        ("把行政区名称通过空间连接属性挂接到点位上", Some("point"), "spatial_join"),
        ("查找每个居民点距离最近的医院", Some("point"), "nearest"),
        ("统计每个街道多边形内有多少个POI点", Some("polygon"), "count_points"),
        ("提取每个地块的质心中心点", Some("polygon"), "centroid"),
        ("生成保证落在多边形内部的表面代表点", Some("polygon"), "point_on_surface"),
        ("求这批点要素的最小凸多边形凸包", Some("point"), "convex_hull"),
        ("生成每个要素的外接矩形 bbox 包络框", Some("polygon"), "envelope"),
        ("把 MultiPolygon 多部件要素炸开打散成单部件", Some("polygon"), "multipart_to_singleparts"),
        ("提取道路折线的所有转折点顶点和节点", Some("line"), "extract_vertices"),
        ("把地块多边形面边界转换成线图层", Some("polygon"), "polygon_to_lines"),
        ("用 Douglas-Peucker 对复杂折线做10米抽稀简化", Some("line"), "simplify"),
        ("计算每个地块的面积和周长并写入字段", Some("polygon"), "geometry_attributes"),
        ("检查图层是否存在自相交无效几何或面重叠拓扑错误", Some("polygon"), "topology_check"),
        ("清理移除图层里的空几何和无效几何", Some("polygon"), "clean_geometries"),
        ("查看这个图层的概况摘要和四至范围", Some("polygon"), "layer_summary"),
        ("按属性条件筛选出面积大于1000的住宅用地", Some("polygon"), "extract_by_attribute"),
        ("按区县分组汇总统计各类型面积总和与均值", Some("polygon"), "field_statistics"),
        ("从本地导入读取一个 shp 或 geojson 矢量文件", None, "load_vector_file"),
        ("把刚才的分析结果发布添加到地图图层中", None, "publish_result"),
        ("看看当前工作区里有哪些图层", None, "list_layers"),
        ("查看目标图层的字段结构和要素数", None, "describe_layer"),
        ("释放清理不再需要的临时分析缓存回收内存", None, "release_result"),
        // === 新增 10 条 Phase 1B 核心工具检索回归 ===
        ("修复自相交蝴蝶结多边形和未闭合面环几何修复", Some("polygon"), "fix_geometries"),
        ("对两个规划面图层做全联合叠置生成无重叠拼图 union", Some("polygon"), "union"),
        ("把Excel无几何属性表按行政区编码左连接挂接到地块图层", Some("polygon"), "table_join"),
        ("用字段计算器公式表达式新建派生属性字段 calculate_field", Some("polygon"), "calculate_field"),
        ("按乡镇字段分组预览拆分清单和文件名 split_by_attribute", Some("polygon"), "split_by_attribute"),
        ("把图层坐标系从 CGCS2000 投影转换重投影到 WGS84 EPSG:4326", Some("polygon"), "reproject"),
        ("把多个空间分析步骤编排成批量流水线工作流一次执行 zgis_batch", None, "zgis_batch"),
        ("查看本地 FileGDB 地理数据库里有哪些图层和坐标系", None, "inspect_gdb_layers"),
        ("探测 Excel xlsx 工作簿里有哪些 sheet 工作表和表头字段", None, "inspect_excel_sheets"),
        ("按区县字段把矢量图层批量拆分导出为多个独立文件", Some("polygon"), "export_split_by_attribute"),
    ];

    let mut top1_hits = 0usize;
    let mut top3_hits = 0usize;
    let mut misses = Vec::new();

    for (query, geom, expected) in cases {
        let hits = search_tools(
            &entries,
            &SearchRequest {
                query: query.to_owned(),
                category: None,
                level: None,
                active_geometry_kind: geom.map(str::to_owned),
                limit: 5,
            },
        );
        let top3: Vec<String> = hits.iter().take(3).map(|h| h.name.clone()).collect();
        if top3.first().map(String::as_str) == Some(expected) {
            top1_hits += 1;
        }
        if top3.iter().any(|name| name == expected) {
            top3_hits += 1;
        } else {
            misses.push((query, expected, top3));
        }
    }

    let rate = (top3_hits as f64) / (cases.len() as f64);
    println!(
        "tool_search 40-query benchmark: Top-1={top1_hits}/{}, Top-3={top3_hits}/{} ({:.1}%)",
        cases.len(),
        cases.len(),
        rate * 100.0
    );
    assert!(
        rate >= 0.95,
        "Top-3 hit rate {:.1}% ({top3_hits}/{}) < 95%; Top-1={top1_hits}; misses={misses:?}",
        rate * 100.0,
        cases.len()
    );
    assert_eq!(
        top3_hits,
        cases.len(),
        "Expected 100% Top-3 hit rate (Top-1={top1_hits}/{}); misses={misses:?}",
        cases.len()
    );
}

#[test]
fn filters_empty_query_and_geometry_kind_boosting_work() {
    let entries = default_tool_entries();

    // Empty query returns stable order filtered by category & level
    let l1 = search_tools(
        &entries,
        &SearchRequest {
            query: "   ".into(),
            category: None,
            level: Some("L1".into()),
            active_geometry_kind: None,
            limit: 20,
        },
    );
    let l1_names: Vec<&str> = l1.iter().map(|h| h.name.as_str()).collect();
    assert_eq!(
        l1_names,
        vec![
            "publish_result",
            "release_result",
            "set_layer_visibility",
            "set_layer_style",
            "zoom_to_layer",
            "select_features",
            "set_basemap",
            "rename_layer",
        ]
    );
    assert!(l1.iter().all(|h| h.score == 0 && h.matched_terms.is_empty()));

    let l2 = search_tools(
        &entries,
        &SearchRequest {
            query: "".into(),
            category: None,
            level: Some("L2".into()),
            active_geometry_kind: None,
            limit: 10,
        },
    );
    let l2_names: Vec<&str> = l2.iter().map(|h| h.name.as_str()).collect();
    assert_eq!(
        l2_names,
        vec![
            "update_feature_attributes",
            "delete_features",
            "split_layer_to_memory",
        ]
    );

    let l3 = search_tools(
        &entries,
        &SearchRequest {
            query: "".into(),
            category: None,
            level: Some("L3".into()),
            active_geometry_kind: None,
            limit: 10,
        },
    );
    let l3_names: Vec<&str> = l3.iter().map(|h| h.name.as_str()).collect();
    assert_eq!(l3_names, vec!["export_split_by_attribute", "export_layer"]);

    // Category filter narrows results
    let cache_hits = search_tools(
        &entries,
        &SearchRequest {
            query: "缓存".into(),
            category: Some("cache".into()),
            level: None,
            active_geometry_kind: None,
            limit: 10,
        },
    );
    assert!(!cache_hits.is_empty());
    assert!(cache_hits.iter().all(|h| h.category == "cache"));

    // Active geometry kind boosts compatible specialized tools
    let as_polygon = search_tools(
        &entries,
        &SearchRequest {
            query: "边界".into(),
            category: None,
            level: None,
            active_geometry_kind: Some("polygon".into()),
            limit: 5,
        },
    );
    let as_point = search_tools(
        &entries,
        &SearchRequest {
            query: "边界".into(),
            category: None,
            level: None,
            active_geometry_kind: Some("point".into()),
            limit: 5,
        },
    );
    let poly_score = as_polygon
        .iter()
        .find(|h| h.name == "polygon_to_lines")
        .unwrap()
        .score;
    let point_score = as_point
        .iter()
        .find(|h| h.name == "polygon_to_lines")
        .unwrap()
        .score;
    assert!(
        poly_score > point_score,
        "polygon active_geometry_kind should boost polygon_to_lines ({poly_score} <= {point_score})"
    );

    // SearchHit serializes cleanly
    let serialized = serde_json::to_value(&as_polygon[0]).unwrap();
    assert!(serialized["score"].as_u64().unwrap() > 0);
    assert!(serialized["matched_terms"].is_array());
}

#[test]
fn phase1c_bilingual_queries_hit_l1_l2_l3_tools() {
    let entries = default_tool_entries();
    let cases: [(&str, Option<&str>, &str); 22] = [
        // Chinese queries
        ("隐藏图层", None, "set_layer_visibility"),
        ("按字段分类配色", Some("polygon"), "set_layer_style"),
        ("缩放到图层", None, "zoom_to_layer"),
        ("选中要素", Some("point"), "select_features"),
        ("切换底图", None, "set_basemap"),
        ("重命名图层", None, "rename_layer"),
        ("批量修改属性", Some("polygon"), "update_feature_attributes"),
        ("删除要素", Some("point"), "delete_features"),
        ("拆分为内存图层", Some("polygon"), "split_layer_to_memory"),
        ("导出GeoPackage", Some("polygon"), "export_layer"),
        ("按属性拆分导出", Some("polygon"), "export_split_by_attribute"),
        // English queries
        ("hide layer visibility", None, "set_layer_visibility"),
        ("categorized choropleth style labels", Some("polygon"), "set_layer_style"),
        ("zoom fit viewport bbox", None, "zoom_to_layer"),
        ("highlight select features", Some("point"), "select_features"),
        ("switch osm basemap tile", None, "set_basemap"),
        ("rename layer display name", None, "rename_layer"),
        ("batch update feature attributes", Some("polygon"), "update_feature_attributes"),
        ("delete features from working copy", Some("point"), "delete_features"),
        ("split layer to memory layers", Some("polygon"), "split_layer_to_memory"),
        ("export layer to gpkg geopackage", Some("polygon"), "export_layer"),
        ("export split by attribute directory", Some("polygon"), "export_split_by_attribute"),
    ];

    let mut misses = Vec::new();
    for (query, geom, expected) in cases {
        let hits = search_tools(
            &entries,
            &SearchRequest {
                query: query.to_owned(),
                category: None,
                level: None,
                active_geometry_kind: geom.map(str::to_owned),
                limit: 3,
            },
        );
        let top3: Vec<String> = hits.iter().map(|h| h.name.clone()).collect();
        if !top3.iter().any(|name| name == expected) {
            misses.push((query, expected, top3));
        }
    }
    assert!(
        misses.is_empty(),
        "Phase 1C bilingual search misses: {misses:?}"
    );
}
