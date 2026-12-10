//! Phase 1C 桌面界面控制桥接 (`UiControlHub`) 与 L3 磁盘写入单次确认门禁 (`L3ConfirmGate`)。
//!
//! - `UiControlHub`: 负责向桌面前端派发 L1/L2 控制指令事件 (`zgis-mcp-ui-command`) 并异步等待 `gis_mcp_ui_ack` 回执（15 秒超时）。
//! - `L3ConfirmGate`: 零会话白名单，每次 L3 磁盘写入均须通过桌面顶部确认条 (`zgis-l3-confirm-update`) 由用户显式批准；
//!   最多 5 条并发待确认、120 秒 TTL、单次消费、关闭应用时统一安全取消。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
#[cfg(not(test))]
use tauri::Emitter;
use tokio::sync::oneshot;

pub const UI_COMMAND_EVENT: &str = "zgis-mcp-ui-command";
pub const L3_CONFIRM_UPDATE_EVENT: &str = "zgis-l3-confirm-update";

pub const DEFAULT_UI_ACK_TIMEOUT: Duration = Duration::from_secs(15);
pub const DEFAULT_L3_CONFIRM_TTL: Duration = Duration::from_secs(120);
pub const MAX_PENDING_L3_REQUESTS: usize = 5;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpUiCommand {
    pub request_id: String,
    pub tool: String,
    pub level: String,
    pub summary: String,
    pub payload: Value,
}

#[derive(Clone, Debug)]
pub struct UiAck {
    pub ok: bool,
    pub result: Option<Value>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingL3Action {
    pub request_id: String,
    pub session_id: String,
    pub tool: String,
    pub title: String,
    pub target_path: String,
    pub format: String,
    pub summary: String,
    pub file_count: usize,
    pub estimated_bytes: usize,
    pub overwrite_warning: bool,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
}

#[derive(Clone, Debug)]
pub struct L3RequestInput {
    pub session_id: String,
    pub tool: String,
    pub title: String,
    pub target_path: String,
    pub format: String,
    pub summary: String,
    pub file_count: usize,
    pub estimated_bytes: usize,
    pub overwrite_warning: bool,
}

#[cfg(test)]
type UiTestHook = std::sync::Arc<dyn Fn(McpUiCommand) + Send + Sync>;
#[cfg(test)]
type L3RequestHook = std::sync::Arc<dyn Fn(PendingL3Action) + Send + Sync>;
#[cfg(test)]
type L3UpdateHook = std::sync::Arc<dyn Fn(Vec<PendingL3Action>) + Send + Sync>;

#[derive(Default)]
struct UiHubState {
    pending: HashMap<String, oneshot::Sender<UiAck>>,
    closed: bool,
}

pub struct UiControlHub {
    #[cfg(not(test))]
    app_handle: Mutex<Option<tauri::AppHandle>>,
    state: Mutex<UiHubState>,
    #[cfg(test)]
    test_hook: Mutex<Option<UiTestHook>>,
    #[cfg(test)]
    timeout_override: Mutex<Option<Duration>>,
}

impl Default for UiControlHub {
    fn default() -> Self {
        Self {
            #[cfg(not(test))]
            app_handle: Mutex::new(None),
            state: Mutex::new(UiHubState::default()),
            #[cfg(test)]
            test_hook: Mutex::new(None),
            #[cfg(test)]
            timeout_override: Mutex::new(None),
        }
    }
}

impl UiControlHub {
    pub fn attach_app_handle(
        &self,
        #[cfg_attr(test, allow(unused_variables))] app: tauri::AppHandle,
    ) {
        #[cfg(not(test))]
        {
            let mut guard = self.app_handle.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(app);
        }
    }

