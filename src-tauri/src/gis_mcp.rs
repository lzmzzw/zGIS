//! 仅绑定 loopback 的会话 MCP v2；支持 Adaptive/Full 双模、动态端口注册表、会话隔离 LRU、FIFO 排队与幂等保护。
use crate::mcp_v2::{self, HintStore, IdempotencyStore, McpMode};
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use tauri::{Emitter, Manager};
use tokio::{sync::Semaphore, task::JoinHandle};
#[derive(Clone)]
pub struct GisMcp {
    inner: Arc<Mutex<Inner>>,
    start_lock: Arc<tokio::sync::Mutex<()>>,
    sync_lock: Arc<tokio::sync::Mutex<()>>,
    instance_id: Arc<str>,
}
impl Default for GisMcp {
    fn default() -> Self {
        Self { inner: Arc::default(), start_lock: Arc::default(), sync_lock: Arc::default(), instance_id: uuid::Uuid::new_v4().to_string().into() }
    }
}
#[derive(Default)]
struct Inner {
    generation: u64,
    mode: McpMode,
    workspace_revision: u64,
    style_revision: u64,
    endpoint: Option<String>,
    port: Option<u16>,
    token: Option<String>,
    connection_file: Option<PathBuf>,
    server: Option<JoinHandle<()>>,
    layers: Vec<Arc<LayerSnapshot>>,
    active: Option<String>,
    startup_error: Option<String>,
    sync_error: Option<String>,
    results: HashMap<String, Cached>,
    queue: Vec<Publication>,
    queue_bytes: usize,
    audit: VecDeque<Value>,
    idempotency: IdempotencyStore,
    hints: HintStore,
}
#[derive(Clone)]
struct Cached {
    session_id: String,
    publishable: bool,
    bytes: usize,
    features: Arc<Vec<Value>>,
    summary: Arc<Value>,
    created: Instant,
    last_accessed: Instant,
    pinned: bool,
    versions: Vec<(String, String)>,
    published: bool,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpStatus {
    enabled: bool,
    mode: McpMode,
    endpoint: Option<String>,
    port: Option<u16>,
    token: Option<String>,
    startup_error: Option<String>,
    headers_helper: Option<String>,
    bridge_path: Option<String>,
    connection_file: Option<String>,
    workspace_revision: u64,
}
impl GisMcp {
    fn lock_inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn owner(&self, generation: u64) -> String { format!("mcp:{}:{generation}", self.instance_id) }
    #[cfg(test)]
    fn start_generation(&self) -> Option<u64> {
        let i = self.lock_inner();
        if i.server.is_some() {
            None
        } else {
            Some(i.generation)
        }
    }
    fn install_listener(
        &self,
        listener: tokio::net::TcpListener,
        generation: u64,
        external_access: bool,
    ) -> Result<(), String> {
        let local_addr = listener.local_addr().map_err(|e| e.to_string())?;
        let port = local_addr.port();
        let endpoint = format!("http://{local_addr}/mcp");
        let token = if external_access {
            crate::mcp_credentials::load_or_create()?
        } else {
            uuid::Uuid::new_v4().to_string()
        };
        let mut i = self.lock_inner();
        if i.generation != generation {
            return Err("MCP启动已被停止或撤销取消".into());
        }
        if i.server.is_some() {
            return Ok(());
        }
        let mut conn_file_written = None;
        if external_access {
            if let Some(conn_path) = mcp_v2::default_connection_file() {
                if mcp_v2::write_connection_file(&conn_path, &self.instance_id, &endpoint, port, generation).is_ok() {
                    conn_file_written = Some(conn_path);
                }
            }
        }
        i.startup_error = None;
        i.endpoint = Some(endpoint);
        i.port = Some(port);
        i.token = Some(token);
        i.connection_file = conn_file_written;
        let app = router(self.clone(), generation);
        i.server = Some(tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        }));
        Ok(())
    }
    pub async fn enable(&self) -> Result<(), String> {
        self.enable_preferred("127.0.0.1:9420", true).await
    }
    async fn enable_preferred(&self, preferred: &str, external_access: bool) -> Result<(), String> {
        let generation = self.lock_inner().generation;
        let _start = self.start_lock.lock().await;
        {
            let i = self.lock_inner();
            if i.generation != generation { return Err("MCP 启动已取消".into()); }
            if i.server.is_some() { return Ok(()); }
        }
        let result = async {
            let listener = match tokio::net::TcpListener::bind(preferred).await {
                Ok(listener) => listener,
                Err(_) => tokio::net::TcpListener::bind("127.0.0.1:0")
                    .await
                    .map_err(|e| format!("MCP 启动失败：无法绑定本机回环端口 ({e})"))?,
            };
            self.install_listener(listener, generation, external_access)
        }.await;
        if let Err(error) = &result {
            let mut i = self.lock_inner();
            if i.generation == generation { i.startup_error = Some(error.clone()); }
        }
        result
    }
    #[cfg(test)]
    async fn enable_at(&self, address: &str, external_access: bool) -> Result<(), String> {
        // 在排队前绑定请求代次，停止服务可取消已排队的启动。
        let generation = self.lock_inner().generation;
        let _start = self.start_lock.lock().await;
        {
            let i = self.lock_inner();
            if i.generation != generation { return Err("MCP 启动已取消".into()); }
            if i.server.is_some() { return Ok(()); }
        }
        let result = async {
            let listener = tokio::net::TcpListener::bind(address)
                .await.map_err(|_| "MCP 启动失败：本机端口不可用，请检查其他 zGIS 实例或端口占用".to_string())?;
            self.install_listener(listener, generation, external_access)
        }.await;
        if let Err(error) = &result {
            let mut i = self.lock_inner();
            if i.generation == generation { i.startup_error = Some(error.clone()); }
        }
        result
    }
    pub fn set_mode(&self, mode: McpMode) {
        self.lock_inner().mode = mode;
    }
    pub fn access(&self) -> Result<(String, String), String> {
        let i = self.lock_inner();
        Ok((
            i.endpoint.clone().ok_or("MCP未启动")?,
            i.token.clone().ok_or("MCP未启动")?,
        ))
    }
    pub fn shutdown(&self) {
        let _ = self.stop_listener();
    }
    pub async fn disable(&self) {
        let server = self.stop_listener();
        let _start = self.start_lock.lock().await;
        if let Some(server) = server {
            // abort 只请求取消；等待任务退出后才允许同端口重新启动。
            let _ = server.await;
        }
    }
    fn stop_listener(&self) -> Option<JoinHandle<()>> {
        let mut i = self.lock_inner();
        crate::analysis_runtime::global().cancel_owner(&self.owner(i.generation));
        i.generation += 1;
        let server = i.server.take();
        if let Some(h) = &server {
            h.abort();
        }
        i.endpoint = None;
        i.port = None;
        i.token = None;
        let conn_file = i.connection_file.take();
        let results = std::mem::take(&mut i.results);
        // Accepted publications survive transport restarts until the desktop acknowledges them.
        i.startup_error = None;
        drop(i);
        drop(results);
        if let Some(path) = conn_file {
            mcp_v2::remove_connection_file_if_owned(&path, &self.instance_id);
        }
        server
    }
    fn status(&self) -> McpStatus {
        let i = self.lock_inner();
        McpStatus {
            enabled: i.server.is_some(),
            mode: i.mode,
            endpoint: i.endpoint.clone(),
            port: i.port,
            token: i.token.clone(),
            startup_error: i.startup_error.clone(),
            headers_helper: None,
            bridge_path: crate::mcp_onboarding::OnboardingEnv::from_system()
                .ok()
                .map(|env| env.bridge_binary_path().to_string_lossy().into_owned()),
            connection_file: i
                .connection_file
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .or_else(|| {
                    mcp_v2::default_connection_file()
                        .map(|p| p.to_string_lossy().into_owned())
                }),
            workspace_revision: i.workspace_revision,
        }
    }
    fn client_status(&self, app: &tauri::AppHandle) -> McpStatus {
        let mut status = self.status();
        status.headers_helper = app.path().resource_dir().ok().map(|dir| {
            #[cfg(target_os = "macos")]
            { macos_headers_helper(&dir.join("mcp-headers-macos.sh")) }
            #[cfg(not(target_os = "macos"))]
            format!("pwsh -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \"{}\"", dir.join("mcp-headers.ps1").display())
        });
        status
    }
    fn log(&self, name: &str, ok: bool) {
        let safe_name = if definition_catalog().iter().any(|d| d["name"] == name)
            || mcp_v2::adaptive_definitions().iter().any(|d| d["name"] == name)
            || ["http_host_check", "http_auth_check", "http_origin_check", "notifications/cancelled"].contains(&name)
        {
            name
        } else {
            "unknown_tool"
        };
        let mut i = self.lock_inner();
        i.audit.push_back(json!({"tool":safe_name,"risk":match name {"publish_result"=>"local_layer_add","release_result"=>"transient_cache_release","zgis_call"|"zgis_jobs"=>"delegated_mcp_action",_=>"read_only"},"affectedDomain":if name=="release_result"{"analysis_cache"}else{"gis"},"status":if ok{"ok"}else{"error"},"summary":if ok{"完成"}else{"拒绝或执行失败"}}));
        while i.audit.len() > 200 {
            i.audit.pop_front();
        }
    }
}
#[tauri::command]
pub fn gis_mcp_status(app: tauri::AppHandle, state: tauri::State<'_, GisMcp>) -> McpStatus {
    state.client_status(&app)
}
#[tauri::command]
pub fn gis_mcp_set_mode(
    mode: McpMode,
    app: tauri::AppHandle,
    state: tauri::State<'_, GisMcp>,
) -> McpStatus {
    state.set_mode(mode);
    state.client_status(&app)
}
#[tauri::command]
pub async fn gis_mcp_set_enabled(
    enabled: bool,
    app: tauri::AppHandle,
    state: tauri::State<'_, GisMcp>,
) -> Result<McpStatus, String> {
    if !enabled {
        state.disable().await;
        if let Some(info) = app.try_state::<crate::codex_agent::CodexAgent>().and_then(|agent| agent.shutdown()) {
            let _ = app.emit("zgis-agent-exit", info);
        }
        return Ok(state.client_status(&app));
    }
    state.enable().await?;
    Ok(state.client_status(&app))
}
#[tauri::command]
pub async fn gis_workspace_sync(
    layers: Vec<Value>,
    active_layer_id: Option<String>,
    incremental: Option<bool>,
    removed_layer_ids: Option<Vec<String>>,
    rejected: Option<String>,
    state: tauri::State<'_, GisMcp>,
) -> Result<(), String> {
    let m = state.inner().clone();
    let order = m.sync_lock.clone().lock_owned().await;
    tauri::async_runtime::spawn_blocking(move || {
        let _order = order;
        if let Some(reason) = rejected {
            return reject_workspace_sync(&m, &reason);
        }
        sync_workspace(&m, layers, active_layer_id, incremental.unwrap_or(false), removed_layer_ids.unwrap_or_default())
    })
        .await.map_err(|_| "工作区同步失败".to_owned())?
}
fn reject_workspace_sync(m: &GisMcp, reason: &str) -> Result<(), String> {
    let message = match reason {
        "size" => "同步图层总大小超过100MB",
        "count" => "工作区超过100图层或100000要素",
        _ => "工作区同步失败",
    }.to_owned();
    // 提前拒绝仍需失效旧快照，不能让后续 MCP 分析误用旧版本。
    m.lock_inner().sync_error = Some(message.clone());
    Err(message)
}
fn sync_workspace(m: &GisMcp, layers: Vec<Value>, active: Option<String>, incremental: bool, removed: Vec<String>) -> Result<(), String> {
    let result: Result<(), String> = (|| {
        if layers.len() > 100 || removed.len() > 100 { return Err("最多同步100图层".into()); }
        super::bounded_json_size(&layers, 100 * 1024 * 1024).map_err(|_| "同步图层总大小超过100MB")?;
        let mut ids = std::collections::HashSet::new();
        let mut count = 0;
        for l in &layers {
            let id = l["id"].as_str().ok_or("无效图层id")?;
            if !ids.insert(id) || removed.iter().any(|x| x == id) { return Err("同步图层标识重复或同时删除".into()); }
            if !l["name"].is_string() { return Err("无效图层名称".into()); }
            let fs = l["features"].as_array().ok_or("缺少features")?;
            count += fs.len();
            for f in fs {
                if f["type"] != "Feature" { return Err("无效要素".into()); }
                super::vector_files::validate_geometry(&f["geometry"])?;
            }
        }
        if count > 100_000 { return Err("最多同步100000要素".into()); }
        let updates = layers.into_iter().map(LayerSnapshot::from_value).collect::<Result<Vec<_>, _>>()?;
        let mut i = m.lock_inner();
        let mut next = if incremental { i.layers.clone() } else { Vec::new() };
        next.retain(|l| !removed.contains(&l.id));
        for layer in updates {
            if let Some(index) = next.iter().position(|l| l.id == layer.id) { next[index] = layer; }
            else { next.push(layer); }
        }
        if next.len() > 100 || next.iter().map(|l| l.features.len()).sum::<usize>() > 100_000 { return Err("工作区超过100图层或100000要素".into()); }
        if next.iter().map(|l| l.bytes).sum::<usize>().saturating_add(next.len().saturating_sub(1)+2) > 100*1024*1024 { return Err("同步图层总大小超过100MB".into()); }
        let old = std::mem::replace(&mut i.layers, next);
        i.active = active;
        i.sync_error = None;
        i.workspace_revision = i.workspace_revision.saturating_add(1);
        drop(i); drop(old);
        Ok(())
    })();
    if let Err(error) = &result { m.lock_inner().sync_error = Some(error.clone()); }
    result
}
#[tauri::command]
pub fn gis_results_drain(state: tauri::State<'_, GisMcp>) -> Vec<Value> {
    pending_publications(&state)
}
fn pending_publications(state: &GisMcp) -> Vec<Value> {
    let pending = state.lock_inner().queue.clone();
    pending.into_iter().map(|p| json!({"id":p.id,"name":p.name,"features":p.features.as_ref()})).collect()
}
#[tauri::command]
pub fn gis_results_ack(state: tauri::State<'_, GisMcp>, result_ids: Vec<String>) -> Result<(), String> {
    acknowledge_publications(&state, &result_ids)
}
fn acknowledge_publications(state: &GisMcp, ids: &[String]) -> Result<(), String> {
    if ids.len() > 20 || ids.iter().any(|id| id.len() > 100) { return Err("发布确认参数超过上限".into()); }
    let mut inner = state.lock_inner();
    let mut removed = Vec::new();
    let mut index = 0;
    while index < inner.queue.len() {
        if ids.contains(&inner.queue[index].id) {
            let item = inner.queue.remove(index);
            inner.queue_bytes = inner.queue_bytes.saturating_sub(item.bytes);
            removed.push(item);
        } else { index += 1; }
    }
    drop(inner);
    drop(removed);
    Ok(())
}
#[tauri::command]
pub fn gis_mcp_audit(state: tauri::State<'_, GisMcp>) -> Vec<Value> {
    state.lock_inner().audit.iter().cloned().collect()
}
#[derive(Clone)]
struct HttpState {
    mcp: GisMcp,
    limit: Arc<Semaphore>,
    generation: u64,
}
struct LayerSnapshot {
    id: String,
    name: String,
    features: Arc<Vec<Value>>,
    version: String,
    fields: std::collections::BTreeSet<String>,
    bytes: usize,
}
impl LayerSnapshot {
    fn from_value(mut value: Value) -> Result<Arc<Self>, String> {
        let id = value["id"].as_str().ok_or("无效图层id")?.to_owned();
        let name = value["name"].as_str().ok_or("无效图层名称")?.to_owned();
        let Some(Value::Array(features)) = value.as_object_mut().and_then(|o| o.remove("features")) else {
            return Err("缺少features".into());
        };
        const MAX_LAYER_BYTES: usize = 100 * 1024 * 1024;
        let envelope = super::bounded_json_size(
            &json!({"id": &id, "name": &name, "features": []}),
            MAX_LAYER_BYTES,
        )
        .map_err(|_| "同步图层总大小超过100MB")?;
        // 单次流式遍历同时完成体积预算与 SHA-256 指纹计算，避免大层二次序列化。
        let feature_budget = MAX_LAYER_BYTES.saturating_sub(envelope.saturating_sub(2));
        let (feature_bytes, version) = bounded_features_fingerprint(&features, feature_budget)
            .map_err(|_| "同步图层总大小超过100MB")?;
        let bytes = envelope.saturating_sub(2) + feature_bytes;
        let fields = features.iter().filter_map(|f| f["properties"].as_object())
            .flat_map(|p| p.keys().cloned()).collect();
        Ok(Arc::new(Self { id, name, features: Arc::new(features), version, fields, bytes }))
    }
    #[cfg(test)]
    fn value(&self) -> Value {
        json!({"id":self.id,"name":self.name,"features":self.features.as_ref()})
    }
}
#[derive(Clone, Debug, PartialEq)]
struct Publication {
    id: String,
    name: String,
    features: Arc<Vec<Value>>,
    bytes: usize,
}
#[cfg(any(target_os = "macos", test))]
fn macos_headers_helper(path: &std::path::Path) -> String {
    // 命令供外部客户端执行；单引号保护空格、$、反引号和其他 shell 元字符。
    let quoted = path.to_string_lossy().replace('\'', "'\"'\"'");
    format!("/bin/sh '{quoted}'")
}
#[cfg(test)]
mod macos_helper_tests {
    #[test]
    fn helper_path_is_quoted_without_shell_expansion() {
        let command = super::macos_headers_helper(std::path::Path::new("/Applications/zGIS user's $(touch test) `id`/helper.sh"));
        assert_eq!(command, "/bin/sh '/Applications/zGIS user'\"'\"'s $(touch test) `id`/helper.sh'");
    }
}
fn router(mcp: GisMcp, generation: u64) -> Router {
    Router::new()
        .route("/mcp", post(handle))
        .route("/mcp/health", get(health))
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024))
        .with_state(HttpState {
            mcp,
            // Transport/control capacity is independent of the two global computation slots.
            limit: Arc::new(Semaphore::new(8)),
            generation,
        })
}
async fn health(
    State(s): State<HttpState>,
    headers: HeaderMap,
) -> Result<(StatusCode, Json<Value>), StatusCode> {
    let (endpoint, generation, mode, rev) = {
        let i = s.mcp.lock_inner();
        if i.generation != s.generation {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        (
            i.endpoint.clone().ok_or(StatusCode::SERVICE_UNAVAILABLE)?,
            i.generation,
            i.mode,
            i.workspace_revision,
        )
    };
    let host = endpoint
        .trim_end_matches("/mcp")
        .trim_start_matches("http://");
    if headers.get("host").and_then(|h| h.to_str().ok()) != Some(host) {
        return Err(StatusCode::FORBIDDEN);
    }
    let (active_jobs, queued_jobs, capacity) = crate::analysis_runtime::global().status_snapshot();
    Ok((
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "instanceId": s.mcp.instance_id.as_ref(),
            "generation": generation,
            "mode": mode.as_str(),
            "workspaceRevision": rev,
            "activeJobs": active_jobs,
            "queuedJobs": queued_jobs,
            "capacity": capacity,
            "protocolVersion": mcp_v2::PROTOCOL_VERSION,
        })),
    ))
}
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

