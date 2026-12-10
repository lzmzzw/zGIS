//! 用户工具箱的内存分析入口；不读取路径、MCP token 或数据库身份。
use serde_json::Value;
use tauri::State;

#[derive(Default)]
pub struct ProcessingState;

fn execute(
    operation: &str,
    parameters: &Value,
    source: &[Value],
    target: Option<&[Value]>,
) -> Result<Value, String> {
    spatial_core::with_checkpoint(crate::analysis_runtime::checkpoint, || {
        spatial_core::input::execute(operation, parameters, source, target)
    })
}

fn execute_snapshot(
    operation: &str,
    parameters: &Value,
    source: &[Value],
    source_columnar: Option<&spatial_core::columnar::ColumnarLayer>,
    target: Option<&[Value]>,
    target_columnar: Option<&spatial_core::columnar::ColumnarLayer>,
) -> Result<Value, String> {
    if matches!(operation, "layer_summary" | "spatial_query") {
        if let Some(src_col) = source_columnar {
            if target.is_none() || target_columnar.is_some() {
                let params = parameters.as_object().ok_or("分析参数必须是对象")?;
                if params.contains_key("source") || params.contains_key("target") {
                    return Err("工具箱只接受已加载的图层内容，不接受文件或缓存引用".into());
                }
                if source.is_empty() {
                    return Err("输入图层没有要素".into());
                }
                return spatial_core::with_checkpoint(crate::analysis_runtime::checkpoint, || {
                    spatial_core::analyze_columnar(
                        operation,
                        parameters,
                        src_col,
                        target_columnar,
                    )
                });
            }
        }
    }
    execute(operation, parameters, source, target)
}

#[cfg(test)]
fn execute_by_id(
    mcp: &crate::gis_mcp::GisMcp,
    operation: &str,
    parameters: &Value,
    source_layer_id: &str,
    target_layer_id: Option<&str>,
) -> Result<Value, String> {
    let (src_feats, src_col) = mcp
        .snapshot_layer(source_layer_id)
        .ok_or_else(|| "LAYER_NOT_SYNCED".to_string())?;
    let (tgt_feats, tgt_col) = match target_layer_id {
        Some(tgt_id) => {
            let (feats, col) = mcp
                .snapshot_layer(tgt_id)
                .ok_or_else(|| "LAYER_NOT_SYNCED".to_string())?;
            (Some(feats), col)
        }
        None => (None, None),
    };
    execute_snapshot(
        operation,
        parameters,
        &src_feats,
        src_col.as_deref(),
        tgt_feats.as_deref().map(Vec::as_slice),
        tgt_col.as_deref(),
    )
}

#[tauri::command]
pub async fn gis_run_analysis(
    _state: State<'_, ProcessingState>,
    operation: String,
    parameters: Value,
    source: Vec<Value>,
    target: Option<Vec<Value>>,
    job_id: Option<String>,
) -> Result<Value, String> {
    let id = job_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let guard = crate::analysis_runtime::global().start("desktop", &id)?;
    tauri::async_runtime::spawn_blocking(move || {
        guard.run(|| execute(&operation, &parameters, &source, target.as_deref()))
    })
    .await
    .map_err(|_| "空间分析执行失败，请重试")?
}

#[tauri::command]
pub async fn gis_run_analysis_by_id(
    mcp: State<'_, crate::gis_mcp::GisMcp>,
    operation: String,
    parameters: Value,
    job_id: Option<String>,
    source_layer_id: String,
    target_layer_id: Option<String>,
) -> Result<Value, String> {
    let (src_feats, src_col) = mcp
        .snapshot_layer(&source_layer_id)
        .ok_or_else(|| "LAYER_NOT_SYNCED".to_string())?;
    let (tgt_feats, tgt_col) = match target_layer_id.as_deref() {
        Some(tgt_id) => {
            let (feats, col) = mcp
                .snapshot_layer(tgt_id)
                .ok_or_else(|| "LAYER_NOT_SYNCED".to_string())?;
            (Some(feats), col)
        }
        None => (None, None),
    };
    let id = job_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let guard = crate::analysis_runtime::global().start("desktop", &id)?;
    tauri::async_runtime::spawn_blocking(move || {
        guard.run(|| {
            execute_snapshot(
                &operation,
                &parameters,
                &src_feats,
                src_col.as_deref(),
                tgt_feats.as_deref().map(Vec::as_slice),
                tgt_col.as_deref(),
            )
        })
    })
    .await
    .map_err(|_| "空间分析执行失败，请重试")?
}