    #[cfg(not(test))]
    pub fn app_handle(&self) -> Option<tauri::AppHandle> {
        self.app_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    #[cfg(test)]
    pub fn set_test_hook(&self, hook: Option<UiTestHook>) {
        let mut guard = self.test_hook.lock().unwrap_or_else(|e| e.into_inner());
        *guard = hook;
    }

    #[cfg(test)]
    pub fn set_timeout_override(&self, timeout: Option<Duration>) {
        let mut guard = self
            .timeout_override
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = timeout;
    }

    fn effective_timeout(&self) -> Duration {
        #[cfg(test)]
        if let Some(custom) = *self
            .timeout_override
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        {
            return custom;
        }
        DEFAULT_UI_ACK_TIMEOUT
    }

    pub async fn send_command(
        &self,
        tool: &str,
        level: &str,
        summary: String,
        payload: Value,
    ) -> Result<Value, String> {
        #[cfg(not(test))]
        let app = self.app_handle();
        #[cfg(test)]
        let hook = self
            .test_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();

        #[cfg(not(test))]
        if app.is_none() {
            return Err("UI_CONTROL_UNAVAILABLE: 桌面窗口未就绪，无法执行界面控制操作".into());
        }
        #[cfg(test)]
        if hook.is_none() {
            return Err("UI_CONTROL_UNAVAILABLE: 桌面窗口未就绪，无法执行界面控制操作".into());
        }

        let request_id = uuid::Uuid::new_v4().to_string();
        let command = McpUiCommand {
            request_id: request_id.clone(),
            tool: tool.to_owned(),
            level: level.to_owned(),
            summary,
            payload,
        };

        let (tx, rx) = oneshot::channel();
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.closed {
                return Err("UI_CONTROL_UNAVAILABLE: 桌面窗口已关闭，界面控制已取消".into());
            }
            state.pending.insert(request_id.clone(), tx);
        }

        struct PendingUiGuard<'a> {
            hub: &'a UiControlHub,
            request_id: String,
            armed: bool,
        }
        impl Drop for PendingUiGuard<'_> {
            fn drop(&mut self) {
                if self.armed {
                    self.hub
                        .state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .pending
                        .remove(&self.request_id);
                }
            }
        }
        let mut guard = PendingUiGuard {
            hub: self,
            request_id: request_id.clone(),
            armed: true,
        };

        #[cfg(test)]
        if let Some(callback) = hook {
            callback(command);
        }

        #[cfg(not(test))]
        if let Some(handle) = app {
            if handle.emit(UI_COMMAND_EVENT, &command).is_err() {
                drop(guard);
                return Err("UI_CONTROL_UNAVAILABLE: 桌面窗口未就绪，无法执行界面控制操作".into());
            }
        }

        let timeout = self.effective_timeout();
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(ack)) => {
                guard.armed = false;
                if ack.ok {
                    Ok(ack.result.unwrap_or_else(|| json!({ "ok": true })))
                } else {
                    Err(ack
                        .error
                        .filter(|msg| !msg.trim().is_empty())
                        .unwrap_or_else(|| "桌面界面执行失败".into()))
                }
            }
            Ok(Err(_)) => {
                guard.armed = false;
                Err("UI_CONTROL_UNAVAILABLE: 桌面窗口已关闭，界面控制已取消".into())
            }
            Err(_) => {
                drop(guard);
                Err("UI_CONTROL_TIMEOUT: 桌面界面控制响应超时".into())
            }
        }
    }

    pub fn resolve_ack(
        &self,
        request_id: &str,
        ok: bool,
        result: Option<Value>,
        error: Option<String>,
    ) -> bool {
        let sender = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.pending.remove(request_id)
        };
        if let Some(tx) = sender {
            let _ = tx.send(UiAck { ok, result, error });
            true
        } else {
            false
        }
    }

    pub fn cancel_pending(&self) {
        let drained: Vec<_> = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.pending.drain().collect()
        };
        drop(drained);
    }

    pub fn shutdown(&self) {
        let drained: Vec<_> = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            state.pending.drain().collect()
        };
        drop(drained);
        #[cfg(not(test))]
        {
            let mut handle = self.app_handle.lock().unwrap_or_else(|e| e.into_inner());
            *handle = None;
        }
    }
}

struct PendingL3Entry {
    action: PendingL3Action,
    tx: oneshot::Sender<bool>,
    deadline: Instant,
}