async fn handle(
    State(s): State<HttpState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<Value>), StatusCode> {
    let (endpoint, token, generation, server_mode) = {
        let i = s.mcp.lock_inner();
        // 已建立的 HTTP keepalive 属于旧服务，不能继承重启后的会话授权。
        if i.generation != s.generation { return Err(StatusCode::SERVICE_UNAVAILABLE); }
        (
            i.endpoint.clone().ok_or(StatusCode::SERVICE_UNAVAILABLE)?,
            i.token.clone().ok_or(StatusCode::SERVICE_UNAVAILABLE)?,
            i.generation,
            i.mode,
        )
    };
    let session_id = mcp_v2::sanitize_session_id(
        headers.get("x-zgis-session-id").and_then(|h| h.to_str().ok()),
    );
    let effective_mode = McpMode::from_header(
        headers.get("x-zgis-mcp-mode").and_then(|h| h.to_str().ok()),
    )
    .unwrap_or(server_mode);
    let base = endpoint.trim_end_matches("/mcp");
    let host = base.trim_start_matches("http://");
    if headers.get("host").and_then(|h| h.to_str().ok()) != Some(host) {
        s.mcp.log("http_host_check", false);
        return Err(StatusCode::FORBIDDEN);
    }
    let expected_auth = format!("Bearer {token}");
    let provided_auth = headers.get("authorization").and_then(|h| h.to_str().ok());
    if !provided_auth.is_some_and(|actual| ct_eq(actual.as_bytes(), expected_auth.as_bytes())) {
        s.mcp.log("http_auth_check", false);
        return Err(StatusCode::UNAUTHORIZED);
    }
    if let Some(origin) = headers.get("origin") {
        if origin.to_str().ok() != Some(base) {
            s.mcp.log("http_origin_check", false);
            return Err(StatusCode::FORBIDDEN);
        }
    }
    let req: Value = serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    if req["jsonrpc"] != "2.0" || !req.is_object() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let id = req.get("id").cloned();
    let method = req["method"].as_str().ok_or(StatusCode::BAD_REQUEST)?;
    if id.is_none() {
        if method == "notifications/cancelled" {
            let target = request_job_id(&req["params"]["requestId"]).ok_or(StatusCode::BAD_REQUEST)?;
            crate::analysis_runtime::global().cancel(&s.mcp.owner(generation), &target);
            s.mcp.log(method, true);
        }
        if method.starts_with("notifications/") {
            return Ok((StatusCode::ACCEPTED, Json(Value::Null)));
        }
        return Err(StatusCode::BAD_REQUEST);
    }
    let id = id.unwrap();
    let job_id = request_job_id(&id).ok_or(StatusCode::BAD_REQUEST)?;
    let result = match method {
        "initialize" => Ok(
            json!({
                "protocolVersion": mcp_v2::PROTOCOL_VERSION,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "zgis", "version": env!("CARGO_PKG_VERSION")},
                "instructions": "zGIS MCP v2：默认启用 Adaptive 精简模式（8 核心工具）。建议先调 zgis_context 获取工作区版本与图层摘要，再按需用 zgis_discover_tools（支持中英文与 GIS 同义词）检索工具并通过 zgis_call 执行。所有工作几何为 WGS84，分析与读取默认不吐全量原始坐标（需查看时调 zgis_read）。本 MCP 不执行任意脚本、不覆盖源文件、不直连数据库；分析结果通过 publish_result 或 zgis_jobs 发布为独立未保存图层。"
            }),
        ),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({
            "tools": match effective_mode {
                McpMode::Adaptive => mcp_v2::adaptive_definitions().to_vec(),
                McpMode::Full => definitions(),
            }
        })),
        "tools/call" => {
            let params = &req["params"];
            let name = params["name"]
                .as_str()
                .ok_or(StatusCode::BAD_REQUEST)?
                .to_string();
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            let permit = s
                .limit
                .clone()
                .try_acquire_owned()
                .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
            let m = s.mcp.clone();
            let n = name.clone();
            let call_args = args.clone();
            let call_session = session_id.clone();
            let heavy = is_heavy_tool(&name, &args);
            let owner = m.owner(generation);
            let runtime_owner = owner.clone();
            let runtime_job_id = job_id.clone();
            let mut cancellation = CancelHttpJob { owner, id: job_id, armed: heavy };
            let r = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                if heavy {
                    let job = crate::analysis_runtime::global().start_queued(
                        &runtime_owner,
                        &runtime_job_id,
                        8,
                        Duration::from_secs(15),
                    )?;
                    job.run(|| call_expected_session(&m, &n, &call_args, generation, &call_session))
                } else {
                    call_expected_session(&m, &n, &call_args, generation, &call_session)
                }
            })
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            cancellation.armed = false;
            s.mcp.log(&name, r.is_ok());
            Ok(match r {
                Ok(v) => {
                    let summary_text = mcp_v2::compact_text_summary(&name, &v);
                    json!({"content":[{"type":"text","text":summary_text}],"structuredContent":v,"isError":false})
                }
                Err(e) => {
                    let code = classify_error_code(&e);
                    let hint_tool = if name == "zgis_call" {
                        args["tool"].as_str().unwrap_or("zgis_call")
                    } else {
                        name.as_str()
                    };
                    let hint_args = if name == "zgis_call" {
                        args.get("arguments").unwrap_or(&args)
                    } else {
                        &args
                    };
                    s.mcp
                        .lock_inner()
                        .hints
                        .record(&session_id, hint_tool, code, hint_args, &e);
                    json!({"content":[{"type":"text","text":e}],"structuredContent":{"error":{"code":code,"message":e}},"isError":true})
                },
            })
        }
        _ => Err("未知JSON-RPC方法".to_string()),
    };
    if s.mcp.lock_inner().generation != generation { return Err(StatusCode::SERVICE_UNAVAILABLE); }
    Ok((
        StatusCode::OK,
        Json(match result {
            Ok(v) => json!({"jsonrpc":"2.0","id":id,"result":v}),
            Err(e) => json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":e}}),
        }),
    ))
}
fn request_job_id(id: &Value) -> Option<String> {
    if !(id.is_string() || id.is_number()) { return None; }
    let id = id.to_string();
    (id.len() <= 200).then_some(id)
}
fn is_heavy_tool(name: &str, args: &Value) -> bool {
    match name {
        "zgis_context"
        | "zgis_discover_tools"
        | "zgis_read"
        | "list_layers"
        | "describe_layer"
        | "read_features"
        | "read_result"
        | "list_results"
        | "release_result"
        | "inspect_excel_sheets"
        | "inspect_gdb_layers"
        | "plan_split_by_attribute" => false,
        "zgis_batch" => args["dryRun"].as_bool() != Some(true),
        "zgis_jobs" => args["action"].as_str() == Some("publish"),
        "zgis_call" => args["tool"]
            .as_str()
            .is_none_or(|inner| is_heavy_tool(inner, args.get("arguments").unwrap_or(&Value::Null))),
        _ => true,
    }
}
fn classify_error_code(e: &str) -> &'static str {
    if e.starts_with("BATCH_STEP_FAILED:") {
        "BATCH_STEP_FAILED"
    } else if e.starts_with("REVISION_CONFLICT:") {
        "REVISION_CONFLICT"
    } else if e.starts_with("IDEMPOTENCY_CONFLICT:") {
        "IDEMPOTENCY_CONFLICT"
    } else if e.starts_with("RESULT_ITEM_TOO_LARGE:") {
        "RESULT_ITEM_TOO_LARGE"
    } else if e.starts_with("RESULT_CACHE_FULL:") {
        "RESULT_CACHE_FULL"
    } else if e.starts_with("ANALYSIS_CANCELLED:") {
        "ANALYSIS_CANCELLED"
    } else if e.starts_with("ANALYSIS_TIMEOUT:") {
        "ANALYSIS_TIMEOUT"
    } else if e.starts_with("ANALYSIS_BUSY:") {
        "ANALYSIS_BUSY"
    } else if e.starts_with("ANALYSIS_DUPLICATE:") {
        "ANALYSIS_DUPLICATE"
    } else {
        "TOOL_ERROR"
    }
}
struct CancelHttpJob { owner: String, id: String, armed: bool }
impl Drop for CancelHttpJob {
    fn drop(&mut self) {
        if self.armed { crate::analysis_runtime::global().cancel(&self.owner, &self.id); }
    }
}
fn def(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({"name":name,"description":description,"inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false},"annotations":{"readOnlyHint":!matches!(name,"publish_result"|"release_result"),"destructiveHint":name=="release_result","idempotentHint":true,"openWorldHint":!matches!(name,"list_layers"|"describe_layer"|"read_features"|"read_result"|"publish_result"|"list_results"|"release_result")}})
}
#[tauri::command]
pub fn gis_mcp_tool_catalog() -> Vec<Value> {
    definitions()
}

pub fn definitions() -> Vec<Value> {
    definition_catalog().to_vec()
}
fn definition_catalog() -> &'static [Value] {
    static CATALOG: OnceLock<Vec<Value>> = OnceLock::new();
    CATALOG.get_or_init(build_definitions)
}
fn build_definitions() -> Vec<Value> {
    let mut d = vec![
        def("list_layers", "列举当前zGIS图层快照", json!({}), &[]),
        def(
            "describe_layer",
            "查看图层字段、要素数与快照版本",
            json!({"layerId":{"type":"string"}}),
            &["layerId"],
        ),
        def(
            "read_features",
            "分页读取当前图层（最多100条）；properties选择属性字段，includeGeometry=false省略几何；按nextOffset推进，超大单条明确报错",
            page_schema("layerId"),
            &["layerId"],
        ),
        def(
            "load_vector_file",
            "读取外部矢量或表格文件（GeoJSON/CSV/SHP/ZIP/XLSX/GPKG/GDB）并缓存；支持通用 EPSG 与纯属性表；默认仅返回摘要不吐全量坐标",
            json!({
                "path":{"type":"string"},
                "crs":{"type":"string","minLength":1,"maxLength":128},
                "sheet":{"type":"string","minLength":1},
                "geometryMode":{"type":"string","enum":["auto","wkt","xy","none"]},
                "layer":{"type":"string","minLength":1},
                "limit":{"type":"integer","minimum":1,"maximum":100000},
                "fields":{"type":"array","maxItems":128,"items":{"type":"string","minLength":1}},
                "bounds":{"type":"array","minItems":4,"maxItems":4,"items":{"type":"number"}},
                "allowApproximateDatum":{"type":"boolean"},
                "wktField":{"type":"string"},
                "xField":{"type":"string"},
                "yField":{"type":"string"},
                "sampleLimit":{"type":"integer","minimum":0,"maximum":100}
            }),
            &["path"],
        ),
        def(
            "read_result",
            "分页读取分析缓存、质量问题或统计表格（最多100条）；要素可选择properties及includeGeometry；按nextOffset推进，超大单条明确报错",
            page_schema("resultId"),
            &["resultId"],
        ),
        def(
            "publish_result",
            "将结果作为独立新图层加入zGIS，不修改源图层，不写文件",
            json!({"resultId":{"type":"string"},"name":{"type":"string","minLength":1,"maxLength":100},"ifRevision":{"type":"integer","minimum":0},"idempotencyKey":{"type":"string","minLength":1,"maxLength":128}}),
            &["resultId", "name"],
        ),
    ];
    d.push(def("list_results", "列举未过期分析缓存、剩余预算及到期秒数；不读取源文件、不占用新缓存", json!({}), &[]));
    d.push(def("release_result", "仅释放指定resultId的临时分析缓存；不可撤销，后续引用失效；不删除已发布图层或待导入副本，重复释放安全", json!({"resultId":{"type":"string","minLength":1,"maxLength":100}}), &["resultId"]));
    d.push(def(
        "inspect_excel_sheets",
        "只读预览 Excel 表格（.xlsx/.xls/.ods）的工作表列表、列名、前 5 行样本及自动识别的坐标列",
        json!({"path":{"type":"string","minLength":1},"sheet":{"type":"string","minLength":1}}),
        &["path"],
    ));
    d.push(def(
        "inspect_gdb_layers",
        "只读探测 File Geodatabase（.gdb/.gdb.zip）或 GeoPackage（.gpkg）内的图层目录、几何类型、字段与范围",
        json!({"path":{"type":"string","minLength":1}}),
        &["path"],
    ));
    d.push(def(
        "reproject",
        "使用随包 PROJ 9.8.1 对图层或结果执行通用 EPSG/WKT 坐标重投影（保留 Z 高程）",
        json!({
            "source":{"oneOf":[
                {"type":"object","properties":{"layerId":{"type":"string","minLength":1}},"required":["layerId"],"additionalProperties":false},
                {"type":"object","properties":{"resultId":{"type":"string","minLength":1}},"required":["resultId"],"additionalProperties":false}
            ]},
            "fromCrs":{"type":"string","minLength":1,"maxLength":2048},
            "toCrs":{"type":"string","minLength":1,"maxLength":2048},
            "sampleLimit":{"type":"integer","minimum":0,"maximum":100}
        }),
        &["source", "toCrs"],
    ));
    d.push(def(
        "plan_split_by_attribute",
        "只读预检按属性拆分批量导出计划，返回安全消毒后的文件名清单、分组数与冲突检查结果，不写磁盘",
        json!({
            "source":{"oneOf":[
                {"type":"object","properties":{"layerId":{"type":"string","minLength":1}},"required":["layerId"],"additionalProperties":false},
                {"type":"object","properties":{"resultId":{"type":"string","minLength":1}},"required":["resultId"],"additionalProperties":false}
            ]},
            "field":{"type":"string","minLength":1,"maxLength":256},
            "outputDir":{"type":"string","minLength":1},
            "format":{"type":"string","enum":["geojson","csv_wkt","csv_xy","shp_zip"]},
            "prefix":{"type":"string","maxLength":64}
        }),
        &["source", "field", "outputDir"],
    ));
    let mut spatial = analysis_definitions();
    for tool in &mut spatial {
        tool["annotations"]["openWorldHint"] = json!(true);
        for name in ["source", "target"] {
            if let Some(variants) = tool["inputSchema"]["properties"][name]["oneOf"].as_array_mut()
            {
                variants.push(json!({"type":"object","properties":{"resultId":{"type":"string","minLength":1}},"required":["resultId"],"additionalProperties":false}));
            }
        }
    }
    d.extend(spatial);
    d
}
// 来源引用属于 MCP 宿主；核心目录仅定义纯分析参数。
fn analysis_definitions() -> Vec<Value> {
    let reference = json!({"oneOf":[{"type":"object","properties":{"layerId":{"type":"string","minLength":1}},"required":["layerId"],"additionalProperties":false},{"type":"object","properties":{"path":{"type":"string","minLength":1},"crs":{"type":"string","enum":["EPSG:4326","EPSG:4490","EPSG:3857"]},"wktField":{"type":"string","minLength":1},"xField":{"type":"string","minLength":1},"yField":{"type":"string","minLength":1}},"required":["path"],"additionalProperties":false}]});
    spatial_core::registry::ANALYSES.iter().map(|spec| {
        let mut schema=spec.parameter_schema();
        schema["properties"]["source"]=reference.clone();
        let mut required=vec![json!("source")];
        if spec.target != spatial_core::registry::TargetRequirement::None {
            schema["properties"]["target"]=reference.clone();
            if spec.target == spatial_core::registry::TargetRequirement::Required {required.push(json!("target"));}
        }
        required.extend(schema["required"].as_array().unwrap().iter().cloned());
        schema["required"]=json!(required);
        json!({"name":spec.id(),"description":spec.description,"inputSchema":schema,"annotations":{"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false}})
    }).collect()
}

fn page_schema(id: &str) -> Value {
    let mut schema = json!({"offset":{"type":"integer","minimum":0},"limit":{"type":"integer","minimum":1,"maximum":100},"properties":{"type":"array","maxItems":100,"items":{"type":"string","minLength":1,"maxLength":256}},"includeGeometry":{"type":"boolean"}});
    schema[id] = json!({"type":"string","minLength":1});
    schema
}
fn validate(value: &Value, schema: &Value) -> Result<(), String> {
    match schema["type"].as_str() {
        Some("object") => {
            let obj = value.as_object().ok_or("参数必须是object")?;
            let props = schema["properties"].as_object();
            if schema["additionalProperties"] == false {
                for k in obj.keys() {
                    if !props.is_some_and(|p| p.contains_key(k)) {
                        return Err(format!("未知参数: {k}"));
                    }
                }
            }
            if let Some(required) = schema["required"].as_array() {
                for k in required {
                    if !obj.contains_key(k.as_str().ok_or("无效schema")?) {
                        return Err(format!("缺少参数: {k}"));
                    }
                }
            }
            if let Some(props) = props {
                for (k, v) in obj {
                    if let Some(sc) = props.get(k) {
                        validate(v, sc)?
                    }
                }
            }
        }
        Some("string") => {
            let v = value.as_str().ok_or("参数必须是string")?;
            if schema["minLength"]
                .as_u64()
                .is_some_and(|n| v.chars().count() < (n as usize))
                || schema["maxLength"]
                    .as_u64()
                    .is_some_and(|n| v.chars().count() > (n as usize))
            {
                return Err("字符串长度不符合要求".into());
            }
        }
        Some("integer") => {
            if value.as_u64().is_none() {
                return Err("参数必须是非负integer".into());
            }
        }
        Some("number") => {
            if value.as_f64().is_none() {
                return Err("参数必须是number".into());
            }
        }
        Some("boolean") => {
            if !value.is_boolean() {
                return Err("参数必须是boolean".into());
            }
        }
        Some("array") => {
            let a = value.as_array().ok_or("参数必须是array")?;
            if schema["minItems"]
                .as_u64()
                .is_some_and(|n| a.len() < (n as usize))
                || schema["maxItems"]
                    .as_u64()
                    .is_some_and(|n| a.len() > (n as usize))
            {
                return Err("数组长度不符合要求".into());
            }
            for v in a {
                validate(v, &schema["items"])?
            }
        }
        _ => {}
    }
    if let Some(e) = schema["enum"].as_array() {
        if !e.contains(value) {
            return Err("参数不在允许值中".into());
        }
    }
    if let Some(n) = value.as_f64() {
        if schema["exclusiveMinimum"].as_f64().is_some_and(|m| n <= m)
            || schema["minimum"].as_f64().is_some_and(|m| n < m)
            || schema["maximum"].as_f64().is_some_and(|m| n > m)
        {
            return Err("参数超出范围".into());
        }
    }
    if let Some(one) = schema["oneOf"].as_array() {
        if one.iter().filter(|s| validate(value, s).is_ok()).count() != 1 {
            return Err("参数必须匹配一种来源".into());
        }
    }
    Ok(())
}
fn bounded_features_fingerprint(features: &[Value], limit: usize) -> Result<(usize, String), String> {
    use sha2::{Digest, Sha256};
    struct BoundedHashWriter {
        hash: Sha256,
        bytes: usize,
        limit: usize,
    }
    impl std::io::Write for BoundedHashWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > self.limit.saturating_sub(self.bytes) {
                return Err(std::io::Error::other("budget exceeded"));
            }
            self.bytes += bytes.len();
            self.hash.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }
    let mut writer = BoundedHashWriter {
        hash: Sha256::new(),
        bytes: 0,
        limit,
    };
    serde_json::to_writer(&mut writer, features).map_err(|_| "同步图层总大小超过100MB".to_string())?;
    Ok((writer.bytes, format!("{:x}", writer.hash.finalize())))
}

#[cfg(test)]
fn fingerprint(l: &Value) -> String {
    use sha2::{Digest, Sha256};
    struct HashWriter(Sha256);
    impl std::io::Write for HashWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }
    // 流式序列化进摘要，避免每次查询临时复制整层 JSON 字符串。
    let mut writer = HashWriter(Sha256::new());
    serde_json::to_writer(&mut writer, &l["features"]).expect("JSON value serialization is infallible");
    format!("{:x}", writer.0.finalize())
}
fn current_inner(m: &GisMcp, generation: u64) -> Result<std::sync::MutexGuard<'_, Inner>, String> {
    let inner = m.inner.lock().map_err(|_| "MCP状态不可用")?;
    if inner.generation != generation { return Err("会话授权已改变".into()); }
    Ok(inner)
}
type SourceSnapshot = (Arc<Vec<Value>>, Vec<(String, String)>);
#[cfg(test)]
fn source(m: &GisMcp, v: &Value, generation: u64) -> Result<SourceSnapshot, String> {
    source_for_session(m, v, generation, "default")
}
fn source_for_session(
    m: &GisMcp,
    v: &Value,
    generation: u64,
    session_id: &str,
) -> Result<SourceSnapshot, String> {
    let obj = v.as_object().ok_or("source必须为object")?;
    if let Some(id) = v["resultId"].as_str() {
        if obj.len() != 1 {
            return Err("resultId不接受其他参数".into());
        }
        let mut i = current_inner(m, generation)?;
        let snapshot = {
            let r = i
                .results
                .get(id)
                .filter(|r| r.session_id == session_id)
                .ok_or("缓存不存在或已过期")?;
            if !r.publishable || stale(&i, r) || r.created.elapsed() >= Duration::from_secs(1800) {
                return Err("缓存不是矢量结果或已过期，请重新分析".into());
            }
            (r.features.clone(), r.versions.clone())
        };
        if let Some(r) = i.results.get_mut(id) {
            r.last_accessed = Instant::now();
        }
        return Ok(snapshot);
    }
    if let Some(id) = v["layerId"].as_str() {
        if obj.len() != 1 {
            return Err("layerId来源不接受其他参数".into());
        }
        let i = current_inner(m, generation)?;
        if i.sync_error.is_some() { return Err("工作区同步失败，旧图层快照不可用于新分析".into()); }
        let l = i
            .layers
            .iter()
            .find(|l| l.id == id)
            .ok_or("图层不存在")?;
        Ok((
            l.features.clone(),
            vec![(id.into(), l.version.clone())],
        ))
    } else if let Some(path) = v["path"].as_str() {
        for k in obj.keys() {
            if !["path", "crs", "wktField", "xField", "yField"].contains(&k.as_str()) {
                return Err("未知文件来源参数".into());
            }
        }
        Ok((Arc::new(super::vector_files::load(path, v)?), vec![]))
    } else {
        Err("source需要layerId或path".into())
    }
}
fn prune_expired(m: &GisMcp) {
    let expired = {
        let mut inner = m.lock_inner();
        let ids: Vec<_> = inner
            .results
            .iter()
            .filter(|(_, r)| r.created.elapsed() >= Duration::from_secs(1800))
            .map(|(id, _)| id.clone())
            .collect();
        ids.into_iter()
            .filter_map(|id| inner.results.remove(&id))
            .collect::<Vec<_>>()
    };
    drop(expired);
}
const SESSION_MAX_RESULTS: usize = 20;
const SESSION_MAX_FEATURES: usize = 200_000;
const SESSION_MAX_BYTES: usize = 100 * 1024 * 1024;
const GLOBAL_MAX_RESULTS: usize = 64;
const GLOBAL_MAX_FEATURES: usize = 500_000;
const GLOBAL_MAX_BYTES: usize = 256 * 1024 * 1024;

fn evict_lru_for_capacity(
    results: &mut HashMap<String, Cached>,
    session_id: &str,
    need_features: usize,
    need_bytes: usize,
) -> Vec<Cached> {
    let mut evicted = Vec::new();
    let fits = |map: &HashMap<String, Cached>| -> bool {
        let s_count = map.values().filter(|r| r.session_id == session_id).count();
        let s_feat: usize = map
            .values()
            .filter(|r| r.session_id == session_id)
            .map(|r| r.features.len())
            .sum();
        let s_bytes: usize = map
            .values()
            .filter(|r| r.session_id == session_id)
            .map(|r| r.bytes)
            .sum();
        let g_count = map.len();
        let g_feat: usize = map.values().map(|r| r.features.len()).sum();
        let g_bytes: usize = map.values().map(|r| r.bytes).sum();
        s_count < SESSION_MAX_RESULTS
            && s_feat + need_features <= SESSION_MAX_FEATURES
            && s_bytes + need_bytes <= SESSION_MAX_BYTES
            && g_count < GLOBAL_MAX_RESULTS
            && g_feat + need_features <= GLOBAL_MAX_FEATURES
            && g_bytes + need_bytes <= GLOBAL_MAX_BYTES
    };
    while !fits(results) {
        let s_exceeded = {
            let s_count = results.values().filter(|r| r.session_id == session_id).count();
            let s_feat: usize = results
                .values()
                .filter(|r| r.session_id == session_id)
                .map(|r| r.features.len())
                .sum();
            let s_bytes: usize = results
                .values()
                .filter(|r| r.session_id == session_id)
                .map(|r| r.bytes)
                .sum();
            s_count >= SESSION_MAX_RESULTS
                || s_feat + need_features > SESSION_MAX_FEATURES
                || s_bytes + need_bytes > SESSION_MAX_BYTES
        };
        // 淘汰优先级：先已发布最久未用，再未 pin 最久未用；若会话超限先淘汰本会话，否则全局淘汰。
        let pick_victim = |same_session_only: bool| -> Option<String> {
            results
                .iter()
                .filter(|(_, r)| !r.pinned && (!same_session_only || r.session_id == session_id))
                .min_by_key(|(id, r)| (!r.published, r.last_accessed, (*id).clone()))
                .map(|(id, _)| id.clone())
        };
        let victim = pick_victim(s_exceeded).or_else(|| if s_exceeded { None } else { pick_victim(false) });
        let Some(victim_id) = victim else {
            break;
        };
        if let Some(removed) = results.remove(&victim_id) {
            evicted.push(removed);
        }
    }
    evicted
}

#[cfg(test)]
fn cache(
    m: &GisMcp,
    features: Vec<Value>,
    summary: Value,
    versions: Vec<(String, String)>,
    generation: u64,
    publishable: bool,
) -> Result<Value, String> {
    cache_for_session(m, features, summary, versions, generation, publishable, "default", 0)
}
#[allow(clippy::too_many_arguments)]
fn cache_for_session(
    m: &GisMcp,
    features: Vec<Value>,
    summary: Value,
    versions: Vec<(String, String)>,
    generation: u64,
    publishable: bool,
    session_id: &str,
    sample_limit: usize,
) -> Result<Value, String> {
    prune_expired(m);
    if features.len() > 100_000 {
        return Err("结果超过100000要素".into());
    }
    let feature_bytes = super::bounded_json_size(&features, SESSION_MAX_BYTES)
        .map_err(|_| "结果缓存超过100MB")?;
    let bytes = feature_bytes
        + super::bounded_json_size(&summary, SESSION_MAX_BYTES - feature_bytes)
            .map_err(|_| "结果缓存超过100MB")?;
    let id = uuid::Uuid::new_v4().to_string();
    let sample = bounded_sample_limited(&features, sample_limit);
    let result = json!({
        "resultId": id,
        "summary": compact_summary(&summary),
        "featureCount": features.len(),
        "sampleTruncated": sample.len() < features.len(),
        "sample": sample,
    });
    let evicted = {
        let mut i = m.lock_inner();
        if i.generation != generation {
            return Err("会话已停止或授权已撤销，请重新执行".into());
        }
        let evicted = evict_lru_for_capacity(&mut i.results, session_id, features.len(), bytes);
        let s_count = i.results.values().filter(|r| r.session_id == session_id).count();
        let s_feat: usize = i
            .results
            .values()
            .filter(|r| r.session_id == session_id)
            .map(|r| r.features.len())
            .sum();
        let s_bytes: usize = i
            .results
            .values()
            .filter(|r| r.session_id == session_id)
            .map(|r| r.bytes)
            .sum();
        let g_count = i.results.len();
        let g_feat: usize = i.results.values().map(|r| r.features.len()).sum();
        let g_bytes: usize = i.results.values().map(|r| r.bytes).sum();
        if s_count >= SESSION_MAX_RESULTS
            || s_feat + features.len() > SESSION_MAX_FEATURES
            || s_bytes + bytes > SESSION_MAX_BYTES
            || g_count >= GLOBAL_MAX_RESULTS
            || g_feat + features.len() > GLOBAL_MAX_FEATURES
            || g_bytes + bytes > GLOBAL_MAX_BYTES
        {
            return Err("RESULT_CACHE_FULL: 结果缓存已满且所有条目均被锁定保护，请释放不再需要的结果".into());
        }
        crate::analysis_runtime::commit_checkpoint()?;
        let now = Instant::now();
        i.results.insert(
            id,
            Cached {
                session_id: session_id.to_owned(),
                publishable,
                bytes,
                features: Arc::new(features),
                summary: Arc::new(summary),
                created: now,
                last_accessed: now,
                pinned: false,
                versions,
                published: false,
            },
        );
        evicted
    };
    drop(evicted);
    Ok(result)
}
#[cfg(test)]
fn call(m: &GisMcp, name: &str, args: &Value) -> Result<Value, String> {
    let generation = m.lock_inner().generation;
    call_expected_session(m, name, args, generation, "default")
}
#[cfg(test)]
fn call_expected(m: &GisMcp, name: &str, args: &Value, generation: u64) -> Result<Value, String> {
    call_expected_session(m, name, args, generation, "default")
}
fn check_if_revision(i: &Inner, args: &Value) -> Result<(), String> {
    if let Some(expected) = args["ifRevision"].as_u64() {
        if i.workspace_revision != expected {
            return Err(format!(
                "REVISION_CONFLICT: 预期工作区版本 {expected}，当前为 {}，请重新调用 zgis_context",
                i.workspace_revision
            ));
        }
    }
    Ok(())
}
fn call_expected_session(
    m: &GisMcp,
    name: &str,
    args: &Value,
    generation: u64,
    session_id: &str,
) -> Result<Value, String> {
    call_expected_with_sample(m, name, args, generation, session_id, 0)
}
fn call_expected_with_sample(
    m: &GisMcp,
    name: &str,
    args: &Value,
    generation: u64,
    session_id: &str,
    inherited_sample_limit: usize,
) -> Result<Value, String> {
    if m.lock_inner().generation != generation {
        return Err("会话授权已改变".into());
    }
    if let Some(adaptive) = mcp_v2::adaptive_definitions()
        .iter()
        .find(|d| d["name"] == name && matches!(name, "zgis_context" | "zgis_discover_tools" | "zgis_call" | "zgis_read" | "zgis_jobs" | "zgis_batch"))
    {
        validate(args, &adaptive["inputSchema"])?;
        prune_expired(m);
        return match name {
            "zgis_batch" => execute_zgis_batch(m, args, generation, session_id),
            "zgis_context" => {
                let budget = args["budgetBytes"]
                    .as_u64()
                    .map(|n| n as usize)
                    .unwrap_or(mcp_v2::DEFAULT_CONTEXT_BUDGET_BYTES);
                let query = args["query"].as_str().map(str::trim).filter(|q| !q.is_empty());
                let (active_jobs, queued_jobs, capacity) =
                    crate::analysis_runtime::global().status_snapshot();
                let (payload, suggested_names) = {
                    let i = current_inner(m, generation)?;
                    if query.is_none() && args["sinceRevision"].as_u64() == Some(i.workspace_revision) {
                        return Ok(json!({
                            "unchanged": true,
                            "workspaceRevision": i.workspace_revision,
                            "styleRevision": i.style_revision,
                            "activeLayerId": i.active,
                            "synchronized": i.sync_error.is_none(),
                        }));
                    }
                    let layers: Vec<Value> = i
                        .layers
                        .iter()
                        .map(|l| {
                            json!({
                                "id": l.id,
                                "name": l.name,
                                "featureCount": l.features.len(),
                                "fields": l.fields.iter().take(24).cloned().collect::<Vec<_>>(),
                                "version": l.version,
                            })
                        })
                        .collect();
                    let session_results = i
                        .results
                        .values()
                        .filter(|r| r.session_id == session_id)
                        .count();
                    let session_bytes: usize = i
                        .results
                        .values()
                        .filter(|r| r.session_id == session_id)
                        .map(|r| r.bytes)
                        .sum();
                    let mut body = json!({
                        "workspaceRevision": i.workspace_revision,
                        "styleRevision": i.style_revision,
                        "mode": i.mode.as_str(),
                        "activeLayerId": i.active,
                        "synchronized": i.sync_error.is_none(),
                        "syncError": i.sync_error,
                        "layerCount": i.layers.len(),
                        "layers": layers,
                        "cacheSummary": {
                            "results": session_results,
                            "remainingResults": SESSION_MAX_RESULTS.saturating_sub(session_results),
                            "usedBytes": session_bytes,
                            "remainingBytes": SESSION_MAX_BYTES.saturating_sub(session_bytes),
                        },
                        "runtimeStatus": {
                            "activeJobs": active_jobs,
                            "queuedJobs": queued_jobs,
                            "capacity": capacity,
                        }
                    });
                    let mut names = Vec::new();
                    if let Some(q) = query {
                        let discovered = mcp_v2::discover_tools(
                            &json!({"query": q, "limit": 5, "includeSchema": true}),
                            definition_catalog(),
                        );
                        if let Some(tools) = discovered["tools"].as_array() {
                            for item in tools {
                                if let Some(n) = item["name"].as_str() {
                                    names.push(n.to_owned());
                                }
                            }
                            body["suggestedTools"] = json!(tools);
                        }
                    }
                    let hints = i.hints.relevant(session_id, &names, 3);
                    if !hints.is_empty() {
                        body["recentHints"] = json!(hints);
                    }
                    (body, names)
                };
                let _ = suggested_names;
                Ok(mcp_v2::enforce_context_budget(payload, budget))
            }
            "zgis_discover_tools" => Ok(mcp_v2::discover_tools(args, definition_catalog())),
            "zgis_call" => {
                let target_tool = args["tool"].as_str().unwrap();
                if matches!(target_tool, "zgis_call" | "zgis_context" | "zgis_discover_tools" | "zgis_read" | "zgis_jobs") {
                    return Err("zgis_call 仅用于调用目录中的具体分析或管理工具，禁止嵌套调用自身".into());
                }
                let inner_args = args.get("arguments").cloned().unwrap_or_else(|| json!({}));
                let sample_limit = args["sampleLimit"].as_u64().unwrap_or(0) as usize;
                let idem_key = args["idempotencyKey"].as_str().map(str::to_owned);
                let args_hash = idem_key
                    .as_ref()
                    .map(|_| IdempotencyStore::hash_args(target_tool, &inner_args));
                {
                    let mut i = current_inner(m, generation)?;
                    check_if_revision(&i, args)?;
                    if let (Some(key), Some(hash)) = (&idem_key, &args_hash) {
                        if let Some(replayed) = i.idempotency.lookup(session_id, key, hash)? {
                            return Ok(replayed);
                        }
                    }
                }
                let response = call_expected_with_sample(
                    m,
                    target_tool,
                    &inner_args,
                    generation,
                    session_id,
                    sample_limit,
                )?;
                if let (Some(key), Some(hash)) = (idem_key, args_hash) {
                    if let Ok(mut i) = current_inner(m, generation) {
                        i.idempotency.insert(session_id, key, hash, response.clone());
                    }
                }
                Ok(response)
            }
            "zgis_read" => {
                let has_layer = args["layerId"].is_string();
                let has_result = args["resultId"].is_string();
                if has_layer == has_result {
                    return Err("zgis_read 必须二选一指定 layerId 或 resultId".into());
                }
                let mut forwarded = args.clone();
                if forwarded.get("includeGeometry").is_none() {
                    forwarded["includeGeometry"] = json!(false);
                }
                let target = if has_layer { "read_features" } else { "read_result" };
                call_expected_with_sample(m, target, &forwarded, generation, session_id, 0)
            }
            "zgis_jobs" => match args["action"].as_str().unwrap() {
                "list" => call_expected_with_sample(m, "list_results", &json!({}), generation, session_id, 0),
                "runtime_status" => {
                    let (active_jobs, queued_jobs, capacity) =
                        crate::analysis_runtime::global().status_snapshot();
                    let i = current_inner(m, generation)?;
                    Ok(json!({
                        "activeJobs": active_jobs,
                        "queuedJobs": queued_jobs,
                        "capacity": capacity,
                        "workspaceRevision": i.workspace_revision,
                        "mode": i.mode.as_str(),
                    }))
                }
                "publish" => {
                    let result_id = args["resultId"].as_str().ok_or("publish 需要 resultId")?;
                    let name = args["name"].as_str().ok_or("publish 需要 name")?;
                    let mut p = json!({"resultId": result_id, "name": name});
                    if let Some(rev) = args.get("ifRevision") {
                        p["ifRevision"] = rev.clone();
                    }
                    if let Some(key) = args.get("idempotencyKey") {
                        p["idempotencyKey"] = key.clone();
                    }
                    call_expected_with_sample(m, "publish_result", &p, generation, session_id, 0)
                }
                "release" => {
                    let result_id = args["resultId"].as_str().ok_or("release 需要 resultId")?;
                    call_expected_with_sample(
                        m,
                        "release_result",
                        &json!({"resultId": result_id}),
                        generation,
                        session_id,
                        0,
                    )
                }
                _ => Err("不支持的 zgis_jobs action".into()),
            },
            _ => unreachable!(),
        };
    }

    let d = definition_catalog()
        .iter()
        .find(|d| d["name"] == name)
        .ok_or("未知工具")?;
    validate(args, &d["inputSchema"])?;
    prune_expired(m);
    match name {
        "list_results" => {
            let i = current_inner(m, generation)?;
            let session_items: Vec<(&String, &Cached)> = i
                .results
                .iter()
                .filter(|(_, r)| r.session_id == session_id)
                .collect();
            let used_bytes: usize = session_items.iter().map(|(_, r)| r.bytes).sum();
            let used_features: usize = session_items.iter().map(|(_, r)| r.features.len()).sum();
            let mut results: Vec<Value> = session_items
                .iter()
                .map(|(id, r)| {
                    json!({
                        "resultId": id,
                        "featureCount": r.features.len(),
                        "bytes": r.bytes,
                        "expiresInSeconds": 1800u64.saturating_sub(r.created.elapsed().as_secs()),
                        "publishable": r.publishable,
                        "published": r.published,
                        "stale": stale(&i, r),
                    })
                })
                .collect();
            results.sort_by(|a, b| a["resultId"].as_str().cmp(&b["resultId"].as_str()));
            Ok(json!({
                "results": results,
                "remaining": {
                    "results": SESSION_MAX_RESULTS.saturating_sub(session_items.len()),
                    "features": SESSION_MAX_FEATURES.saturating_sub(used_features),
                    "bytes": SESSION_MAX_BYTES.saturating_sub(used_bytes),
                }
            }))
        }
        "release_result" => {
            let mut i = current_inner(m, generation)?;
            if i.generation != generation { return Err("会话授权已改变".into()); }
            let id = args["resultId"].as_str().unwrap();
            let owns = i.results.get(id).is_some_and(|r| r.session_id == session_id);
            let removed = if owns { i.results.remove(id) } else { None };
            drop(i);
            Ok(json!({"resultId":id,"released":removed.is_some(),"freedBytes":removed.map(|r|r.bytes).unwrap_or(0)}))
        }
        "list_layers" => {
            let i = current_inner(m, generation)?;
            Ok(json!({
                "workspaceRevision": i.workspace_revision,
                "activeLayerId": i.active,
                "synchronized": i.sync_error.is_none(),
                "syncError": i.sync_error,
                "layers": i.layers.iter().map(|l|json!({"id":l.id,"name":l.name,"featureCount":l.features.len(),"version":l.version})).collect::<Vec<_>>()
            }))
        }
        "describe_layer" | "read_features" => {
            let l = {
                let i = current_inner(m, generation)?;
                if i.sync_error.is_some() { return Err("工作区同步失败，请重试图层同步".into()); }
                i.layers.iter().find(|l| Some(l.id.as_str()) == args["layerId"].as_str())
                    .cloned().ok_or("图层不存在")?
            };
            if name == "describe_layer" {
                Ok(json!({"id":l.id,"name":l.name,"featureCount":l.features.len(),"fields":l.fields,"version":l.version}))
            } else {
                page(&l.features, args, json!({"version":l.version}), "features")
            }
        }
        "inspect_excel_sheets" => {
            let path = std::path::Path::new(args["path"].as_str().unwrap());
            let preview = crate::excel_import::preview_excel(path, args["sheet"].as_str())?;
            serde_json::to_value(preview).map_err(|_| "序列化 Excel 预览失败".into())
        }
        "inspect_gdb_layers" => {
            let path = std::path::Path::new(args["path"].as_str().unwrap());
            let root = crate::proj_crs::default_runtime_root()?;
            crate::proj_crs::inspect_dataset(&root, path)
        }
        "reproject" => {
            let (features, versions) = source_for_session(m, &args["source"], generation, session_id)?;
            let from_crs = args["fromCrs"].as_str().unwrap_or("EPSG:4326");
            let to_crs = args["toCrs"].as_str().unwrap();
            let root = crate::proj_crs::default_runtime_root()?;
            let reprojected = crate::proj_crs::reproject_features(&root, &features, from_crs, to_crs)?;
            let count = reprojected.len();
            let sample_limit = args["sampleLimit"]
                .as_u64()
                .map(|n| n as usize)
                .unwrap_or(inherited_sample_limit);
            cache_for_session(
                m,
                reprojected,
                json!({"operation":"reproject","featureCount":count,"fromCrs":from_crs,"toCrs":to_crs}),
                versions,
                generation,
                true,
                session_id,
                sample_limit,
            )
        }
        "plan_split_by_attribute" => {
            let (features, _) = source_for_session(m, &args["source"], generation, session_id)?;
            let field = args["field"].as_str().unwrap();
            let output_dir = std::path::Path::new(args["outputDir"].as_str().unwrap());
            let format = args["format"].as_str().unwrap_or("geojson");
            let prefix = args["prefix"].as_str();
            let plan = crate::split_export::plan_split_export(&features, field, output_dir, format, prefix)?;
            serde_json::to_value(plan).map_err(|_| "序列化拆分计划失败".into())
        }
        "load_vector_file" => {
            let path_str = args["path"].as_str().unwrap();
            let path = std::path::Path::new(path_str);
            let lower = path_str.to_ascii_lowercase();
            let sample_limit = args["sampleLimit"]
                .as_u64()
                .map(|n| n as usize)
                .unwrap_or(inherited_sample_limit);
            if lower.ends_with(".xlsx") || lower.ends_with(".xls") || lower.ends_with(".ods") || lower.ends_with(".xlsm") {
                let loaded = crate::excel_import::load_excel_with_transform(
                    path,
                    args,
                    Some(|feats: &[Value], from_crs: &str, to_crs: &str| {
                        let root = crate::proj_crs::default_runtime_root()?;
                        crate::proj_crs::reproject_features(&root, feats, from_crs, to_crs)
                    }),
                )?;
                let count = loaded.features.len();
                return cache_for_session(
                    m,
                    loaded.features,
                    json!({
                        "operation": name,
                        "featureCount": count,
                        "sheet": loaded.sheet,
                        "geometryMode": loaded.geometry_mode,
                        "fields": loaded.fields,
                        "sourceCrs": loaded.source_crs,
                        "workingCrs": loaded.working_crs
                    }),
                    vec![],
                    generation,
                    loaded.geometry_mode != "none",
                    session_id,
                    sample_limit,
                );
            }
            if lower.ends_with(".gpkg") || lower.ends_with(".gdb") || lower.ends_with(".gdb.zip") || path.is_dir() {
                let root = crate::proj_crs::default_runtime_root()?;
                let layer_name = if let Some(l) = args["layer"].as_str() {
                    l.to_owned()
                } else {
                    let inspected = crate::proj_crs::inspect_dataset(&root, path)?;
                    let layers = inspected["layers"].as_array().ok_or("数据集中未找到可读图层")?;
                    if layers.len() == 1 {
                        layers[0]["name"].as_str().ok_or("无效图层名")?.to_owned()
                    } else {
                        return Err(format!(
                            "数据集包含 {} 个图层，请先调 inspect_gdb_layers 并指定 layer 参数",
                            layers.len()
                        ));
                    }
                };
                let limit = args["limit"].as_u64().map(|n| n as usize);
                let fields: Option<Vec<String>> = args["fields"].as_array().map(|arr| {
                    arr.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()
                });
                let bounds: Option<[f64; 4]> = args["bounds"].as_array().and_then(|arr| {
                    if arr.len() == 4 {
                        Some([arr[0].as_f64()?, arr[1].as_f64()?, arr[2].as_f64()?, arr[3].as_f64()?])
                    } else {
                        None
                    }
                });
                let allow_approx = args["allowApproximateDatum"].as_bool().unwrap_or(false);
                let mut read = crate::proj_crs::read_dataset_layer_with_options(
                    &root,
                    path,
                    &layer_name,
                    limit,
                    fields.as_deref(),
                    bounds,
                    allow_approx,
                )?;
                let features = match read.as_object_mut().and_then(|o| o.remove("features")) {
                    Some(Value::Array(items)) => items,
                    _ => Vec::new(),
                };
                let count = features.len();
                return cache_for_session(
                    m,
                    features,
                    json!({"operation": name, "layer": layer_name, "featureCount": count, "metadata": read}),
                    vec![],
                    generation,
                    true,
                    session_id,
                    sample_limit,
                );
            }
            let loaded = super::vector_files::load_with_metadata(path_str, args)?;
            let count = loaded.features.len();
            cache_for_session(
                m,
                loaded.features,
                json!({"operation":name,"featureCount":count,"sourceCrs":loaded.source_crs,"workingCrs":loaded.working_crs}),
                vec![],
                generation,
                true,
                session_id,
                sample_limit,
            )
        }
        "read_result" => {
            let id = args["resultId"].as_str().unwrap();
            let (r, is_stale) = {
                let mut i = current_inner(m, generation)?;
                let (cloned, is_stale) = {
                    let r = i
                        .results
                        .get(id)
                        .filter(|r| r.session_id == session_id)
                        .ok_or("结果不存在或已过期")?;
                    (r.clone(), stale(&i, r))
                };
                if let Some(r_mut) = i.results.get_mut(id) {
                    r_mut.last_accessed = Instant::now();
                }
                (cloned, is_stale)
            };
            if let Some(rows) = r.summary["rows"].as_array() {
                let mut summary=compact_summary(&r.summary);
                summary.as_object_mut().unwrap().remove("rows");
                return page(rows,args,json!({"summary":summary,"stale":is_stale}),"rows");
            }
            if let Some(issues) = r.summary["issues"].as_array() {
                let mut summary = compact_summary(&r.summary);
                summary.as_object_mut().unwrap().remove("issues");
                return page(issues, args, json!({"summary":summary,"stale":is_stale}), "issues");
            }
            page(&r.features, args, json!({"summary":compact_summary(&r.summary),"stale":is_stale}), "features")
        }
        "publish_result" => {
            let id = args["resultId"].as_str().unwrap();
            let idem_key = args["idempotencyKey"].as_str().map(str::to_owned);
            let args_hash = idem_key
                .as_ref()
                .map(|_| IdempotencyStore::hash_args("publish_result", args));
            let r = {
                let mut i = current_inner(m, generation)?;
                check_if_revision(&i, args)?;
                if let (Some(key), Some(hash)) = (&idem_key, &args_hash) {
                    if let Some(replayed) = i.idempotency.lookup(session_id, key, hash)? {
                        return Ok(replayed);
                    }
                }
                let r = i
                    .results
                    .get(id)
                    .filter(|r| r.session_id == session_id)
                    .ok_or("结果不存在或已过期")?;
                if !r.publishable { return Err("报告结果不能发布为矢量图层".into()); }
                if stale(&i, r) { return Err("源图层已改变，请重新分析后发布".into()); }
                if r.published { return Ok(json!({"published":true,"alreadyPublished":true})); }
                r.clone()
            };
            // Potentially expensive validation never holds the metadata lock.
            if !r.features.is_empty() {
                super::spatial::analyze("layer_summary", &json!({}), &r.features, None)?;
            }
            let layer_bytes = r.bytes + args["name"].as_str().unwrap().len() + 1024;
            let mut i = current_inner(m, generation)?;
            if i.generation != generation { return Err("会话授权已改变".into()); }
            check_if_revision(&i, args)?;
            let current = i
                .results
                .get(id)
                .filter(|r| r.session_id == session_id)
                .ok_or("结果不存在或已过期")?;
            if current.created.elapsed() >= Duration::from_secs(1800) { return Err("结果不存在或已过期".into()); }
            if stale(&i, current) { return Err("源图层已改变，请重新分析后发布".into()); }
            if current.published { return Ok(json!({"published":true,"alreadyPublished":true})); }
            if i.queue.len() >= 20 { return Err("待导入结果已满".into()); }
            if i.queue_bytes.saturating_add(layer_bytes) > 100 * 1024 * 1024 {
                return Err("待导入结果超过100MB，请先导入已有结果".into());
            }
            crate::analysis_runtime::commit_checkpoint()?;
            i.queue.push(Publication { id:id.into(), name:args["name"].as_str().unwrap().into(), features:r.features, bytes:layer_bytes });
            i.queue_bytes += layer_bytes;
            i.workspace_revision = i.workspace_revision.saturating_add(1);
            let new_rev = i.workspace_revision;
            if let Some(entry) = i.results.get_mut(id) {
                entry.published = true;
                entry.last_accessed = Instant::now();
            }
            let resp = json!({"published":true,"resultId":id,"workspaceRevision":new_rev});
            if let (Some(key), Some(hash)) = (idem_key, args_hash) {
                i.idempotency.insert(session_id, key, hash, resp.clone());
            }
            Ok(resp)
        }
        _ => {
            let (s, mut versions) = source_for_session(m, &args["source"], generation, session_id)?;
            let target = if !args["target"].is_null() {
                let (t, v) = source_for_session(m, &args["target"], generation, session_id)?;
                versions.extend(v);
                Some(t)
            } else {
                None
            };
            let mut parameters = args.clone();
            let object = parameters.as_object_mut().ok_or("参数必须为对象")?;
            object.remove("source");
            object.remove("target");
            let result = super::spatial::analyze(name, &parameters, &s, target.as_ref().map(|t| t.as_slice()))?;
            let publishable = result["type"] == "FeatureCollection";
            let mut summary = result;
            let features = match summary.as_object_mut().and_then(|o| o.remove("features")) {
                Some(Value::Array(features)) => features,
                _ => Vec::new(),
            };
            cache_for_session(
                m,
                features,
                summary,
                versions,
                generation,
                publishable,
                session_id,
                inherited_sample_limit,
            )
        }
    }
}
fn stale(i: &Inner, r: &Cached) -> bool {
    if !r.versions.is_empty() && i.sync_error.is_some() { return true; }
    r.versions.iter().any(|(id, v)| {
        !i.layers
            .iter()
            .any(|l| l.id == *id && l.version == *v)
    })
}

fn execute_zgis_batch(
    m: &GisMcp,
    args: &Value,
    generation: u64,
    session_id: &str,
) -> Result<Value, String> {
    let parsed = crate::mcp_batch::parse_batch_request(args)?;
    let args_hash = parsed
        .idempotency_key
        .as_ref()
        .map(|_| IdempotencyStore::hash_args("zgis_batch", args));
    let initial_revision = {
        let mut i = current_inner(m, generation)?;
        if let Some(expected) = parsed.if_revision {
            if i.workspace_revision != expected {
                return Err(format!(
                    "REVISION_CONFLICT: 预期工作区版本 {expected}，当前为 {}，请重新调用 zgis_context",
                    i.workspace_revision
                ));
            }
        }
        if !parsed.dry_run {
            if let (Some(key), Some(hash)) = (&parsed.idempotency_key, &args_hash) {
                if let Some(replayed) = i.idempotency.lookup(session_id, key, hash)? {
                    return Ok(replayed);
                }
            }
        }
        i.workspace_revision
    };

    if parsed.dry_run {
        let mut prior_ids = std::collections::HashSet::new();
        let mut preview = Vec::with_capacity(parsed.steps.len());
        for step in &parsed.steps {
            let def = definition_catalog()
                .iter()
                .find(|d| d["name"] == step.tool)
                .ok_or_else(|| format!("BATCH_STEP_FAILED: 步骤 {} 引用了未知工具 {}", step.id, step.tool))?;
            let resolved = crate::mcp_batch::dry_run_resolve_refs(&step.args, &prior_ids)
                .map_err(|e| format!("BATCH_STEP_FAILED: 步骤 {} ({}) 预检失败：{e}", step.id, step.tool))?;
            validate(&resolved, &def["inputSchema"])
                .map_err(|e| format!("BATCH_STEP_FAILED: 步骤 {} ({}) 参数校验失败：{e}", step.id, step.tool))?;
            prior_ids.insert(step.id.clone());
            preview.push(json!({
                "id": step.id,
                "tool": step.tool,
                "riskLevel": crate::mcp_batch::step_risk_level(&step.tool),
                "valid": true,
            }));
        }
        return Ok(json!({
            "dryRun": true,
            "valid": true,
            "stepCount": parsed.steps.len(),
            "capture": parsed.capture.as_str(),
            "atomic": parsed.atomic,
            "workspaceRevision": initial_revision,
            "stepsPreview": preview,
        }));
    }

    let mut outputs: HashMap<String, Value> = HashMap::new();
    let mut step_summaries: Vec<Value> = Vec::with_capacity(parsed.steps.len());
    let mut created_results: Vec<String> = Vec::new();
    let mut created_publications: Vec<String> = Vec::new();

    for (idx, step) in parsed.steps.iter().enumerate() {
        crate::analysis_runtime::checkpoint()?;
        let resolved_args = match crate::mcp_batch::resolve_refs(&step.args, &outputs) {
            Ok(v) => v,
            Err(err) => {
                if parsed.atomic {
                    rollback_batch(m, generation, session_id, &created_results, &created_publications, initial_revision);
                }
                return Err(format!(
                    "BATCH_STEP_FAILED: 步骤 {} ({}, index={idx}) 引用解析失败：{err}",
                    step.id, step.tool
                ));
            }
        };
        let step_out = match call_expected_with_sample(m, &step.tool, &resolved_args, generation, session_id, 0) {
            Ok(v) => v,
            Err(err) => {
                if parsed.atomic {
                    rollback_batch(m, generation, session_id, &created_results, &created_publications, initial_revision);
                }
                return Err(format!(
                    "BATCH_STEP_FAILED: 步骤 {} ({}, index={idx}) 执行失败：{err}",
                    step.id, step.tool
                ));
            }
        };
        if step.tool == "publish_result" {
            if step_out["published"].as_bool() == Some(true)
                && step_out["alreadyPublished"].as_bool() != Some(true)
            {
                if let Some(pid) = step_out["resultId"].as_str() {
                    created_publications.push(pid.to_owned());
                }
            }
        } else if let Some(rid) = step_out["resultId"].as_str() {
            created_results.push(rid.to_owned());
        }
        step_summaries.push(crate::mcp_batch::summarize_step_output(step, &step_out));
        outputs.insert(step.id.clone(), step_out);
    }

    let last_step = parsed.steps.last().unwrap();
    let final_output = outputs.get(&last_step.id).cloned().unwrap_or(Value::Null);
    let keep_result_id = final_output["resultId"].as_str().map(str::to_owned);
    if parsed.capture != crate::mcp_batch::CaptureMode::All {
        let mut evicted = Vec::new();
        if let Ok(mut i) = current_inner(m, generation) {
            for rid in &created_results {
                if keep_result_id.as_deref() == Some(rid.as_str()) {
                    continue;
                }
                if i.results.get(rid).is_some_and(|r| r.session_id == session_id && !r.pinned) {
                    if let Some(removed) = i.results.remove(rid) {
                        evicted.push(removed);
                    }
                }
            }
        }
        drop(evicted);
    }

    let mut resp = json!({
        "completedSteps": parsed.steps.len(),
        "capture": parsed.capture.as_str(),
        "atomic": parsed.atomic,
        "rolledBack": false,
        "finalResult": final_output,
        "steps": match parsed.capture {
            crate::mcp_batch::CaptureMode::All => parsed.steps.iter().map(|s| json!({"id": s.id, "tool": s.tool, "output": outputs.get(&s.id).cloned().unwrap_or(Value::Null)})).collect::<Vec<_>>(),
            _ => step_summaries,
        },
    });
    if let Some(rid) = keep_result_id {
        resp["resultId"] = json!(rid);
    }
    if let Some(count) = final_output["featureCount"].as_u64() {
        resp["featureCount"] = json!(count);
    }
    if let (Some(key), Some(hash)) = (parsed.idempotency_key, args_hash) {
        if let Ok(mut i) = current_inner(m, generation) {
            i.idempotency.insert(session_id, key, hash, resp.clone());
        }
    }
    Ok(resp)
}

fn rollback_batch(
    m: &GisMcp,
    generation: u64,
    session_id: &str,
    created_results: &[String],
    created_publications: &[String],
    initial_revision: u64,
) {
    let mut dropped_results = Vec::new();
    let mut dropped_pubs = Vec::new();
    if let Ok(mut i) = current_inner(m, generation) {
        for rid in created_results {
            if i.results.get(rid).is_some_and(|r| r.session_id == session_id) {
                if let Some(r) = i.results.remove(rid) {
                    dropped_results.push(r);
                }
            }
        }
        let mut idx = 0;
        while idx < i.queue.len() {
            if created_publications.contains(&i.queue[idx].id) {
                let item = i.queue.remove(idx);
                i.queue_bytes = i.queue_bytes.saturating_sub(item.bytes);
                dropped_pubs.push(item);
            } else {
                idx += 1;
            }
        }
        i.workspace_revision = initial_revision;
    }
    drop(dropped_results);
    drop(dropped_pubs);
}
fn bounded_sample_limited(features: &[Value], max_items: usize) -> Vec<Value> {
    if max_items == 0 {
        return Vec::new();
    }
    let mut bytes = 0;
    features
        .iter()
        .take(max_items.min(100))
        .take_while(|f| {
            if let Ok(size) = super::bounded_json_size(f, 512 * 1024 - bytes) {
                bytes += size;
                true
            } else {
                false
            }
        })
        .cloned()
        .collect()
}
fn bounded_sample(features: &[Value]) -> Vec<Value> {
    bounded_sample_limited(features, 100)
}
fn compact_summary(summary: &Value) -> Value {
    let Some(object) = summary.as_object() else { return summary.clone(); };
    // issues 只复制预览，避免先克隆整份报告再截取样本。
    let mut v: serde_json::Map<String, Value> = object.iter()
        .filter(|(key, _)| !matches!(key.as_str(),"issues"|"rows"))
        .map(|(key, value)| (key.clone(), value.clone())).collect();
    if let Some(issues) = summary["issues"].as_array() {
        let count = issues.len();
        let sample = bounded_sample(issues);
        v.insert("issueCount".into(), json!(count));
        v.insert("issues".into(), json!(sample));
    } else if let Some(issues) = object.get("issues") {
        v.insert("issues".into(), issues.clone());
    }
    if let Some(rows)=summary["rows"].as_array() {
        v.insert("rowCount".into(),json!(rows.len()));
        v.insert("rowsPreviewLimit".into(),json!(100));
        let used=super::bounded_json_size(&v,512*1024).unwrap_or(512*1024);
        let mut remaining=(512*1024usize).saturating_sub(used+256);
        let mut sample=Vec::new();
        for row in rows.iter().take(100) {
            let Ok(bytes)=super::bounded_json_size(row,remaining) else {break;};
            remaining=remaining.saturating_sub(bytes+1);
            sample.push(row.clone());
        }
        v.insert("rowsTruncated".into(),json!(sample.len()<rows.len()));
        v.insert("rows".into(),json!(sample));
    }
    Value::Object(v)
}
struct ProjectedItem<'a> { original: &'a Value, feature: bool, include_geometry: bool, fields: Option<&'a Vec<Value>> }
impl Serialize for ProjectedItem<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        struct Properties<'a>(&'a serde_json::Map<String, Value>, &'a [Value]);
        impl Serialize for Properties<'_> {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok,S::Error> {
                use serde::ser::SerializeMap;
                let mut map = serializer.serialize_map(None)?;
                for (key,value) in self.0 {
                    if self.1.iter().any(|field| field.as_str() == Some(key)) { map.serialize_entry(key,value)?; }
                }
                map.end()
            }
        }
        if !self.feature { return self.original.serialize(serializer); }
        let Some(object) = self.original.as_object() else { return self.original.serialize(serializer); };
        let mut map = serializer.serialize_map(None)?;
        for (key,value) in object {
            if !self.include_geometry && (key == "geometry" || key == "bbox") { continue; }
            if key == "properties" {
                if let (Some(fields),Some(properties)) = (self.fields,value.as_object()) {
                    map.serialize_entry(key, &Properties(properties,fields))?;
                    continue;
                }
            }
            map.serialize_entry(key,value)?;
        }
        map.end()
    }
}
fn page(f: &[Value], args: &Value, mut extra: Value, kind: &str) -> Result<Value, String> {
    let offset = args["offset"].as_u64().unwrap_or(0) as usize;
    let limit = args["limit"].as_u64().unwrap_or(100).min(100) as usize;
    extra["total"] = json!(f.len());
    extra["offset"] = json!(offset);
    extra["resultKind"] = json!(kind);
    let include_geometry = args["includeGeometry"].as_bool().unwrap_or(true);
    let fields = args["properties"].as_array();
    if kind == "features" { extra["projection"] = json!({"includeGeometry":include_geometry,"properties":fields}); }
    let mut budget = (512 * 1024usize).saturating_sub(super::bounded_json_size(&extra, 512*1024).map_err(|_| "分页元数据超过响应上限")? + 256);
    let mut items = Vec::new();
    for (index, original) in f.iter().enumerate().skip(offset).take(limit) {
        // Count a borrowed projection before allocating; oversized items never clone a large tree.
        let view = ProjectedItem { original, feature:kind == "features", include_geometry, fields };
        match super::bounded_json_size(&view, budget.saturating_sub(1)) {
            Ok(bytes) => {
                budget = budget.saturating_sub(bytes+1);
                items.push(serde_json::to_value(&view).map_err(|_| "分页数据编码失败")?);
            }
            Err(_) if items.is_empty() => return Err(format!("RESULT_ITEM_TOO_LARGE: offset={index} 的单条记录超过512KiB响应预算；请指定properties字段或includeGeometry=false后重试")),
            Err(_) => break,
        }
    }
    let next = offset.saturating_add(items.len());
    extra["returnedCount"] = json!(items.len());
    extra["nextOffset"] = if next < f.len() { json!(next) } else { Value::Null };
    extra["hasMore"] = json!(next < f.len());
    extra["truncated"] = json!(items.len() < limit.min(f.len().saturating_sub(offset)));
    extra[kind] = json!(items);
    Ok(extra)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn early_budget_rejection_blocks_old_workspace_until_a_successful_sync() {
        let m = GisMcp::default();
        let layer = json!({"id":"a","name":"a","features":[test_feature(0)]});
        sync_workspace(&m, vec![layer.clone()], Some("a".into()), false, vec![]).unwrap();
        assert!(reject_workspace_sync(&m, "size").is_err());
        assert!(call(&m, "layer_summary", &json!({"source":{"layerId":"a"}})).unwrap_err().contains("同步失败"));
        assert_eq!(m.inner.lock().unwrap().sync_error.as_deref(), Some("同步图层总大小超过100MB"));
        sync_workspace(&m, vec![layer], Some("a".into()), false, vec![]).unwrap();
        assert!(call(&m, "layer_summary", &json!({"source":{"layerId":"a"}})).is_ok());
    }
    #[test]
    fn delta_sync_reuses_unchanged_layers_and_blocks_stale_workspace_on_failure() {
        let m=GisMcp::default();
        let a=json!({"id":"a","name":"a","features":[test_feature(0)]});
        let b=json!({"id":"b","name":"b","features":[test_feature(0)]});
        sync_workspace(&m,vec![a.clone(),b],Some("a".into()),false,vec![]).unwrap();
        let shared=m.inner.lock().unwrap().layers[0].clone();
        sync_workspace(&m,vec![],Some("b".into()),true,vec![]).unwrap();
        assert!(Arc::ptr_eq(&shared,&m.inner.lock().unwrap().layers[0]));
        assert_eq!(call(&m,"list_layers",&json!({})).unwrap()["activeLayerId"],"b");
        assert!(sync_workspace(&m,vec![json!({"id":"bad"})],None,true,vec![]).is_err());
        assert_eq!(call(&m,"list_layers",&json!({})).unwrap()["synchronized"],false);
        assert!(source(&m,&json!({"layerId":"a"}),0).is_err());
        sync_workspace(&m,vec![a],Some("a".into()),true,vec!["b".into()]).unwrap();
        assert_eq!(call(&m,"list_layers",&json!({})).unwrap()["layers"].as_array().unwrap().len(),1);
        assert!(source(&m,&json!({"layerId":"a"}),0).is_ok());
    }
    #[test]
    fn cancelled_cache_does_not_mutate_and_committed_cache_cannot_report_cancelled() {
        let m=GisMcp::default();
        let runtime=crate::analysis_runtime::AnalysisRuntime::new(1,Duration::from_secs(10));
        let job=runtime.start("test","cancel").unwrap();
        let error=job.run(|| {
            runtime.cancel("test","cancel");
            cache(&m,vec![test_feature(0)],json!({}),vec![],0,true)
        }).unwrap_err();
        assert!(error.contains("CANCELLED"));
        assert!(m.inner.lock().unwrap().results.is_empty());
        runtime.start("test","commit").unwrap().run(|| {
            let result=cache(&m,vec![test_feature(0)],json!({}),vec![],0,true)?;
            assert!(!runtime.cancel("test","commit"));
            Ok(result)
        }).unwrap();
        assert_eq!(m.inner.lock().unwrap().results.len(),1);
    }
    #[test]
    fn immutable_sources_share_storage_and_versions_change_only_with_content() {
        let m = GisMcp::default();
        let layer = json!({"id":"a","name":"old","features":[test_feature(1024)]});
        let snapshot = LayerSnapshot::from_value(layer.clone()).unwrap();
        m.inner.lock().unwrap().layers.push(snapshot.clone());
        let (features, versions) = source(&m, &json!({"layerId":"a"}), 0).unwrap();
        assert!(Arc::ptr_eq(&features, &snapshot.features));
        let mut renamed = layer.clone(); renamed["name"] = json!("new");
        assert_eq!(LayerSnapshot::from_value(renamed).unwrap().version, versions[0].1);
        let result = cache(&m, vec![test_feature(0)], json!({}), versions, 0, true).unwrap();
        let mut changed = layer; changed["features"][0]["properties"]["changed"] = json!(true);
        m.inner.lock().unwrap().layers[0] = LayerSnapshot::from_value(changed).unwrap();
        assert!(source(&m,&json!({"resultId":result["resultId"]}), 0).is_err());
        assert_eq!(features[0]["properties"]["changed"], Value::Null);
    }
    #[test]
    fn publication_retries_until_ack_even_after_cache_release() {
        let m = GisMcp::default();
        let result = cache(&m, vec![test_feature(0)], json!({}), vec![], 0, true).unwrap();
        let id = result["resultId"].as_str().unwrap().to_owned();
        call(&m,"publish_result",&json!({"resultId":id,"name":"output"})).unwrap();
        let first = pending_publications(&m);
        assert_eq!(pending_publications(&m), first, "failed IPC or WebView reload must allow redelivery");
        assert!(m.inner.lock().unwrap().queue_bytes > 0);
        call(&m,"release_result",&json!({"resultId":id})).unwrap();
        assert_eq!(pending_publications(&m), first);
        acknowledge_publications(&m, &["unrelated".into()]).unwrap();
        assert_eq!(pending_publications(&m), first);
        acknowledge_publications(&m, &[id.clone()]).unwrap();
        acknowledge_publications(&m, &[id]).unwrap();
        assert!(pending_publications(&m).is_empty());
        assert_eq!(m.inner.lock().unwrap().queue_bytes, 0);
    }
    #[tokio::test]
    async fn cancellation_notification_is_authenticated_and_scoped_to_generation() {
        let m = GisMcp::default();
        { let mut i=m.inner.lock().unwrap(); i.endpoint=Some("http://127.0.0.1:9420/mcp".into()); i.token=Some("test-only".into()); }
        let state=HttpState{mcp:m.clone(),limit:Arc::new(Semaphore::new(8)),generation:0};
        let mut headers=HeaderMap::new(); headers.insert("host","127.0.0.1:9420".parse().unwrap());
        let cancel=Bytes::from_static(br#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"job"}}"#);
        assert_eq!(handle(State(state.clone()),headers.clone(),cancel.clone()).await.unwrap_err(),StatusCode::UNAUTHORIZED);
        headers.insert("authorization","Bearer test-only".parse().unwrap());
        assert_eq!(handle(State(state.clone()),headers.clone(),cancel.clone()).await.unwrap().0,StatusCode::ACCEPTED);
        let call=Bytes::from_static(br#"{"jsonrpc":"2.0","id":"job","method":"tools/call","params":{"name":"load_vector_file","arguments":{"path":"not-read.geojson"}}}"#);
        let (_,Json(response))=handle(State(state.clone()),headers.clone(),call).await.unwrap();
        assert_eq!(response["result"]["structuredContent"]["error"]["code"],"ANALYSIS_CANCELLED");
        assert!(m.inner.lock().unwrap().results.is_empty());
        m.shutdown();
        assert_eq!(handle(State(state),headers,cancel).await.unwrap_err(),StatusCode::SERVICE_UNAVAILABLE);
    }
    #[test]
    #[ignore = "release performance baseline; prints JSON, does not mutate user data"]
    fn performance_metadata_snapshot() {
        let features:Vec<_>=(0..10000).map(|n|json!({"type":"Feature","geometry":{"type":"Point","coordinates":[n as f64/1000.,30.,1.]},"properties":{"text":"宽表属性".repeat(12)}})).collect();
        let layer=json!({"id":"bench","name":"bench","features":features});
        let m=GisMcp::default();
        m.inner.lock().unwrap().layers.push(LayerSnapshot::from_value(layer.clone()).unwrap());
        let mut old=Vec::new(); let mut new=Vec::new();
        for _ in 0..20 {
            let start=Instant::now(); std::hint::black_box(fingerprint(&layer)); old.push(start.elapsed().as_secs_f64()*1000.);
            let start=Instant::now(); std::hint::black_box(call(&m,"list_layers",&json!({})).unwrap()); new.push(start.elapsed().as_secs_f64()*1000.);
        }
        old.sort_by(f64::total_cmp); new.sort_by(f64::total_cmp);
        println!("{}",json!({"benchmark":"metadata-10000-features","samples":20,"baseline":"equivalent previous full-layer hash","baselineMedianMs":old[10],"snapshotMedianMs":new[10],"scope":"metadata CPU only; excludes sync, RSS, transport"}));
    }
    fn test_feature(text_bytes: usize) -> Value {
        json!({"type":"Feature","geometry":{"type":"Point","coordinates":[1,1]},"properties":{"name":"保留","large":"x".repeat(text_bytes)}})
    }
    #[test]
    fn cleaned_geometry_result_is_chainable_and_publication_keeps_source() {
        let m=GisMcp::default();
        let original=json!({"id":"dirty","name":"dirty","features":[test_feature(0),{"type":"Feature","geometry":null,"properties":{"name":"empty"}}]});
        m.inner.lock().unwrap().layers.push(LayerSnapshot::from_value(original.clone()).unwrap());
        assert_eq!(definitions().len(),42);
        let cleaned=call(&m,"clean_geometries",&json!({"source":{"layerId":"dirty"}})).unwrap();
        assert_eq!(cleaned["featureCount"],1);
        assert_eq!(cleaned["summary"]["analysis"]["removedCount"],1);
        let derived=call(&m,"buffer",&json!({"source":{"resultId":cleaned["resultId"]},"distanceMeters":10})).unwrap();
        call(&m,"publish_result",&json!({"resultId":derived["resultId"],"name":"clean buffer"})).unwrap();
        assert_eq!(m.inner.lock().unwrap().layers[0].value(),original);
        assert_eq!(m.inner.lock().unwrap().queue.len(),1);
        assert!(call(&m,"spatial_query",&json!({"source":{"resultId":cleaned["resultId"]},"target":{"resultId":cleaned["resultId"]},"bbox":[0,0,2,2]})).unwrap_err().contains("二选一"));
    }
    #[tokio::test]
    async fn authenticated_http_client_discovers_and_publishes_vector_analysis() {
        let mcp = GisMcp::default();
        let layer = json!({"id":"source","name":"source","features":[test_feature(0)]});
        sync_workspace(&mcp, vec![layer], Some("source".into()), false, vec![]).unwrap();
        mcp.enable_at("127.0.0.1:0", false).await.unwrap();
        let (endpoint, token) = mcp.access().unwrap();
        let client = reqwest::Client::builder().timeout(Duration::from_secs(5)).build().unwrap();
        let rpc = async |id: u32, method: &str, params: Value| {
            let response = client.post(&endpoint)
                .bearer_auth(&token)
                .header("accept", "application/json, text/event-stream")
                .header("content-type", "application/json")
                .header("mcp-protocol-version", "2025-11-25")
                .body(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}).to_string())
                .send().await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
            assert!(body.get("error").is_none());
            body["result"].clone()
        };
        let initialized = rpc(1, "initialize", json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"vector-smoke","version":"1"}})).await;
        assert_eq!(initialized["serverInfo"]["name"], "zgis");
        let catalog = rpc(2, "tools/list", json!({})).await;
        for name in ["zgis_context", "zgis_discover_tools", "zgis_call", "list_layers", "publish_result"] {
            assert!(catalog["tools"].as_array().unwrap().iter().any(|tool| tool["name"] == name));
        }
        assert!(serde_json::to_vec(&catalog["tools"]).unwrap().len() <= 12 * 1024);
        let snapshot = rpc(3, "tools/call", json!({"name":"list_layers"})).await;
        assert_eq!(snapshot["structuredContent"]["activeLayerId"], "source");
        let buffer = rpc(4, "tools/call", json!({"name":"buffer","arguments":{"source":{"layerId":"source"},"distanceMeters":25}})).await;
        assert_eq!(buffer["isError"], false);
        assert_eq!(buffer["structuredContent"]["featureCount"], 1);
        let publication = rpc(5, "tools/call", json!({"name":"publish_result","arguments":{"resultId":buffer["structuredContent"]["resultId"],"name":"Test buffer"}})).await;
        assert_eq!(publication["isError"], false);
        {
            let state = mcp.inner.lock().unwrap();
            assert_eq!(state.queue.len(), 1);
            assert_eq!(state.layers[0].features[0], test_feature(0));
        }
        mcp.disable().await;
    }
    #[tokio::test]
    async fn http_external_file_pagination_and_cache_release_roundtrip() {
        let m=GisMcp::default();
        m.enable_at("127.0.0.1:0",false).await.unwrap();
        let (endpoint,token)=m.access().unwrap();
        let client=reqwest::Client::builder().timeout(Duration::from_secs(5)).build().unwrap();
        let invoke=|name: &'static str,args: Value| {
            let request=client.post(&endpoint).bearer_auth(&token).header("Content-Type","application/json").body(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}}).to_string());
            async move { serde_json::from_str::<Value>(&request.send().await.unwrap().text().await.unwrap()).unwrap()["result"].clone() }
        };
        let dir=tempfile::tempdir().unwrap();
        let path=dir.path().join("projected.geojson");
        let mut feature=test_feature(600*1024);
        feature["geometry"]["coordinates"]=json!([0,0]);
        feature["bbox"]=json!([0,0,0,0]);
        feature["crs"]=json!({"type":"name","properties":{"name":"EPSG:3857"}});
        std::fs::write(&path,feature.to_string()).unwrap();
        let loaded=invoke("load_vector_file",json!({"path":path})).await;
        assert_eq!(loaded["isError"],false);
        assert_eq!(loaded["structuredContent"]["summary"]["sourceCrs"],"EPSG:3857");
        assert_eq!(loaded["structuredContent"]["summary"]["workingCrs"],"EPSG:4326");
        let id=loaded["structuredContent"]["resultId"].clone();
        let blocked=invoke("read_result",json!({"resultId":id})).await;
        assert_eq!(blocked["isError"],true);
        assert_eq!(blocked["structuredContent"]["error"]["code"],"RESULT_ITEM_TOO_LARGE");
        let projected=invoke("read_result",json!({"resultId":id,"properties":["name"]})).await;
        assert_eq!(projected["isError"],false);
        assert_eq!(projected["structuredContent"]["returnedCount"],1);
        assert!(projected["structuredContent"]["features"][0].get("bbox").is_none());
        assert!(projected["structuredContent"]["features"][0].get("crs").is_none());
        let released=invoke("release_result",json!({"resultId":id})).await;
        assert_eq!(released["structuredContent"]["released"],true);
        assert_eq!(invoke("list_results",json!({})).await["structuredContent"]["remaining"]["results"],20);
        assert_eq!(invoke("read_result",json!({"resultId":id})).await["isError"],true);
        m.disable().await;
    }
    #[test]
    fn oversized_feature_requires_explicit_projection_and_never_returns_empty_success() {
        let m = GisMcp::default();
        let original = test_feature(600*1024);
        m.inner.lock().unwrap().layers.push(LayerSnapshot::from_value(json!({"id":"large","name":"large","features":[original.clone()]})).unwrap());
        let result = cache(&m, vec![original.clone()], json!({}), vec![], 0, true).unwrap();
        assert_eq!(result["sampleTruncated"], true);
        for (tool, id) in [("read_result",json!({"resultId":result["resultId"]})),("read_features",json!({"layerId":"large"}))] {
            assert!(call(&m,tool,&id).unwrap_err().starts_with("RESULT_ITEM_TOO_LARGE:"));
            let mut projected = id.clone();
            projected["properties"] = json!(["name"]);
            let page = call(&m,tool,&projected).unwrap();
            assert_eq!(page["features"][0]["properties"],json!({"name":"保留"}));
            assert_eq!(page["returnedCount"],1);
            assert!(page["nextOffset"].is_null());
            assert_eq!(page["hasMore"],false);
        }
        assert_eq!(m.inner.lock().unwrap().layers[0].features[0],original);
        assert_eq!(m.inner.lock().unwrap().results[result["resultId"].as_str().unwrap()].features[0],original);
        let geometry = json!({"type":"Feature","geometry":{"type":"LineString","coordinates":vec![[1.,1.];70_000]},"properties":{"name":"line"}});
        assert!(page(&[geometry.clone()],&json!({}),json!({}),"features").is_err());
        let projected = page(&[geometry],&json!({"includeGeometry":false}),json!({}),"features").unwrap();
        assert!(projected["features"][0].get("geometry").is_none());
    }
    #[test]
    fn pagination_advances_by_returned_rows_and_reports_blocked_offset() {
        let rows = vec![test_feature(300*1024),test_feature(300*1024),test_feature(600*1024),test_feature(0)];
        let first = page(&rows,&json!({"limit":100}),json!({}),"features").unwrap();
        assert_eq!(first["returnedCount"],1);
        assert_eq!(first["nextOffset"],1);
        assert_eq!(first["truncated"],true);
        assert!(first.to_string().len()<512*1024);
        let second=page(&rows,&json!({"offset":1}),json!({}),"features").unwrap();
        assert_eq!(second["nextOffset"],2);
        assert!(page(&rows,&json!({"offset":2}),json!({}),"features").unwrap_err().contains("offset=2"));
        let projected=page(&rows,&json!({"offset":2,"properties":[]}),json!({}),"features").unwrap();
        assert_eq!(projected["returnedCount"],2);
        assert!(projected["nextOffset"].is_null());
        let beyond=page(&rows,&json!({"offset":999}),json!({}),"features").unwrap();
        assert_eq!(beyond["returnedCount"],0);
        assert!(beyond["nextOffset"].is_null());
    }
    #[test]
    fn cache_lifecycle_supports_long_workflows_without_touching_layers_or_publications() {
        let m=GisMcp::default();
        let layer=json!({"id":"a","name":"a","features":[test_feature(0)]});
        m.inner.lock().unwrap().layers.push(LayerSnapshot::from_value(layer.clone()).unwrap());
        for _ in 0..100 {
            let result=call(&m,"centroid",&json!({"source":{"layerId":"a"}})).unwrap();
            assert_eq!(call(&m,"list_results",&json!({})).unwrap()["remaining"]["results"],19);
            let id=result["resultId"].clone();
            assert_eq!(call(&m,"release_result",&json!({"resultId":id})).unwrap()["released"],true);
            assert!(call(&m,"read_result",&json!({"resultId":id})).is_err());
            assert_eq!(call(&m,"release_result",&json!({"resultId":id})).unwrap()["released"],false);
        }
        let mut ids=Vec::new();
        for _ in 0..20 { ids.push(cache(&m,vec![test_feature(0)],json!({}),vec![],0,true).unwrap()["resultId"].clone()); }
        // 自动 LRU 淘汰：第 21 项自动回收最久未用项而不中断工作流
        let extra = cache(&m,vec![test_feature(0)],json!({}),vec![],0,true).unwrap()["resultId"].clone();
        assert_eq!(m.inner.lock().unwrap().results.len(), 20);
        // 锁定全部 20 项时仍返回 RESULT_CACHE_FULL
        for entry in m.inner.lock().unwrap().results.values_mut() {
            entry.pinned = true;
        }
        assert!(cache(&m,vec![],json!({}),vec![],0,true).unwrap_err().starts_with("RESULT_CACHE_FULL:"));
        for entry in m.inner.lock().unwrap().results.values_mut() {
            entry.pinned = false;
        }
        call(&m,"publish_result",&json!({"resultId":extra,"name":"output"})).unwrap();
        let queued=m.inner.lock().unwrap().queue.clone();
        call(&m,"release_result",&json!({"resultId":extra})).unwrap();
        cache(&m,vec![],json!({}),vec![],0,true).unwrap();
        assert_eq!(m.inner.lock().unwrap().queue,queued);
        assert_eq!(m.inner.lock().unwrap().layers[0].value(),layer);
        let expired=m.inner.lock().unwrap().results.keys().next().unwrap().clone();
        m.inner.lock().unwrap().results.get_mut(&expired).unwrap().created=Instant::now()-Duration::from_secs(1801);
        assert_eq!(call(&m,"list_results",&json!({})).unwrap()["remaining"]["results"],1);
        assert!(call(&m,"read_result",&json!({"resultId":expired})).is_err());
    }
    #[tokio::test]
    async fn result_release_has_auth_generation_schema_and_redacted_audit_boundaries() {
        let m=GisMcp::default();
        let result=cache(&m,vec![test_feature(0)],json!({}),vec![],0,true).unwrap();
        { let mut inner=m.inner.lock().unwrap(); inner.endpoint=Some("http://127.0.0.1:9420/mcp".into()); inner.token=Some("test-only".into()); }
        let state=HttpState{mcp:m.clone(),limit:Arc::new(Semaphore::new(2)),generation:0};
        let body=Bytes::from(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"release_result","arguments":{"resultId":result["resultId"]}}}).to_string());
        let mut headers=HeaderMap::new(); headers.insert("host","127.0.0.1:9420".parse().unwrap());
        assert_eq!(handle(State(state.clone()),headers.clone(),body.clone()).await.unwrap_err(),StatusCode::UNAUTHORIZED);
        assert_eq!(m.inner.lock().unwrap().results.len(),1);
        assert!(call_expected(&m,"release_result",&json!({"resultId":result["resultId"]}),1).is_err());
        assert!(call(&m,"release_result",&json!({"resultId":result["resultId"],"path":"forbidden"})).is_err());
        assert!(call(&m,"read_result",&json!({"resultId":result["resultId"],"includeGeometry":"false"})).is_err());
        headers.insert("authorization","Bearer test-only".parse().unwrap());
        let (_,Json(out))=handle(State(state),headers,body).await.unwrap();
        assert_eq!(out["result"]["structuredContent"]["released"],true);
        let audit=m.inner.lock().unwrap().audit.clone();
        assert_eq!(audit.back().unwrap()["risk"],"transient_cache_release");
        assert!(!serde_json::to_string(&audit).unwrap().contains("test-only"));
        assert!(!serde_json::to_string(&audit).unwrap().contains(result["resultId"].as_str().unwrap()));
        let definition=definitions().into_iter().find(|v|v["name"]=="release_result").unwrap();
        assert_eq!(definition["annotations"]["readOnlyHint"],false);
        assert_eq!(definition["annotations"]["destructiveHint"],true);
    }
    #[test]
    fn streaming_fingerprint_preserves_existing_versions() {
        use sha2::{Digest, Sha256};
        let layer = json!({"features":[{"type":"Feature","geometry":null,"properties":{"名称":"中文 🎯","n":1.2345678901234567}}]});
        let original = format!("{:x}", Sha256::digest(layer["features"].to_string().as_bytes()));
        assert_eq!(fingerprint(&layer), original);
    }
    #[tokio::test]
    async fn old_http_transport_cannot_inherit_restarted_session() {
        let mcp = GisMcp::default();
        {
            let mut inner = mcp.inner.lock().unwrap();
            inner.endpoint = Some("http://127.0.0.1:9420/mcp".into());
            inner.token = Some("test-only".into());
        }
        let old = HttpState { mcp: mcp.clone(), limit: Arc::new(Semaphore::new(2)), generation: 0 };
        let mut headers = HeaderMap::new();
        headers.insert("host", "127.0.0.1:9420".parse().unwrap());
        headers.insert("authorization", "Bearer test-only".parse().unwrap());
        let body = Bytes::from_static(br#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#);
        let (_, Json(response)) = handle(State(old.clone()), headers.clone(), body.clone()).await.unwrap();
        assert_eq!(response["result"]["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
        // 固定外部令牌与端口保持不变，唯有服务代次可以隔离旧 keepalive。
        mcp.inner.lock().unwrap().generation = 1;
        assert_eq!(handle(State(old), headers.clone(), body.clone()).await.unwrap_err(), StatusCode::SERVICE_UNAVAILABLE);
        let current = HttpState { mcp, limit: Arc::new(Semaphore::new(2)), generation: 1 };
        assert!(handle(State(current), headers, body).await.is_ok());
    }
    #[test]
    fn publication_queue_has_independent_byte_budget() {
        let mcp = GisMcp::default();
        let feature = json!({"type":"Feature","geometry":{"type":"Point","coordinates":[0,0]},"properties":{}});
        let result = cache(&mcp, vec![feature], json!({}), vec![], 0, true).unwrap();
        // 已发布的结果过期释放缓存后，待导入队列仍占有独立内存预算。
        mcp.inner.lock().unwrap().queue_bytes = 100 * 1024 * 1024;
        assert!(call(&mcp, "publish_result", &json!({"resultId":result["resultId"],"name":"result"})).is_err());
        assert!(mcp.inner.lock().unwrap().queue.is_empty());
        mcp.inner.lock().unwrap().queue_bytes = 0;
        call(&mcp, "publish_result", &json!({"resultId":result["resultId"],"name":"result"})).unwrap();
        mcp.shutdown();
        assert_eq!(pending_publications(&mcp).len(), 1);
        acknowledge_publications(&mcp, &[result["resultId"].as_str().unwrap().into()]).unwrap();
        assert_eq!(mcp.inner.lock().unwrap().queue_bytes, 0);
    }
    #[test]
    fn new_algorithms_share_bounded_schema_cache_and_publication() {
        let m = GisMcp::default();
        let layer = json!({"id":"test-polygons","name":"测试面","features":[{"type":"Feature","geometry":{"type":"Polygon","coordinates":[[[116.,40.,11.],[116.01,40.,22.],[116.01,40.01,33.],[116.,40.01,44.],[116.,40.,11.]]]},"properties":{"group":"甲"}}]});
        m.inner.lock().unwrap().layers.push(LayerSnapshot::from_value(layer.clone()).unwrap());
        for name in ["intersection", "difference", "symmetric_difference", "centroid", "point_on_surface", "convex_hull", "envelope", "multipart_to_singleparts", "extract_vertices", "polygon_to_lines", "simplify", "geometry_attributes", "count_points", "merge"] {
            let definition = definitions().into_iter().find(|d| d["name"] == name).unwrap();
            assert_eq!(definition["annotations"]["readOnlyHint"], true);
            assert_eq!(definition["inputSchema"]["additionalProperties"], false);
            assert!(call(&m, name, &json!({"source":{"layerId":"test-polygons"},"shell":"ignored"})).is_err());
        }
        let result = call(&m, "centroid", &json!({"source":{"layerId":"test-polygons"}})).unwrap();
        let read = call(&m, "read_result", &json!({"resultId":result["resultId"]})).unwrap();
        assert_eq!(read["features"][0]["geometry"]["type"], "Point");
        assert_eq!(read["features"][0]["geometry"]["coordinates"][2], 0);
        assert!(call(&m, "simplify", &json!({"source":{"layerId":"test-polygons"},"toleranceMeters":0})).is_err());
        let next = call(&m, "buffer", &json!({"source":{"resultId":result["resultId"]},"distanceMeters":10})).unwrap();
        call(&m, "publish_result", &json!({"resultId":next["resultId"],"name":"缓冲结果"})).unwrap();
        let inner = m.inner.lock().unwrap();
        assert_eq!(inner.layers[0].value(), layer);
        assert_eq!(inner.queue.len(), 1);
        assert_eq!(inner.queue[0].features[0]["geometry"]["type"], "MultiPolygon");
        assert!(inner.queue[0].features[0]["geometry"]["coordinates"][0][0].as_array().unwrap().iter().all(|c| c.as_array().unwrap().len() == 3 && c[2] == 0));
    }
    #[tokio::test]
    async fn shutdown_cancels_queued_enable_requests() {
        let m = GisMcp::default();
        let start_lock = m.start_lock.lock().await;
        let first = m.clone();
        let second = m.clone();
        let a = tokio::spawn(async move { first.enable_at("127.0.0.1:0", false).await });
        let b = tokio::spawn(async move { second.enable_at("127.0.0.1:0", false).await });
        tokio::task::yield_now().await;
        m.shutdown();
        drop(start_lock);
        assert!(a.await.unwrap().is_err());
        assert!(b.await.unwrap().is_err());
        assert!(!m.status().enabled);
        assert!(m.access().is_err());
    }
    #[tokio::test]
    async fn disable_releases_listener_before_immediate_same_port_restart() {
        let m = GisMcp::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        m.install_listener(listener, m.start_generation().unwrap(), false).unwrap();
        m.disable().await;
        assert!(!m.status().enabled);
        let listener = tokio::net::TcpListener::bind(address).await.unwrap();
        m.install_listener(listener, m.start_generation().unwrap(), false).unwrap();
        assert!(m.status().enabled);
        m.disable().await;
    }
    #[tokio::test]
    async fn concurrent_enable_keeps_one_server_and_stop_cancels_pending_start() {
        let m = GisMcp::default();
        let a = m.start_generation().unwrap();
        let b = m.start_generation().unwrap();
        let first = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let second = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let unused = second.local_addr().unwrap();
        m.install_listener(first, a, false).unwrap();
        let before = m.access().unwrap();
        m.install_listener(second, b, false).unwrap();
        assert_eq!(m.access().unwrap(), before);
        assert!(tokio::net::TcpStream::connect(unused).await.is_err());
        m.shutdown();
        let generation = m.start_generation().unwrap();
        let pending = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        m.shutdown();
        assert!(m.install_listener(pending, generation, false).is_err());
        assert!(!m.status().enabled);
    }
    #[test]
    fn spatial_join_aggregations_share_schema_cache_and_independent_publication() {
        let m=GisMcp::default();
        let source=json!({"id":"source","name":"source","features":[
            {"type":"Feature","id":"a","geometry":{"type":"Point","coordinates":[0,0,17]},"properties":{"sum":99}},
            {"type":"Feature","id":"b","geometry":{"type":"Point","coordinates":[10,0,18]},"properties":{}}
        ]});
        let target=json!({"id":"target","name":"target","features":[
            {"type":"Feature","geometry":{"type":"Point","coordinates":[0,0,2]},"properties":{"x":2}},
            {"type":"Feature","geometry":{"type":"Point","coordinates":[0,0,3]},"properties":{"x":3}}
        ]});
        {let mut inner=m.inner.lock().unwrap();inner.layers.push(LayerSnapshot::from_value(source.clone()).unwrap());inner.layers.push(LayerSnapshot::from_value(target.clone()).unwrap());}
        let aggregations=json!([{"name":"count","op":"count_all"},{"name":"sum","op":"sum","field":"x"}]);
        let args=json!({"source":{"layerId":"source"},"target":{"layerId":"target"},"aggregations":aggregations});
        let result=call(&m,"spatial_join",&args).unwrap();
        assert_eq!(result["summary"]["analysis"]["aggregationFields"]["sum"],"sum_");
        let read=call(&m,"read_result",&json!({"resultId":result["resultId"]})).unwrap();
        assert_eq!(read["features"].as_array().unwrap().len(),2);
        assert_eq!(read["features"][0]["properties"]["sum"],99);
        assert_eq!(read["features"][0]["properties"]["sum_"].as_f64(),Some(5.0));
        assert_eq!(read["features"][0]["properties"]["count"],2);
        assert_eq!(read["features"][1]["properties"]["count"],0);
        assert!(read["features"][1]["properties"]["sum_"].is_null());
        assert_eq!(read["features"][0]["geometry"],source["features"][0]["geometry"]);
        call(&m,"publish_result",&json!({"resultId":result["resultId"],"name":"关联统计"})).unwrap();
        assert_eq!(m.inner.lock().unwrap().queue[0].features[0],read["features"][0]);
        assert_eq!(m.inner.lock().unwrap().layers[0].value(),source);
        assert_eq!(m.inner.lock().unwrap().layers[1].value(),target);
        let count=m.inner.lock().unwrap().results.len();
        for invalid in [json!([]),json!([{"name":"x","op":"eval","field":"x"}]),json!([{"name":"x","op":"count_all","path":"arbitrary"}])] {
            let mut args=args.clone();args["aggregations"]=invalid;
            assert!(call(&m,"spatial_join",&args).is_err());
        }
        assert_eq!(m.inner.lock().unwrap().results.len(),count);
    }
    #[test]
    fn statistics_reports_page_rows_and_reject_vector_publication_or_sources() {
        let m=GisMcp::default();
        let features:Vec<_>=(0..205).map(|n|json!({"type":"Feature","geometry":{"type":"Point","coordinates":[116,39,17]},"properties":{"g":n,"x":n}})).collect();
        let layer=json!({"id":"stats","name":"stats","features":features});
        m.inner.lock().unwrap().layers.push(LayerSnapshot::from_value(layer.clone()).unwrap());
        let metrics=json!([{"name":"count","op":"count_all"},{"name":"sum","op":"sum","field":"x"}]);
        let args=json!({"source":{"layerId":"stats"},"groupBy":"g","metrics":metrics});
        let report=call(&m,"field_statistics",&args).unwrap();
        assert_eq!(report["featureCount"],0);
        assert_eq!(report["summary"]["type"],"table");
        assert_eq!(report["summary"]["rowCount"],205);
        assert_eq!(report["summary"]["rows"].as_array().unwrap().len(),100);
        assert_eq!(report["summary"]["rowsTruncated"],true);
        let mut rows=Vec::new();
        let mut offset=json!(0);
        loop {
            let page=call(&m,"read_result",&json!({"resultId":report["resultId"],"offset":offset})).unwrap();
            assert_eq!(page["resultKind"],"rows");assert_eq!(page["total"],205);
            assert!(page.get("features").is_none());assert!(page["summary"].get("rows").is_none());
            assert!(page["rows"].as_array().unwrap().len()<=100);
            assert!(serde_json::to_vec(&page).unwrap().len()<=512*1024);
            rows.extend(page["rows"].as_array().unwrap().iter().cloned());
            offset=page["nextOffset"].clone();if offset.is_null() {break;}
        }
        assert_eq!(rows.len(),205);
        assert_eq!(rows.iter().map(|r|r["values"]["sum"].as_f64().unwrap()).sum::<f64>(),20910.0);
        assert!(call(&m,"publish_result",&json!({"resultId":report["resultId"],"name":"table"})).unwrap_err().contains("报告"));
        assert!(call(&m,"layer_summary",&json!({"source":{"resultId":report["resultId"]}})).is_err());
        assert!(m.inner.lock().unwrap().queue.is_empty());
        let count=m.inner.lock().unwrap().results.len();
        assert!(call(&m,"field_statistics",&json!({"source":{"layerId":"stats"},"metrics":[{"name":"x","op":"sum","field":"x","sql":"1"}]})).is_err());
        assert_eq!(m.inner.lock().unwrap().results.len(),count);
        assert_eq!(m.inner.lock().unwrap().layers[0].value(),layer);
        let mut changed=layer;changed["features"][0]["properties"]["x"]=json!(999);
        m.inner.lock().unwrap().layers[0]=LayerSnapshot::from_value(changed).unwrap();
        assert_eq!(call(&m,"read_result",&json!({"resultId":report["resultId"]})).unwrap()["stale"],true);
        m.inner.lock().unwrap().results.get_mut(report["resultId"].as_str().unwrap()).unwrap().created=Instant::now()-Duration::from_secs(1801);
        assert!(call(&m,"read_result",&json!({"resultId":report["resultId"]})).is_err());
    }
    #[test]
    fn table_previews_and_pages_respect_byte_budgets_and_cancelled_cache() {
        let rows:Vec<_>=(0..205).map(|n|json!({"group":{"type":"string","value":"中".repeat(5000)},"values":{"n":n}})).collect();
        let summary=json!({"type":"table","groupCount":205,"rows":rows});
        let compact=compact_summary(&summary);
        assert_eq!(compact["rowCount"],205);assert_eq!(compact["rowsTruncated"],true);
        assert!(compact["rows"].as_array().unwrap().len()<100);
        assert!(serde_json::to_vec(&compact).unwrap().len()<512*1024);
        let mut meta=compact;meta.as_object_mut().unwrap().remove("rows");
        let result=page(summary["rows"].as_array().unwrap(),&json!({"offset":0,"limit":100}),json!({"summary":meta}),"rows").unwrap();
        assert!(result["returnedCount"].as_u64().unwrap()>0);
        assert_eq!(result["nextOffset"],result["returnedCount"]);
        assert!(serde_json::to_vec(&result).unwrap().len()<=512*1024);
        let m=GisMcp::default();
        let runtime=crate::analysis_runtime::AnalysisRuntime::new(1,Duration::from_secs(10));
        let guard=runtime.start("stats-test","cancel").unwrap();
        let result=guard.run(||{runtime.cancel("stats-test","cancel");cache(&m,vec![],summary,vec![],0,false)});
        assert!(result.is_err());assert!(m.inner.lock().unwrap().results.is_empty());
    }
    #[test]
    fn attribute_extract_schema_cache_publication_and_freshness() {
        let m=GisMcp::default();
        let first=json!({"type":"Feature","id":"a","geometry":{"type":"Point","coordinates":[116,39,17]},"properties":{"area":150,"kind":"住宅"}});
        let second=json!({"type":"Feature","id":"b","geometry":{"type":"Point","coordinates":[117,39,18]},"properties":{"area":50,"kind":"住宅"}});
        let layer=json!({"id":"attributes","name":"attributes","features":[first,second]});
        m.inner.lock().unwrap().layers.push(LayerSnapshot::from_value(layer.clone()).unwrap());
        let condition=json!({"all":[{"field":"area","op":"gt","value":100},{"field":"kind","op":"eq","value":"住宅"}]});
        let tool=definitions().into_iter().find(|t| t["name"]=="extract_by_attribute").unwrap();
        let args=json!({"source":{"layerId":"attributes"},"condition":condition});
        assert!(validate(&args,&tool["inputSchema"]).is_ok());
        let result=call(&m,"extract_by_attribute",&args).unwrap();
        assert_eq!(result["featureCount"],1);
        let read=call(&m,"read_result",&json!({"resultId":result["resultId"]})).unwrap();
        assert_eq!(read["features"],json!([first]));
        call(&m,"publish_result",&json!({"resultId":result["resultId"],"name":"属性提取"})).unwrap();
        assert_eq!(m.inner.lock().unwrap().queue[0].features[0],first);
        let count=m.inner.lock().unwrap().results.len();
        assert!(call(&m,"extract_by_attribute",&json!({"source":{"layerId":"attributes"},"condition":{"field":"area","op":"gt","value":"100"}})).is_err());
        assert!(call(&m,"extract_by_attribute",&json!({"source":{"layerId":"attributes"},"condition":{"field":"area","op":"eq","value":100,"script":"ignored"}})).is_err());
        let leaf=json!({"field":"area","op":"gt","value":0});
        assert!(call(&m,"extract_by_attribute",&json!({"source":{"layerId":"attributes"},"condition":{"all":[{"all":vec![leaf.clone();17]},{"all":vec![leaf;16]}]}})).is_err());
        assert_eq!(m.inner.lock().unwrap().results.len(),count);
        let empty=call(&m,"extract_by_attribute",&json!({"source":{"layerId":"attributes"},"condition":{"field":"area","op":"gt","value":1000}})).unwrap();
        assert_eq!(empty["featureCount"],0);
        assert_eq!(m.inner.lock().unwrap().layers[0].value(),layer);
        let mut changed=layer; changed["features"][0]["properties"]["area"]=json!(99);
        m.inner.lock().unwrap().layers[0]=LayerSnapshot::from_value(changed).unwrap();
        assert_eq!(call(&m,"read_result",&json!({"resultId":result["resultId"]})).unwrap()["stale"],true);
        assert!(call(&m,"extract_by_attribute",&json!({"source":{"resultId":result["resultId"]},"condition":{"field":"area","op":"gt","value":0}})).is_err());
        assert!(call(&m,"publish_result",&json!({"resultId":result["resultId"],"name":"过期结果"})).is_err());
    }
    #[test]
    fn resolved_sources_preserve_bbox_target_exclusion() {
        let m=GisMcp::default();
        let layer=json!({"id":"point","name":"point","features":[{"type":"Feature","geometry":{"type":"Point","coordinates":[0,0]},"properties":{}}]});
        m.inner.lock().unwrap().layers.push(LayerSnapshot::from_value(layer).unwrap());
        assert!(call(&m,"spatial_query",&json!({"source":{"layerId":"point"},"target":{"layerId":"point"},"bbox":[-1,-1,1,1]})).unwrap_err().contains("二选一"));
        assert!(m.inner.lock().unwrap().results.is_empty());
        assert!(call(&m,"spatial_query",&json!({"source":{"layerId":"point"},"bbox":[-1,-1,1,1]})).is_ok());
    }
    #[test]
    fn result_source_schema_and_chain_are_validated() {
        let m = GisMcp::default();
        let layer = json!({"id":"point","name":"point","features":[{"type":"Feature","geometry":{"type":"Point","coordinates":[116.,39.]},"properties":{}}]});
        m.inner.lock().unwrap().layers.push(LayerSnapshot::from_value(layer).unwrap());
        let buffer = call(
            &m,
            "buffer",
            &json!({"source":{"layerId":"point"},"distanceMeters":100.}),
        )
        .unwrap();
        let next = call(
            &m,
            "buffer",
            &json!({"source":{"resultId":buffer["resultId"]},"distanceMeters":10.}),
        )
        .unwrap();
        assert_eq!(next["featureCount"], 1);
        assert!(call(
            &m,
            "buffer",
            &json!({"source":{"resultId":buffer["resultId"],"path":"bad"},"distanceMeters":10.})
        )
        .is_err());
        { let mut i = m.inner.lock().unwrap();
          let mut changed = i.layers[0].value();
          changed["features"][0]["geometry"]["coordinates"] = json!([117., 39.]);
          i.layers[0] = LayerSnapshot::from_value(changed).unwrap(); }
        assert!(call(
            &m,
            "buffer",
            &json!({"source":{"resultId":buffer["resultId"]},"distanceMeters":10.})
        )
        .is_err());
    }
    #[test]
    fn revocation_prevents_inflight_cache_and_bounds_audit() {
        let m = GisMcp::default();
        m.shutdown();
        assert!(cache(&m, vec![], json!({}), vec![], 0, true).is_err());
        for _ in 0..220 {
            m.log("secret-in-tool-name", false);
        }
        let i = m.inner.lock().unwrap();
        assert_eq!(i.audit.len(), 200);
        assert!(!i
            .audit
            .iter()
            .any(|v| v.to_string().contains("secret-in-tool-name")));
    }
    #[test]
    fn rejects_unknown_and_limits() {
        assert!(call(&GisMcp::default(), "shell", &json!({})).is_err());
        assert!(call(
            &GisMcp::default(),
            "list_layers",
            &json!({"token":"secret"})
        )
        .is_err());
        assert!(validate(&json!({"limit":101}), &definitions()[2]["inputSchema"]).is_err());
    }
    #[test]
    fn publication_is_independent_idempotent_and_fresh() {
        let m = GisMcp::default();
        let layer = json!({"id":"a","name":"a","features":[]});
        m.inner.lock().unwrap().layers.push(LayerSnapshot::from_value(layer.clone()).unwrap());
        let c = cache(
            &m,
            vec![],
            json!({}),
            vec![("a".into(), fingerprint(&layer))],
            0,
            true,
        )
        .unwrap();
        let args = json!({"resultId":c["resultId"],"name":"new"});
        call(&m, "publish_result", &args).unwrap();
        call(&m, "publish_result", &args).unwrap();
        assert_eq!(m.inner.lock().unwrap().queue.len(), 1);
        { let mut i = m.inner.lock().unwrap();
          let mut changed = i.layers[0].value();
          changed["features"] = json!([{"type":"Feature"}]);
          i.layers[0] = LayerSnapshot::from_value(changed).unwrap(); }
        assert!(call(&m, "publish_result", &args).is_err());
    }
    #[tokio::test]
    async fn http_checks_auth_origin_and_initializes() {
        let m = GisMcp::default();
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = l.local_addr().unwrap();
        {
            let mut i = m.inner.lock().unwrap();
            i.endpoint = Some(format!("http://{address}/mcp"));
            i.token = Some("test-secret".into());
        }
        let h = tokio::spawn(async move { axum::serve(l, router(m, 0)).await.unwrap() });
        async fn request(address: std::net::SocketAddr, headers: &str) -> String {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let body = r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#;
            let mut s = tokio::net::TcpStream::connect(address).await.unwrap();
            s.write_all(format!("POST /mcp HTTP/1.1\r\nHost: {address}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).await.unwrap();
            out
        }
        assert!(request(address, "").await.contains("401"));
        assert!(request(
            address,
            "Authorization: Bearer test-secret\r\nOrigin: https://evil.test\r\n"
        )
        .await
        .contains("403"));
        assert!(request(address, "Authorization: Bearer test-secret\r\n")
            .await
            .contains("2025-11-25"));
        h.abort();
    }
    #[test]
    fn constant_time_compare_and_single_pass_snapshot_match_exact_metrics() {
        assert!(ct_eq(b"Bearer secret-1", b"Bearer secret-1"));
        assert!(!ct_eq(b"Bearer secret-1", b"Bearer secret-2"));
        assert!(!ct_eq(b"Bearer secret-1", b"Bearer secret"));
        let layer = json!({
            "id": "layer-1",
            "name": "测试图层",
            "features": [{"type":"Feature","id":"1","geometry":{"type":"Point","coordinates":[116.4,39.9]},"properties":{"a":1}}]
        });
        let expected_bytes = crate::bounded_json_size(&layer, 100 * 1024 * 1024).unwrap();
        let expected_version = fingerprint(&layer);
        let snap = LayerSnapshot::from_value(layer).unwrap();
        assert_eq!(snap.bytes, expected_bytes);
        assert_eq!(snap.version, expected_version);
    }

    #[test]
    fn phase1a_adaptive_budget_chinese_discovery_revision_idempotency_and_session_isolation() {
        // 1. Adaptive 模式工具定义硬预算 <= 12 KiB
        let adaptive_bytes = serde_json::to_vec(mcp_v2::adaptive_definitions()).unwrap().len();
        assert!(adaptive_bytes <= 12 * 1024, "adaptive schema too large: {adaptive_bytes}");

        // 2. 中文检索 + zgis_call + 默认 sampleLimit=0 分析响应 <= 8 KiB
        let m = GisMcp::default();
        let big_layer = json!({
            "id": "roads",
            "name": "道路",
            "features": (0..50).map(|i| json!({
                "type": "Feature",
                "geometry": {"type": "Point", "coordinates": [114.3 + i as f64 * 0.001, 30.5]},
                "properties": {"name": format!("道路-{i}"), "note": "x".repeat(512)}
            })).collect::<Vec<_>>()
        });
        sync_workspace(&m, vec![big_layer], Some("roads".into()), false, vec![]).unwrap();
        let ctx = call(&m, "zgis_context", &json!({"query": "做500米缓冲区", "budgetBytes": 8192})).unwrap();
        assert_eq!(ctx["workspaceRevision"], 1);
        assert!(serde_json::to_vec(&ctx).unwrap().len() <= 8192);
        let suggested = ctx["suggestedTools"].as_array().unwrap();
        assert_eq!(suggested[0]["name"], "buffer");
        assert!(suggested[0].get("inputSchema").is_some());

        // 增量 sinceRevision 命中返回 unchanged
        let unchanged = call(&m, "zgis_context", &json!({"sinceRevision": 1})).unwrap();
        assert_eq!(unchanged["unchanged"], true);

        // 通过 zgis_call 执行分析，验证默认响应 <= 8 KiB 且带 idempotencyKey 重放
        let buf1 = call_expected_session(
            &m,
            "zgis_call",
            &json!({
                "tool": "buffer",
                "arguments": {"source": {"layerId": "roads"}, "distanceMeters": 500},
                "ifRevision": 1,
                "idempotencyKey": "buf-k1"
            }),
            0,
            "sess-a",
        )
        .unwrap();
        assert!(serde_json::to_vec(&buf1).unwrap().len() <= 8 * 1024);
        assert_eq!(buf1["sample"].as_array().unwrap().len(), 0);
        assert_eq!(buf1["featureCount"], 50);

        let buf1_replay = call_expected_session(
            &m,
            "zgis_call",
            &json!({
                "tool": "buffer",
                "arguments": {"source": {"layerId": "roads"}, "distanceMeters": 500},
                "ifRevision": 1,
                "idempotencyKey": "buf-k1"
            }),
            0,
            "sess-a",
        )
        .unwrap();
        assert_eq!(buf1_replay["replayed"], true);
        assert_eq!(buf1_replay["resultId"], buf1["resultId"]);

        // 同键异参报 IDEMPOTENCY_CONFLICT
        let conflict = call_expected_session(
            &m,
            "zgis_call",
            &json!({
                "tool": "buffer",
                "arguments": {"source": {"layerId": "roads"}, "distanceMeters": 100},
                "idempotencyKey": "buf-k1"
            }),
            0,
            "sess-a",
        )
        .unwrap_err();
        assert!(conflict.starts_with("IDEMPOTENCY_CONFLICT:"));

        // 版本不匹配报 REVISION_CONFLICT
        let rev_err = call_expected_session(
            &m,
            "zgis_call",
            &json!({"tool": "list_layers", "arguments": {}, "ifRevision": 999}),
            0,
            "sess-a",
        )
        .unwrap_err();
        assert!(rev_err.starts_with("REVISION_CONFLICT:"));

        // 会话隔离：sess-b 不可读写 sess-a 的缓存结果
        assert!(call_expected_session(
            &m,
            "zgis_read",
            &json!({"resultId": buf1["resultId"]}),
            0,
            "sess-b",
        )
        .is_err());
        let read_a = call_expected_session(
            &m,
            "zgis_read",
            &json!({"resultId": buf1["resultId"], "limit": 2}),
            0,
            "sess-a",
        )
        .unwrap();
        assert_eq!(read_a["returnedCount"], 2);
        assert!(read_a["features"][0].get("geometry").is_none(), "zgis_read defaults includeGeometry=false");
    }

    #[tokio::test]
    async fn dynamic_port_fallback_and_health_and_mode_header_work() {
        let blocker = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let occupied = blocker.local_addr().unwrap().to_string();
        let m = GisMcp::default();
        m.enable_preferred(&occupied, false).await.unwrap();
        let (endpoint, token) = m.access().unwrap();
        assert!(!endpoint.contains(&occupied), "should fall back to ephemeral port");
        let health_url = format!("{}/health", endpoint);
        let client = reqwest::Client::builder().timeout(Duration::from_secs(5)).build().unwrap();
        let health_text = client.get(&health_url).send().await.unwrap().text().await.unwrap();
        let health: Value = serde_json::from_str(&health_text).unwrap();
        assert_eq!(health["ok"], true);
        assert_eq!(health["mode"], "adaptive");

        // X-Zgis-Mcp-Mode: full 返回全量 33 工具
        let full_text = client
            .post(&endpoint)
            .bearer_auth(&token)
            .header("x-zgis-mcp-mode", "full")
            .header("content-type", "application/json")
            .body(json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}).to_string())
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let full_resp: Value = serde_json::from_str(&full_text).unwrap();
        assert_eq!(full_resp["result"]["tools"].as_array().unwrap().len(), 42);
        m.disable().await;
    }

    #[test]
    fn phase1b_batch_pipeline_with_fix_buffer_clip_calc_and_atomic_rollback() {
        let m = GisMcp::default();
        // 含蝴蝶结自交面的多边形图层 + 点图层
        let polys = json!({
            "id": "zones",
            "name": "分区",
            "features": [{
                "type": "Feature",
                "geometry": {"type": "Polygon", "coordinates": [[[114.0, 30.0], [114.02, 30.02], [114.02, 30.0], [114.0, 30.02], [114.0, 30.0]]]},
                "properties": {"zone": "A"}
            }]
        });
        let pois = json!({
            "id": "pois",
            "name": "兴趣点",
            "features": [
                {"type": "Feature", "geometry": {"type": "Point", "coordinates": [114.005, 30.005, 12.5]}, "properties": {"name": "站1", "val": 10}},
                {"type": "Feature", "geometry": {"type": "Point", "coordinates": [115.0, 31.0, 8.0]}, "properties": {"name": "远点", "val": 20}}
            ]
        });
        sync_workspace(&m, vec![polys, pois], Some("pois".into()), false, vec![]).unwrap();

        // 1. dryRun 预检零副作用
        let batch_args = json!({
            "steps": [
                {"id": "s1", "tool": "fix_geometries", "args": {"source": {"layerId": "zones"}}},
                {"id": "s2", "tool": "buffer", "args": {"source": {"resultId": {"$ref": "s1.resultId"}}, "distanceMeters": 500}},
                {"id": "s3", "tool": "clip", "args": {"source": {"layerId": "pois"}, "target": {"resultId": {"$ref": "s2.resultId"}}}},
                {"id": "s4", "tool": "calculate_field", "args": {"source": {"resultId": {"$ref": "s3.resultId"}}, "outputField": "score", "expression": "[val] * 2 + 5"}},
                {"id": "s5", "tool": "publish_result", "args": {"resultId": {"$ref": "s4.resultId"}, "name": "管道结果"}}
            ],
            "capture": "final",
            "dryRun": true,
            "ifRevision": 1
        });
        let dry = call(&m, "zgis_batch", &batch_args).unwrap();
        assert_eq!(dry["dryRun"], true);
        assert_eq!(dry["valid"], true);
        assert_eq!(dry["stepCount"], 5);
        assert!(m.inner.lock().unwrap().results.is_empty());
        assert!(m.inner.lock().unwrap().queue.is_empty());

        // 2. 真实运行 5 步管道：中间临时缓存自动回收，末步发布成功
        let mut run_args = batch_args.clone();
        run_args["dryRun"] = json!(false);
        run_args["idempotencyKey"] = json!("batch-k1");
        let done = call(&m, "zgis_batch", &run_args).unwrap();
        assert_eq!(done["completedSteps"], 5);
        assert_eq!(done["rolledBack"], false);
        assert_eq!(done["finalResult"]["published"], true);
        // capture=final 自动释放 s1/s2/s3 中间缓存，最多仅留末步引用
        assert!(m.inner.lock().unwrap().results.len() <= 1);
        assert_eq!(m.inner.lock().unwrap().queue.len(), 1);
        {
            let guard = m.inner.lock().unwrap();
            let published = &guard.queue[0];
            assert_eq!(published.features.len(), 1);
            assert_eq!(published.features[0]["properties"]["score"].as_f64(), Some(25.0));
            assert_eq!(published.features[0]["geometry"]["coordinates"][2], json!(12.5));
        }

        // 3. 原子回滚验证：第 2 步故意失败时，第 1 步发布的图层与缓存必须全部回滚
        let before_rev = m.inner.lock().unwrap().workspace_revision;
        let before_queue = m.inner.lock().unwrap().queue.len();
        let fail_batch = json!({
            "steps": [
                {"id": "a1", "tool": "centroid", "args": {"source": {"layerId": "pois"}}},
                {"id": "a2", "tool": "publish_result", "args": {"resultId": {"$ref": "a1.resultId"}, "name": "应被回滚"}},
                {"id": "a3", "tool": "buffer", "args": {"source": {"layerId": "nonexistent"}, "distanceMeters": 10}}
            ],
            "atomic": true
        });
        let err = call(&m, "zgis_batch", &fail_batch).unwrap_err();
        assert!(err.starts_with("BATCH_STEP_FAILED:"));
        assert_eq!(m.inner.lock().unwrap().queue.len(), before_queue);
        assert_eq!(m.inner.lock().unwrap().workspace_revision, before_rev);
    }
}

#[cfg(test)]
mod analysis_contract_tests {
    #[test]
    fn public_analysis_schemas_keep_the_baseline() {
        let baseline: serde_json::Value = serde_json::from_str(include_str!("../../crates/spatial-core/tool-contract-baseline.json")).unwrap();
        let definitions=super::analysis_definitions();
        let mut existing: Vec<_> = definitions.iter().filter(|tool| baseline.as_array().unwrap().iter().any(|old| old["name"]==tool["name"])).cloned().collect();
        let join=existing.iter_mut().find(|tool|tool["name"]=="spatial_join").unwrap();
        assert_eq!(join["inputSchema"]["properties"]["aggregations"],spatial_core::registry::Parameter::Metrics.schema());
        assert!(!join["inputSchema"]["required"].as_array().unwrap().iter().any(|p|p=="aggregations"));
        join["inputSchema"]["properties"].as_object_mut().unwrap().remove("aggregations");
        assert_eq!(serde_json::json!(existing), baseline);
        let new: Vec<_> = definitions.iter().filter(|tool| !baseline.as_array().unwrap().iter().any(|old| old["name"]==tool["name"])).map(|tool| tool["name"].as_str().unwrap()).collect();
        assert_eq!(new, ["extract_by_attribute","field_statistics","calculate_field","fix_geometries","union","table_join","split_by_attribute"]);
    }
}