#[tauri::command]
pub fn gis_cancel_analysis(job_id: String) -> bool {
    crate::analysis_runtime::global().cancel("desktop", &job_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn point() -> Value {
        json!({"type":"Feature","id":"p","geometry":{"type":"Point","coordinates":[116.,40.,19.]},"properties":{"name":"测试"}})
    }
    #[test]
    fn shared_input_entry_keeps_desktop_cancellation_and_restores_hook() {
        let runtime =
            crate::analysis_runtime::AnalysisRuntime::new(1, std::time::Duration::from_secs(10));
        let guard = runtime.start("processing-test", "cancel").unwrap();
        let result = guard.run(|| {
            runtime.cancel("processing-test", "cancel");
            execute("layer_summary", &json!({}), &[point()], None)
        });
        assert!(result.unwrap_err().contains("ANALYSIS_CANCELLED"));
        assert!(spatial_core::checkpoint().is_ok());
        assert!(execute("layer_summary", &json!({}), &[point()], None).is_ok());
    }
    #[test]
    fn direct_analysis_preserves_input_and_returns_geometry() {
        let source = vec![point()];
        let original = source.clone();
        let result = execute("buffer", &json!({"distanceMeters":100}), &source, None).unwrap();
        assert_eq!(source, original);
        assert_eq!(result["type"], "FeatureCollection");
        assert_eq!(result["features"][0]["properties"]["name"], "测试");
        let ring = result["features"][0]["geometry"]["coordinates"][0][0]
            .as_array()
            .unwrap();
        assert!(ring
            .iter()
            .all(|c| c.as_array().unwrap().len() == 3 && c[2] == 0));
    }
    #[test]
    fn rejects_handles_paths_and_unknown_parameters() {
        for parameters in [
            json!({"source":{"path":"private.geojson"},"distanceMeters":10}),
            json!({"target":{"layerId":"x"}}),
            json!({"arbitrarySql":"SELECT 1"}),
        ] {
            assert!(execute("buffer", &parameters, &[point()], None).is_err());
        }
        let mut feature = point();
        feature["dbKey"] = json!([1]);
        assert!(execute("layer_summary", &json!({}), &[feature], None).is_err());
        assert!(execute("unlisted", &json!({}), &[point()], None).is_err());
    }
    #[test]
    fn rejects_empty_oversized_and_non_feature_inputs() {
        assert!(execute("buffer", &json!({"distanceMeters":10}), &[], None).is_err());
        assert!(execute("layer_summary", &json!({}), &vec![point(); 100001], None).is_err());
        let mut feature = point();
        feature["type"] = json!("Point");
        assert!(execute("layer_summary", &json!({}), &[feature], None).is_err());
    }
    #[test]
    fn handle_based_analysis_matches_inline_and_reports_unsynced_layers() {
        let mcp = crate::gis_mcp::GisMcp::default();
        assert_eq!(
            execute_by_id(&mcp, "layer_summary", &json!({}), "unknown", None).unwrap_err(),
            "LAYER_NOT_SYNCED"
        );

        let src_features = vec![
            json!({"type":"Feature","id":"p1","geometry":{"type":"Point","coordinates":[114.3, 30.5]},"properties":{"name":"武汉"}}),
            json!({"type":"Feature","id":"p2","geometry":{"type":"Point","coordinates":[115.5, 31.5]},"properties":{"name":"黄石"}}),
        ];
        let tgt_features = vec![json!({
            "type":"Feature",
            "id":"poly1",
            "geometry":{"type":"Polygon","coordinates":[[[114.0,30.0],[115.0,30.0],[115.0,31.0],[114.0,31.0],[114.0,30.0]]]},
            "properties":{"region":"华中"}
        })];
        mcp.sync_test_layers(vec![
            json!({"id":"src","name":"Src","features":src_features}),
            json!({"id":"tgt","name":"Tgt","features":tgt_features}),
        ])
        .unwrap();

        // Unknown target also returns LAYER_NOT_SYNCED.
        assert_eq!(
            execute_by_id(&mcp, "spatial_query", &json!({}), "src", Some("missing")).unwrap_err(),
            "LAYER_NOT_SYNCED"
        );

        // Warm persistent RTree and verify columnar fast-path matches inline execution.
        let (_, tgt_col) = mcp.snapshot_layer("tgt").unwrap();
        let tgt_col = tgt_col.unwrap();
        let rtree_before = tgt_col.rtree() as *const _;

        let sum_inline = execute("layer_summary", &json!({}), &src_features, None).unwrap();
        let sum_by_id = execute_by_id(&mcp, "layer_summary", &json!({}), "src", None).unwrap();
        assert_eq!(sum_inline, sum_by_id);

        let q_inline =
            execute("spatial_query", &json!({"predicate":"within"}), &src_features, Some(&tgt_features)).unwrap();
        let q_by_id =
            execute_by_id(&mcp, "spatial_query", &json!({"predicate":"within"}), "src", Some("tgt")).unwrap();
        assert_eq!(q_inline, q_by_id);
        assert_eq!(tgt_col.rtree() as *const _, rtree_before);

        // Non-columnar-fast-path operator (buffer) shares Arc<Vec<Value>> and matches inline execution.
        let buf_inline =
            execute("buffer", &json!({"distanceMeters":100}), &src_features, None).unwrap();
        let buf_by_id =
            execute_by_id(&mcp, "buffer", &json!({"distanceMeters":100}), "src", None).unwrap();
        assert_eq!(buf_inline, buf_by_id);
    }
}