#[derive(Default)]
struct L3GateState {
    entries: Vec<PendingL3Entry>,
    closed: bool,
}

pub struct L3ConfirmGate {
    #[cfg(not(test))]
    app_handle: Mutex<Option<tauri::AppHandle>>,
    state: Mutex<L3GateState>,
    #[cfg(test)]
    on_request_hook: Mutex<Option<L3RequestHook>>,
    #[cfg(test)]
    on_update_hook: Mutex<Option<L3UpdateHook>>,
    #[cfg(test)]
    ttl_override: Mutex<Option<Duration>>,
    #[cfg(test)]
    require_window_in_test: Mutex<bool>,
}

impl Default for L3ConfirmGate {
    fn default() -> Self {
        Self {
            #[cfg(not(test))]
            app_handle: Mutex::new(None),
            state: Mutex::new(L3GateState::default()),
            #[cfg(test)]
            on_request_hook: Mutex::new(None),
            #[cfg(test)]
            on_update_hook: Mutex::new(None),
            #[cfg(test)]
            ttl_override: Mutex::new(None),
            #[cfg(test)]
            require_window_in_test: Mutex::new(false),
        }
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

impl L3ConfirmGate {
    pub fn attach_app_handle(
        &self,
        #[cfg_attr(test, allow(unused_variables))] app: tauri::AppHandle,
    ) {
        #[cfg(not(test))]
        {
            let mut guard = self.app_handle.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(app);
        }
    }

    #[cfg(test)]
    pub fn set_on_request_hook(&self, hook: Option<L3RequestHook>) {
        let mut guard = self
            .on_request_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = hook;
    }

    #[cfg(test)]
    pub fn set_on_update_hook(&self, hook: Option<L3UpdateHook>) {
        let mut guard = self
            .on_update_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = hook;
    }

    #[cfg(test)]
    pub fn set_ttl_override(&self, ttl: Option<Duration>) {
        let mut guard = self.ttl_override.lock().unwrap_or_else(|e| e.into_inner());
        *guard = ttl;
    }

    #[cfg(test)]
    pub fn set_require_window_in_test(&self, required: bool) {
        let mut guard = self
            .require_window_in_test
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = required;
    }

    fn effective_ttl(&self) -> Duration {
        #[cfg(test)]
        if let Some(custom) = *self.ttl_override.lock().unwrap_or_else(|e| e.into_inner()) {
            return custom;
        }
        DEFAULT_L3_CONFIRM_TTL
    }

    fn emit_update(&self, list: Vec<PendingL3Action>) {
        #[cfg(not(test))]
        {
            let app = self
                .app_handle
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(handle) = app {
                let _ = handle.emit(L3_CONFIRM_UPDATE_EVENT, &list);
            }
        }
        #[cfg(test)]
        {
            let hook = self
                .on_update_hook
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(cb) = hook {
                cb(list);
            }
        }
    }

    fn prune_expired_locked(entries: &mut Vec<PendingL3Entry>, now: Instant) -> bool {
        let before = entries.len();
        entries.retain(|entry| now < entry.deadline);
        entries.len() != before
    }

    fn snapshot_locked(entries: &[PendingL3Entry]) -> Vec<PendingL3Action> {
        entries.iter().map(|entry| entry.action.clone()).collect()
    }

    pub fn list_pending(&self) -> Vec<PendingL3Action> {
        let (list, changed) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let changed = Self::prune_expired_locked(&mut state.entries, Instant::now());
            (Self::snapshot_locked(&state.entries), changed)
        };
        if changed {
            self.emit_update(list.clone());
        }
        list
    }

    pub fn decide(&self, request_id: &str, approve: bool) -> bool {
        let (removed, list, should_emit) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let pruned = Self::prune_expired_locked(&mut state.entries, Instant::now());
            let removed = state
                .entries
                .iter()
                .position(|entry| entry.action.request_id == request_id)
                .map(|pos| state.entries.remove(pos));
            let changed = pruned || removed.is_some();
            (removed, Self::snapshot_locked(&state.entries), changed)
        };
        if should_emit {
            self.emit_update(list);
        }
        if let Some(entry) = removed {
            let _ = entry.tx.send(approve);
            true
        } else {
            false
        }
    }

