use serde_json::Value;

#[test]
fn every_registered_tool_rejects_unknown_arguments_without_panicking() {
    for tool in spatial_core::registry::ANALYSES {
        let name = tool.id();
        for args in [
            serde_json::json!({"arbitrarySql":"SELECT 1"}),
            serde_json::json!([]),
            Value::Null,
        ] {
            let result = std::panic::catch_unwind(|| spatial_core::analyze(name, &args, &[], None));
            assert!(result.is_ok(), "{name} panicked");
            assert!(
                result.unwrap().is_err(),
                "{name} accepted invalid arguments"
            );
        }
    }
}

#[test]
fn pure_parameters_reject_references_and_wrong_types_in_both_entrypoints() {
    use serde_json::json;
    let features =
        [json!({"type":"Feature","properties":{},"geometry":{"type":"Point","coordinates":[0,0]}})];
    for (name, args) in [
        ("buffer", json!({"distanceMeters":"10"})),
        ("buffer", json!({"distanceMeters":null})),
        ("simplify", json!({"toleranceMeters":100001})),
        ("dissolve", json!({"groupBy":7})),
        ("spatial_query", json!({"predicate":"unsupported"})),
        ("spatial_query", json!({"predicate":false})),
        ("spatial_query", json!({"bbox":[0,0,"1",1]})),
        ("spatial_query", json!({"bbox":[0,0,1]})),
        (
            "layer_summary",
            json!({"source":{"path":"private.geojson"}}),
        ),
        ("layer_summary", json!({"target":{"resultId":"cached"}})),
    ] {
        assert!(
            spatial_core::analyze(name, &args, &features, None).is_err(),
            "{name}: {args}"
        );
        assert!(
            spatial_core::input::execute(name, &args, &features, None).is_err(),
            "{name}: {args}"
        );
    }
    assert!(spatial_core::input::execute(
        "spatial_query",
        &json!({"bbox":[-1,-1,1,1]}),
        &features,
        Some(&features)
    )
    .is_err());
    assert!(spatial_core::input::execute(
        "spatial_query",
        &json!({"bbox":[-1,-1,1,1]}),
        &features,
        None
    )
    .is_ok());
}

#[test]
fn registry_is_unique_and_does_not_expand_gui_exposure() {
    use std::collections::HashSet;
    let mut ids = HashSet::new();
    for spec in spatial_core::registry::ANALYSES {
        assert!(ids.insert(spec.id()));
        let schema = spec.parameter_schema();
        assert!(schema["properties"].get("source").is_none());
        assert!(schema["properties"].get("target").is_none());
        let mut required_stub = serde_json::json!({});
        for parameter in spec.parameters {
            if parameter.required() {
                required_stub[parameter.key()] = match parameter.key() {
                    "distanceMeters" | "toleranceMeters" => serde_json::json!(10),
                    "condition" => {
                        serde_json::json!({"field":"a","op":"eq","value":1})
                    }
                    "metrics" => {
                        serde_json::json!([{"name":"c","op":"count_all"}])
                    }
                    "expression" => serde_json::json!("1 + 1"),
                    _ => serde_json::json!("field_a"),
                };
            }
        }
        for parameter in spec.parameters {
            if let Some(default) = parameter.schema().get("default") {
                let mut args = required_stub.clone();
                args[parameter.key()] = default.clone();
                assert!(
                    spec.validate(&args).is_ok(),
                    "{}: default for {} failed validation",
                    spec.id(),
                    parameter.key()
                );
            }
        }
    }
    assert_eq!(ids.len(), 30);
    let metadata = spatial_core::registry::metadata();
    assert_eq!(metadata.iter().filter(|s| s["gui"] == true).count(), 27);
    assert_eq!(
        metadata
            .iter()
            .find(|s| s["id"] == "clean_geometries")
            .unwrap()["gui"],
        true
    );
}

#[test]
fn baseline_23_tools_keep_exact_description_and_parameter_schema() {
    let baseline: Value =
        serde_json::from_str(include_str!("../tool-contract-baseline.json")).unwrap();
    let baseline_items = baseline.as_array().unwrap();
    assert_eq!(baseline_items.len(), 23);
    for old in baseline_items {
        let name = old["name"].as_str().unwrap();
        let spec = spatial_core::registry::find(name)
            .unwrap_or_else(|| panic!("missing baseline tool {name}"));
        assert_eq!(
            spec.description,
            old["description"].as_str().unwrap(),
            "baseline description changed for {name}"
        );
        let mut current_schema = spec.parameter_schema();
        if name == "spatial_join" {
            current_schema["properties"]
                .as_object_mut()
                .unwrap()
                .remove("aggregations");
        }
        let mut old_props = old["inputSchema"]["properties"].as_object().unwrap().clone();
        old_props.remove("source");
        old_props.remove("target");
        assert_eq!(
            current_schema["properties"],
            Value::Object(old_props),
            "baseline parameter properties changed for {name}"
        );
        let old_req: Vec<&str> = old["inputSchema"]["required"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .filter(|k| !matches!(*k, "source" | "target"))
            .collect();
        let cur_req: Vec<&str> = current_schema["required"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(cur_req, old_req, "baseline required params changed for {name}");
    }
}