    /// 每次 L3 磁盘写入操作均须调用本方法，严格零会话白名单，必须由用户单次显式批准。
    pub async fn request_approval(&self, req: L3RequestInput) -> Result<(), String> {
        #[cfg(not(test))]
        {
            let has_app = self
                .app_handle
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some();
            if !has_app {
                return Err("UI_CONTROL_UNAVAILABLE: 桌面窗口未就绪，无法确认磁盘写入操作".into());
            }
        }
        #[cfg(test)]
        {
            let require_win = *self
                .require_window_in_test
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if require_win {
                return Err("UI_CONTROL_UNAVAILABLE: 桌面窗口未就绪，无法确认磁盘写入操作".into());
            }
        }

        let ttl = self.effective_ttl();
        let now = Instant::now();
        let created_at_ms = now_unix_ms();
        let expires_at_ms = created_at_ms.saturating_add(ttl.as_millis() as u64);
        let request_id = uuid::Uuid::new_v4().to_string();

        let action = PendingL3Action {
            request_id: request_id.clone(),
            session_id: req.session_id,
            tool: req.tool,
            title: req.title,
            target_path: req.target_path,
            format: req.format,
            summary: req.summary,
            file_count: req.file_count,
            estimated_bytes: req.estimated_bytes,
            overwrite_warning: req.overwrite_warning,
            created_at_ms,
            expires_at_ms,
        };

        let (tx, rx) = oneshot::channel();
        let snapshot_after_insert = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.closed {
                return Err("UI_CONTROL_UNAVAILABLE: 桌面窗口已关闭，无法确认磁盘写入操作".into());
            }
            let pruned = Self::prune_expired_locked(&mut state.entries, now);
            if state.entries.len() >= MAX_PENDING_L3_REQUESTS {
                let list = Self::snapshot_locked(&state.entries);
                drop(state);
                if pruned {
                    self.emit_update(list);
                }
                return Err(
                    "CONFIRM_QUEUE_FULL: 待确认的磁盘写入请求已达上限，请先处理当前确认条".into(),
                );
            }
            state.entries.push(PendingL3Entry {
                action: action.clone(),
                tx,
                deadline: now + ttl,
            });
            Self::snapshot_locked(&state.entries)
        };

        struct PendingL3Guard<'a> {
            gate: &'a L3ConfirmGate,
            request_id: String,
            armed: bool,
        }
        impl Drop for PendingL3Guard<'_> {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                let (removed, list) = {
                    let mut state = self.gate.state.lock().unwrap_or_else(|e| e.into_inner());
                    let before = state.entries.len();
                    state
                        .entries
                        .retain(|entry| entry.action.request_id != self.request_id);
                    let removed = state.entries.len() != before;
                    (removed, L3ConfirmGate::snapshot_locked(&state.entries))
                };
                if removed {
                    self.gate.emit_update(list);
                }
            }
        }
        let mut guard = PendingL3Guard {
            gate: self,
            request_id: request_id.clone(),
            armed: true,
        };

        self.emit_update(snapshot_after_insert);

        #[cfg(test)]
        {
            let hook = self
                .on_request_hook
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(cb) = hook {
                cb(action);
            }
        }

        match tokio::time::timeout(ttl, rx).await {
            Ok(Ok(true)) => {
                guard.armed = false;
                Ok(())
            }
            Ok(Ok(false)) => {
                guard.armed = false;
                Err("USER_REJECTED: 用户已拒绝本次磁盘写入操作".into())
            }
            Ok(Err(_)) => {
                guard.armed = false;
                Err("USER_REJECTED: 磁盘写入确认已取消，未写入任何文件".into())
            }
            Err(_) => {
                drop(guard);
                Err("CONFIRM_TIMEOUT: 磁盘写入确认已超时，未写入任何文件".into())
            }
        }
    }

    pub fn cancel_pending(&self) {
        let (drained, had_any) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let had_any = !state.entries.is_empty();
            let drained = std::mem::take(&mut state.entries);
            (drained, had_any)
        };
        drop(drained);
        if had_any {
            self.emit_update(Vec::new());
        }
    }

    pub fn shutdown(&self) {
        let (drained, had_any) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            let had_any = !state.entries.is_empty();
            let drained = std::mem::take(&mut state.entries);
            (drained, had_any)
        };
        drop(drained);
        if had_any {
            self.emit_update(Vec::new());
        }
        #[cfg(not(test))]
        {
            let mut handle = self.app_handle.lock().unwrap_or_else(|e| e.into_inner());
            *handle = None;
        }
    }
}

#[derive(Default)]
pub struct McpUiBridge {
    pub ui: UiControlHub,
    pub l3: L3ConfirmGate,
}

impl McpUiBridge {
    pub fn attach_app_handle(&self, app: tauri::AppHandle) {
        self.ui.attach_app_handle(app.clone());
        self.l3.attach_app_handle(app);
    }

    #[cfg(not(test))]
    pub fn app_handle(&self) -> Option<tauri::AppHandle> {
        self.ui.app_handle()
    }

    pub fn cancel_pending(&self) {
        self.ui.cancel_pending();
        self.l3.cancel_pending();
    }

    pub fn shutdown(&self) {
        self.ui.shutdown();
        self.l3.shutdown();
    }
}

#[tauri::command]
pub fn gis_mcp_ui_ack(
    mcp: tauri::State<'_, crate::gis_mcp::GisMcp>,
    request_id: String,
    ok: bool,
    result: Option<Value>,
    error: Option<String>,
) -> Result<bool, String> {
    Ok(mcp
        .ui_bridge()
        .ui
        .resolve_ack(&request_id, ok, result, error))
}

#[tauri::command]
pub fn gis_l3_pending_list(
    mcp: tauri::State<'_, crate::gis_mcp::GisMcp>,
) -> Result<Vec<PendingL3Action>, String> {
    Ok(mcp.ui_bridge().l3.list_pending())
}

#[tauri::command]
pub fn gis_l3_confirm_decide(
    mcp: tauri::State<'_, crate::gis_mcp::GisMcp>,
    request_id: String,
    approve: bool,
) -> Result<bool, String> {
    Ok(mcp.ui_bridge().l3.decide(&request_id, approve))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn sample_l3_input(idx: usize) -> L3RequestInput {
        L3RequestInput {
            session_id: format!("sess-{idx}"),
            tool: "export_layer".into(),
            title: format!("导出图层 {idx}"),
            target_path: format!("C:\\temp\\out_{idx}.geojson"),
            format: "geojson".into(),
            summary: format!("导出测试 {idx}"),
            file_count: 1,
            estimated_bytes: 1024,
            overwrite_warning: false,
        }
    }

    #[tokio::test]
    async fn ui_hub_unavailable_ack_error_timeout_and_shutdown() {
        assert_eq!(UI_COMMAND_EVENT, "zgis-mcp-ui-command");
        assert_eq!(L3_CONFIRM_UPDATE_EVENT, "zgis-l3-confirm-update");
        let hub = Arc::new(UiControlHub::default());
        // 1. No app handle & no test hook -> UI_CONTROL_UNAVAILABLE
        let err = hub
            .send_command("set_layer_visibility", "L1", "隐藏图层".into(), json!({}))
            .await
            .unwrap_err();
        assert!(err.starts_with("UI_CONTROL_UNAVAILABLE:"));

        // 2. Ack success via test hook
        let hub_ack = hub.clone();
        hub.set_test_hook(Some(Arc::new(move |cmd| {
            assert_eq!(cmd.tool, "set_layer_visibility");
            assert_eq!(cmd.level, "L1");
            assert!(hub_ack.resolve_ack(
                &cmd.request_id,
                true,
                Some(json!({"visible": false})),
                None,
            ));
            // Duplicate ack returns false
            assert!(!hub_ack.resolve_ack(&cmd.request_id, true, None, None));
        })));
        let res = hub
            .send_command(
                "set_layer_visibility",
                "L1",
                "隐藏图层".into(),
                json!({"layerId": "l1", "visible": false}),
            )
            .await
            .unwrap();
        assert_eq!(res["visible"], false);

        // 3. Ack error
        let hub_err = hub.clone();
        hub.set_test_hook(Some(Arc::new(move |cmd| {
            hub_err.resolve_ack(&cmd.request_id, false, None, Some("图层不存在".into()));
        })));
        let err = hub
            .send_command("rename_layer", "L1", "重命名".into(), json!({}))
            .await
            .unwrap_err();
        assert_eq!(err, "图层不存在");

        // 4. Timeout removes pending entry
        hub.set_test_hook(Some(Arc::new(|_cmd| {})));
        hub.set_timeout_override(Some(Duration::from_millis(50)));
        let err = hub
            .send_command("zoom_to_layer", "L1", "缩放".into(), json!({}))
            .await
            .unwrap_err();
        assert!(err.starts_with("UI_CONTROL_TIMEOUT:"));
        assert!(hub.state.lock().unwrap().pending.is_empty());

        // 5. Shutdown cancels in-flight request
        hub.set_timeout_override(Some(Duration::from_secs(5)));
        let hub_wait = hub.clone();
        let task = tokio::spawn(async move {
            hub_wait
                .send_command("set_basemap", "L1", "切换底图".into(), json!({}))
                .await
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        hub.shutdown();
        let cancel_err = task.await.unwrap().unwrap_err();
        assert!(cancel_err.starts_with("UI_CONTROL_UNAVAILABLE:"));
    }

    #[tokio::test]
    async fn l3_gate_enforces_single_use_queue_limit_rejection_timeout_and_shutdown() {
        let gate = Arc::new(L3ConfirmGate::default());
        let updates = Arc::new(Mutex::new(Vec::<usize>::new()));
        let updates_clone = updates.clone();
        gate.set_on_update_hook(Some(Arc::new(move |list| {
            updates_clone.lock().unwrap().push(list.len());
        })));

        // 1. Require-window check rejects when window is absent
        gate.set_require_window_in_test(true);
        let unavail = gate.request_approval(sample_l3_input(0)).await.unwrap_err();
        assert!(unavail.starts_with("UI_CONTROL_UNAVAILABLE:"));
        gate.set_require_window_in_test(false);

        // 2. Approval is single-use
        let gate_approve = gate.clone();
        gate.set_on_request_hook(Some(Arc::new(move |action| {
            assert_eq!(action.expires_at_ms - action.created_at_ms, 120_000);
            assert!(gate_approve.decide(&action.request_id, true));
            // Second decide on same requestId returns false
            assert!(!gate_approve.decide(&action.request_id, true));
        })));
        gate.request_approval(sample_l3_input(1)).await.unwrap();
        assert!(gate.list_pending().is_empty());

        // 2. Rejection returns USER_REJECTED
        let gate_reject = gate.clone();
        gate.set_on_request_hook(Some(Arc::new(move |action| {
            assert!(gate_reject.decide(&action.request_id, false));
        })));
        let err = gate.request_approval(sample_l3_input(2)).await.unwrap_err();
        assert!(err.starts_with("USER_REJECTED:"));

        // 3. Timeout removes pending entry and returns CONFIRM_TIMEOUT
        gate.set_on_request_hook(None);
        gate.set_ttl_override(Some(Duration::from_millis(50)));
        let err = gate.request_approval(sample_l3_input(3)).await.unwrap_err();
        assert!(err.starts_with("CONFIRM_TIMEOUT:"));
        assert!(gate.list_pending().is_empty());

        // 4. Bounded queue max 5; 6th rejects with CONFIRM_QUEUE_FULL; shutdown cancels all 5
        gate.set_ttl_override(Some(Duration::from_secs(10)));
        let mut handles = Vec::new();
        for idx in 0..MAX_PENDING_L3_REQUESTS {
            let g = gate.clone();
            handles.push(tokio::spawn(async move {
                g.request_approval(sample_l3_input(idx)).await
            }));
        }
        // Wait until all 5 are queued
        for _ in 0..40 {
            if gate.list_pending().len() == MAX_PENDING_L3_REQUESTS {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(gate.list_pending().len(), MAX_PENDING_L3_REQUESTS);

        let full_err = gate.request_approval(sample_l3_input(99)).await.unwrap_err();
        assert!(full_err.starts_with("CONFIRM_QUEUE_FULL:"));

        gate.shutdown();
        for h in handles {
            let res = h.await.unwrap();
            assert!(res.unwrap_err().starts_with("USER_REJECTED:"));
        }
        assert!(gate.list_pending().is_empty());
        assert!(!updates.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn dropping_five_l3_futures_immediately_frees_all_slots_and_shutdown_blocks_new_entries() {
        let gate = Arc::new(L3ConfirmGate::default());
        let observed_lens = Arc::new(Mutex::new(Vec::<usize>::new()));
        let lens_clone = observed_lens.clone();
        gate.set_on_update_hook(Some(Arc::new(move |list| {
            lens_clone.lock().unwrap().push(list.len());
        })));
        gate.set_ttl_override(Some(Duration::from_secs(120)));

        // Spawn 5 pending L3 approval futures (filling all 5 slots) and abort them
        let mut tasks = Vec::new();
        for idx in 0..MAX_PENDING_L3_REQUESTS {
            let g = gate.clone();
            tasks.push(tokio::spawn(async move {
                let _ = g.request_approval(sample_l3_input(idx)).await;
            }));
        }
        for _ in 0..50 {
            if gate.list_pending().len() == MAX_PENDING_L3_REQUESTS {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(gate.list_pending().len(), MAX_PENDING_L3_REQUESTS);

        // Drop all 5 futures immediately (simulating HTTP client disconnect)
        for handle in tasks {
            handle.abort();
            let _ = handle.await;
        }
        assert!(
            gate.list_pending().is_empty(),
            "dropping L3 futures must immediately release all 5 slots"
        );
        assert_eq!(
            observed_lens.lock().unwrap().last().copied(),
            Some(0),
            "zgis-l3-confirm-update must be emitted with empty list after drop"
        );

        // New requests succeed immediately (no 120s DoS)
        let gate_ok = gate.clone();
        gate.set_on_request_hook(Some(Arc::new(move |action| {
            assert!(gate_ok.decide(&action.request_id, true));
        })));
        gate.request_approval(sample_l3_input(42)).await.unwrap();

        // Dropping a UiControlHub send_command future also cleans up pending immediately
        let hub = Arc::new(UiControlHub::default());
        hub.set_test_hook(Some(Arc::new(|_cmd| {})));
        hub.set_timeout_override(Some(Duration::from_secs(60)));
        let hub_task = hub.clone();
        let ui_handle = tokio::spawn(async move {
            let _ = hub_task
                .send_command("zoom_to_layer", "L1", "缩放".into(), json!({}))
                .await;
        });
        for _ in 0..50 {
            if !hub.state.lock().unwrap().pending.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(hub.state.lock().unwrap().pending.len(), 1);
        ui_handle.abort();
        let _ = ui_handle.await;
        assert!(
            hub.state.lock().unwrap().pending.is_empty(),
            "dropping send_command future must immediately remove pending entry"
        );

        // Post-shutdown insertions are rejected atomically in both UiControlHub and L3ConfirmGate
        hub.shutdown();
        let hub_err = hub
            .send_command("set_basemap", "L1", "底图".into(), json!({}))
            .await
            .unwrap_err();
        assert!(hub_err.starts_with("UI_CONTROL_UNAVAILABLE:"));
        assert!(hub.state.lock().unwrap().pending.is_empty());

        gate.set_on_request_hook(None);
        gate.shutdown();
        let l3_err = gate.request_approval(sample_l3_input(99)).await.unwrap_err();
        assert!(l3_err.starts_with("UI_CONTROL_UNAVAILABLE:"));
        assert!(gate.list_pending().is_empty());
    }
}
