//! 4 大 AI 客户端安全一键托管配置、稳定桥接二进制同步与端到端握手自检。
//!
//! 设计铁律：
//! - 稳定桥接路径 `~/.zgis-mcp/bin/zgis-mcp(.exe)`，更新时按 SHA-256 跳过相同版本，
//!   Windows 下若目标被运行中的客户端锁定，利用 NTFS 允许重命名运行中 exe 的特性先改名为 `.old.<ts>` 再原子替换。
//! - 仅 `NotConfigured`、`Configured`、`Legacy` 允许写盘；`Conflict`、`Error`、`NotDetected` 严禁触碰目标文件。
//! - 修改任何已有配置文件前，必须先复制到同目录 `{file}.zgis-mcp-{YYYYMMDD-HHMMSS}-{ns}.bak`，
//!   再通过同目录临时文件 `sync_all` + 原子替换落盘。
//! - 所有文件系统与环境探测均通过 `OnboardingEnv` 注入，单元测试 100% 离线隔离，绝不触碰真实用户目录。

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::Manager;
use toml_edit::{DocumentMut, Item as TomlItem, Value as TomlValue};

const CODEX_BEGIN_MARKER: &str = "# BEGIN zGIS MCP (managed automatically)";
const CODEX_END_MARKER: &str = "# END zGIS MCP";
const SELF_TEST_TIMEOUT: Duration = Duration::from_secs(10);
const CLI_COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_CONFIG_BYTES: u64 = 16 * 1024 * 1024;
const MAX_STDERR_BYTES: usize = 4096;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ClientId {
    Codex,
    ClaudeCode,
    Antigravity,
    ClaudeDesktop,
}

impl ClientId {
    pub const ALL: [Self; 4] = [
        Self::Codex,
        Self::ClaudeCode,
        Self::Antigravity,
        Self::ClaudeDesktop,
    ];

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::ClaudeCode => "Claude Code",
            Self::Antigravity => "Antigravity",
            Self::ClaudeDesktop => "Claude Desktop",
        }
    }

    pub fn restart_hint(self) -> &'static str {
        match self {
            Self::Codex => "重新打开或新建 Codex 会话后即生效。",
            Self::ClaudeCode => "重新启动 Claude Code 会话后即生效。",
            Self::Antigravity => "重启 Antigravity 或在 MCP 面板重新加载后即生效。",
            Self::ClaudeDesktop => {
                "请从系统托盘（macOS 为菜单栏）彻底退出 Claude Desktop 后重新启动。"
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ClientStatusKind {
    NotDetected,
    NotConfigured,
    Configured,
    Legacy,
    Conflict,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientConfigStatus {
    pub id: ClientId,
    pub name: String,
    pub status: ClientStatusKind,
    pub config_path: Option<String>,
    pub bridge_command: Option<String>,
    pub plugin_managed: bool,
    pub detail: String,
    pub can_configure: bool,
    pub restart_hint: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigureClientResult {
    pub client: ClientConfigStatus,
    pub backup_path: Option<String>,
    pub changed: bool,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeHealthResult {
    pub ok: bool,
    pub latency_ms: u64,
    pub protocol_version: Option<String>,
    pub mode: Option<String>,
    pub workspace_revision: Option<u64>,
    pub tool_count: Option<usize>,
    pub detail: String,
    pub error_code: Option<String>,
}

impl BridgeHealthResult {
    fn err(start: Instant, code: impl Into<String>, detail: impl AsRef<str>) -> Self {
        Self {
            ok: false,
            latency_ms: start.elapsed().as_millis() as u64,
            protocol_version: None,
            mode: None,
            workspace_revision: None,
            tool_count: None,
            detail: sanitize_diagnostic(detail.as_ref()),
            error_code: Some(code.into()),
        }
    }
}

/// 隔离的环境路径视图，便于生产环境与离线单测共享同一套探测和写盘逻辑。
#[derive(Clone, Debug)]
pub struct OnboardingEnv {
    pub home_dir: PathBuf,
    pub appdata_dir: Option<PathBuf>,
    pub local_appdata_dir: Option<PathBuf>,
    pub codex_home: Option<PathBuf>,
    pub gemini_home: Option<PathBuf>,
    pub claude_executable: Option<PathBuf>,
    pub path_dirs: Vec<PathBuf>,
    pub is_windows: bool,
    pub is_macos: bool,
}

impl OnboardingEnv {
    pub fn from_system() -> Result<Self, String> {
        let home_dir = resolve_system_home()?;
        #[allow(unused_mut)]
        let mut path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|v| std::env::split_paths(&v).collect())
            .unwrap_or_default();

        #[cfg(target_os = "macos")]
        for extra in [
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
            home_dir.join(".cargo/bin"),
            home_dir.join(".local/bin"),
        ] {
            if !path_dirs.contains(&extra) {
                path_dirs.push(extra);
            }
        }

        Ok(Self {
            home_dir,
            appdata_dir: non_empty_env_path("APPDATA"),
            local_appdata_dir: non_empty_env_path("LOCALAPPDATA"),
            codex_home: non_empty_env_path("CODEX_HOME"),
            gemini_home: non_empty_env_path("GEMINI_HOME"),
            claude_executable: non_empty_env_path("CLAUDE_CODE_EXECUTABLE"),
            path_dirs,
            is_windows: cfg!(windows),
            is_macos: cfg!(target_os = "macos"),
        })
    }

    pub fn bridge_binary_name(&self) -> &'static str {
        bridge_binary_name_for(self.is_windows)
    }

    pub fn bridge_binary_path(&self) -> PathBuf {
        self.home_dir
            .join(".zgis-mcp")
            .join("bin")
            .join(self.bridge_binary_name())
    }

    pub fn connection_file_path(&self) -> PathBuf {
        self.home_dir.join(".zgis-mcp").join("connection.json")
    }
}

fn bridge_binary_name_for(is_windows: bool) -> &'static str {
    if is_windows {
        "zgis-mcp.exe"
    } else {
        "zgis-mcp"
    }
}

fn current_bridge_binary_name() -> &'static str {
    bridge_binary_name_for(cfg!(windows))
}

fn non_empty_env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn resolve_system_home() -> Result<PathBuf, String> {
    if cfg!(windows) {
        if let Some(p) = non_empty_env_path("USERPROFILE").or_else(|| non_empty_env_path("HOME")) {
            return Ok(p);
        }
        if let (Some(drive), Some(path)) = (
            non_empty_env_path("HOMEDRIVE"),
            non_empty_env_path("HOMEPATH"),
        ) {
            let mut combined = drive.into_os_string();
            combined.push(path);
            return Ok(PathBuf::from(combined));
        }
    } else if let Some(home) = non_empty_env_path("HOME") {
        return Ok(home);
    }
    Err("无法定位当前用户主目录".into())
}

// ============================================================================
// 1. 稳定桥接二进制同步
// ============================================================================

/// 将内置 `zgis-mcp(.exe)` 同步到稳定用户目录 `~/.zgis-mcp/bin/zgis-mcp(.exe)`。
pub fn sync_bridge_binary(
    source_hint: Option<&Path>,
    home_override: Option<&Path>,
) -> Result<PathBuf, String> {
    let home = match home_override {
        Some(path) => path.to_path_buf(),
        None => resolve_system_home()?,
    };
    let root_dir = home.join(".zgis-mcp");
    let bin_dir = root_dir.join("bin");
    fs::create_dir_all(&bin_dir).map_err(|e| format!("无法创建桥接程序目录：{e}"))?;
    restrict_dir_permissions(&root_dir);
    cleanup_stale_old_binaries(&bin_dir);

    let bin_name = current_bridge_binary_name();
    let target = bin_dir.join(bin_name);
    let source = match resolve_bridge_source(source_hint, bin_name) {
        Ok(path) => path,
        Err(error) => {
            if source_hint.is_none() && target.is_file() {
                set_executable_permissions(&target)?;
                return Ok(target);
            }
            return Err(error);
        }
    };

    let source_hash = file_sha256(&source)?;
    if target.is_file() && file_sha256(&target).ok().as_ref() == Some(&source_hash) {
        set_executable_permissions(&target)?;
        return Ok(target);
    }

    let temp = bin_dir.join(format!(".zgis-mcp-{}.tmp", uuid::Uuid::new_v4()));
    let copy_result = (|| -> Result<(), String> {
        let mut src = fs::File::open(&source)
            .map_err(|e| format!("无法读取桥接程序源文件：{} ({e})", source.display()))?;
        let mut dst = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|e| format!("无法创建桥接程序临时文件：{e}"))?;
        std::io::copy(&mut src, &mut dst).map_err(|e| format!("复制桥接程序失败：{e}"))?;
        dst.sync_all()
            .map_err(|e| format!("刷盘桥接程序临时文件失败：{e}"))?;
        drop(dst);
        set_executable_permissions(&temp)?;
        install_staged_binary(&temp, &target, crate::replace_file)
    })();

    if copy_result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    copy_result?;
    Ok(target)
}

fn install_staged_binary(
    temp: &Path,
    target: &Path,
    direct_replace: fn(&Path, &Path) -> Result<(), String>,
) -> Result<(), String> {
    match direct_replace(temp, target) {
        Ok(()) => Ok(()),
        Err(first_err) if target.exists() => {
            let file_name = target
                .file_name()
                .and_then(OsStr::to_str)
                .unwrap_or(current_bridge_binary_name());
            let old_path = unique_timestamped_sibling(target, file_name, ".old.", "");
            fs::rename(target, &old_path).map_err(|rename_err| {
                format!("更新桥接程序失败（直接替换：{first_err}；重命名旧文件：{rename_err}）")
            })?;
            if let Err(install_err) = fs::rename(temp, target) {
                let _ = fs::rename(&old_path, target);
                return Err(format!("安装新桥接程序失败：{install_err}"));
            }
            Ok(())
        }
        Err(err) => Err(format!("安装桥接程序失败：{err}")),
    }
}

fn cleanup_stale_old_binaries(bin_dir: &Path) {
    let Ok(entries) = fs::read_dir(bin_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file()
            && path.file_name().and_then(OsStr::to_str).is_some_and(|n| {
                let lower = n.to_ascii_lowercase();
                lower.starts_with("zgis-mcp") && lower.contains(".old.")
            })
        {
            let _ = fs::remove_file(&path);
        }
    }
}

fn resolve_bridge_source(source_hint: Option<&Path>, bin_name: &str) -> Result<PathBuf, String> {
    if let Some(hint) = source_hint {
        if hint.is_file() {
            return Ok(hint.to_path_buf());
        }
        if hint.is_dir() {
            for candidate in [
                hint.join(bin_name),
                hint.join("mcp-bridge").join(bin_name),
                hint.join("bin").join(bin_name),
            ] {
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
        return Err(format!(
            "未在指定位置找到桥接程序 {bin_name}：{}",
            hint.display()
        ));
    }

    if let Some(env_src) = non_empty_env_path("ZGIS_MCP_BRIDGE_SOURCE").filter(|p| p.is_file()) {
        return Ok(env_src);
    }

    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    {
        let mut candidates = vec![
            exe_dir.join(bin_name),
            exe_dir.join("mcp-bridge").join(bin_name),
            exe_dir.join("bin").join(bin_name),
            exe_dir.join("resources").join(bin_name),
            exe_dir.join("resources").join("mcp-bridge").join(bin_name),
            exe_dir.join("resources").join("bin").join(bin_name),
        ];
        #[cfg(target_os = "macos")]
        if let Some(contents_dir) = exe_dir.parent() {
            candidates.push(contents_dir.join("Resources").join(bin_name));
            candidates.push(contents_dir.join("Resources").join("mcp-bridge").join(bin_name));
            candidates.push(contents_dir.join("Resources").join("bin").join(bin_name));
        }
        for ancestor in exe_dir.ancestors().take(5) {
            let target_dir = ancestor
                .join("crates")
                .join("zgis-mcp-bridge")
                .join("target");
            candidates.push(target_dir.join("release").join(bin_name));
            candidates.push(target_dir.join("debug").join(bin_name));
        }
        if let Some(found) = candidates.into_iter().find(|p| p.is_file()) {
            return Ok(found);
        }
    }

    Err(format!(
        "未找到内置桥接程序 {bin_name}，请重新安装 zGIS 或先构建 zgis-mcp-bridge"
    ))
}

fn file_sha256(path: &Path) -> Result<[u8; 32], String> {
    let mut file = fs::File::open(path)
        .map_err(|e| format!("无法打开文件计算校验和：{} ({e})", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("读取文件计算校验和失败：{e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().into())
}

#[cfg(unix)]
fn set_executable_permissions(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("无法设置桥接程序可执行权限：{e}"))
}

#[cfg(not(unix))]
fn set_executable_permissions(_path: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(unix)]
fn restrict_dir_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn restrict_dir_permissions(_path: &Path) {}

// ============================================================================
// 2. 4 大客户端探测与 6 态托管配置
// ============================================================================

pub fn inspect_all_clients(env: &OnboardingEnv) -> Vec<ClientConfigStatus> {
    ClientId::ALL
        .iter()
        .map(|&id| inspect_client(env, id))
        .collect()
}

pub fn inspect_client(env: &OnboardingEnv, client_id: ClientId) -> ClientConfigStatus {
    match client_id {
        ClientId::Codex => inspect_codex(env),
        other => inspect_json_client(env, json_client_spec(other)),
    }
}

pub fn configure_client(
    env: &OnboardingEnv,
    client_id: ClientId,
    bridge_path: &Path,
) -> Result<ConfigureClientResult, String> {
    let current = inspect_client(env, client_id);
    ensure_writable_status(&current)?;

    match client_id {
        ClientId::Codex => configure_codex(env, bridge_path, &current),
        other => configure_json_client(env, json_client_spec(other), bridge_path, &current),
    }
}

fn ensure_writable_status(status: &ClientConfigStatus) -> Result<(), String> {
    if status.plugin_managed
        && status.status == ClientStatusKind::Configured
        && !status.can_configure
    {
        return Err(format!(
            "{} 已由插件托管 zgis MCP，已跳过写入以避免重复注册。",
            status.name
        ));
    }
    match status.status {
        ClientStatusKind::NotConfigured
        | ClientStatusKind::Configured
        | ClientStatusKind::Legacy => {
            if !status.can_configure {
                return Err(format!(
                    "{} 当前状态不允许自动写入：{}",
                    status.name, status.detail
                ));
            }
            Ok(())
        }
        ClientStatusKind::NotDetected => Err(format!(
            "未检测到 {}，未创建或修改任何配置文件。",
            status.name
        )),
        ClientStatusKind::Conflict => Err(format!(
            "{} 存在非 zGIS 托管的同名 zgis 配置，已拒绝覆盖并保持原文件不变。",
            status.name
        )),
        ClientStatusKind::Error => Err(format!(
            "{} 配置文件无法安全解析（{}），已拒绝覆盖并保持原文件不变。",
            status.name, status.detail
        )),
    }
}

fn make_status(
    id: ClientId,
    status: ClientStatusKind,
    config_path: Option<PathBuf>,
    bridge_command: Option<String>,
    plugin_managed: bool,
    detail: impl Into<String>,
    can_configure: bool,
) -> ClientConfigStatus {
    ClientConfigStatus {
        id,
        name: id.display_name().to_string(),
        status,
        config_path: config_path.map(path_to_string),
        bridge_command,
        plugin_managed,
        detail: detail.into(),
        can_configure,
        restart_hint: id.restart_hint().to_string(),
    }
}

fn path_to_string(path: PathBuf) -> String {
    path.to_string_lossy().into_owned()
}

// ----------------------------------------------------------------------------
// 2A. Codex (基于 toml_edit::DocumentMut 的无损 TOML 解析与托管块更新)
// ----------------------------------------------------------------------------

fn codex_config_path(env: &OnboardingEnv) -> (PathBuf, bool) {
    let dir = env
        .codex_home
        .clone()
        .unwrap_or_else(|| env.home_dir.join(".codex"));
    let config = dir.join("config.toml");
    let detected = env.codex_home.is_some()
        || config.exists()
        || dir.is_dir()
        || find_in_path_dirs(&env.path_dirs, "codex", env.is_windows).is_some();
    (config, detected)
}

#[derive(Debug)]
struct CodexInspection {
    status: ClientStatusKind,
    bridge_command: Option<String>,
    detail: String,
    can_configure: bool,
    newline: &'static str,
    has_bom: bool,
    managed_range: Option<(usize, usize)>,
    remove_unmanaged_zgis: bool,
}

fn inspect_codex(env: &OnboardingEnv) -> ClientConfigStatus {
    let (config_path, detected) = codex_config_path(env);
    let st = |kind, cmd, detail: String, can_cfg| {
        make_status(ClientId::Codex, kind, Some(config_path.clone()), cmd, false, detail, can_cfg)
    };
    if !detected {
        return st(ClientStatusKind::NotDetected, None, "未检测到 Codex 配置目录（~/.codex 或 CODEX_HOME）及 codex CLI。".into(), false);
    }
    if !config_path.exists() {
        return st(ClientStatusKind::NotConfigured, None, "已检测到 Codex，尚未配置 zGIS MCP。".into(), true);
    }
    match read_utf8_config(&config_path) {
        Err(err) => st(ClientStatusKind::Error, None, err, false),
        Ok(text) => {
            let p = analyze_codex_toml(&text, &env.bridge_binary_path());
            st(p.status, p.bridge_command, p.detail, p.can_configure)
        }
    }
}

fn configure_codex(
    env: &OnboardingEnv,
    bridge_path: &Path,
    current: &ClientConfigStatus,
) -> Result<ConfigureClientResult, String> {
    let (config_path, _) = codex_config_path(env);
    let existed = config_path.exists();
    let original = if existed { read_utf8_config(&config_path)? } else { String::new() };

    let analysis = analyze_codex_toml(&original, bridge_path);
    match analysis.status {
        ClientStatusKind::NotConfigured | ClientStatusKind::Configured | ClientStatusKind::Legacy => {}
        ClientStatusKind::Conflict => return Err("Codex 存在非托管同名 zgis 配置，已拒绝覆盖。".into()),
        ClientStatusKind::Error | ClientStatusKind::NotDetected => {
            return Err(format!("Codex 配置文件无法安全写入：{}", analysis.detail));
        }
    }

    let rendered = render_updated_codex_toml(&original, &analysis, bridge_path)?;
    if existed && rendered == original {
        return Ok(ConfigureClientResult {
            client: inspect_codex(env),
            backup_path: None,
            changed: false,
            message: "Codex 已指向当前 zGIS 桥接程序，无需重复写入。".into(),
        });
    }

    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("无法创建 Codex 配置目录：{e}"))?;
    }
    let backup_path = if existed { Some(backup_existing_file(&config_path)?) } else { None };
    crate::atomic_write(&config_path, rendered.as_bytes())?;

    let message = match current.status {
        ClientStatusKind::Legacy => "已备份旧配置并清理历史 [mcp_servers.zgis] 配置，升级为 zGIS stdio 桥接托管块。",
        ClientStatusKind::Configured => "已备份并更新 Codex 中的 zGIS MCP 托管块。",
        _ => "已将 zGIS MCP 托管块写入 Codex 配置。",
    };
    Ok(ConfigureClientResult {
        client: inspect_codex(env),
        backup_path: backup_path.map(path_to_string),
        changed: true,
        message: message.into(),
    })
}

fn analyze_codex_toml(raw: &str, expected_bridge: &Path) -> CodexInspection {
    let has_bom = raw.starts_with('\u{feff}');
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let newline = if content.contains("\r\n") { "\r\n" } else { "\n" };
    let lines: Vec<&str> = content.lines().collect();

    let make = |status, bridge_command, detail: String, can_configure, managed_range, remove_unmanaged_zgis| CodexInspection {
        status,
        bridge_command,
        detail,
        can_configure,
        newline,
        has_bom,
        managed_range,
        remove_unmanaged_zgis,
    };

    // 1. 定位托管块标记
    let (mut begins, mut ends) = (Vec::new(), Vec::new());
    for (idx, line) in lines.iter().enumerate() {
        match line.trim() {
            CODEX_BEGIN_MARKER => begins.push(idx),
            CODEX_END_MARKER => ends.push(idx),
            _ => {}
        }
    }
    if begins.len() > 1 || ends.len() > 1 || begins.len() != ends.len() || (begins.len() == 1 && begins[0] >= ends[0]) {
        return make(ClientStatusKind::Error, None, "Codex 配置中的 zGIS 托管块标记不完整或重复。".into(), false, None, false);
    }
    let managed_range = (begins.len() == 1).then(|| (begins[0], ends[0]));

    // 2. 用 toml_edit 解析完整 TOML 文档，拦截所有语法损坏
    let full_doc = match content.parse::<DocumentMut>() {
        Ok(doc) => doc,
        Err(err) => {
            let line_no = err
                .span()
                .map(|s| content[..s.start.min(content.len())].bytes().filter(|&b| b == b'\n').count() + 1)
                .unwrap_or(1);
            return make(ClientStatusKind::Error, None, format!("Codex TOML 表头语法无效（第 {line_no} 行）：{err}"), false, managed_range, false);
        }
    };

    let conflict_msg = "检测到非 zGIS 托管的 [mcp_servers.zgis] 配置，为避免误覆盖已禁用一键写入。";
    let classify_unmanaged = |zgis: &TomlItem, is_inline: bool| -> CodexInspection {
        if is_inline {
            return make(ClientStatusKind::Conflict, None, conflict_msg.into(), false, managed_range, false);
        }
        let cmd = extract_toml_command(zgis);
        if toml_item_is_legacy(zgis, false) {
            make(ClientStatusKind::Legacy, cmd, "检测到旧版 zGIS HTTP/headers_helper 配置（含嵌套子表），一键配置将先备份并迁移为 stdio 桥接。".into(), true, managed_range, true)
        } else {
            make(ClientStatusKind::Conflict, cmd, conflict_msg.into(), false, managed_range, false)
        }
    };

    // 3. 区分托管块内外：若存在托管块，分别验证托管块外与托管块内
    if let Some((b, e)) = managed_range {
        let outside_text = lines.iter().enumerate().filter(|(i, _)| *i < b || *i > e).map(|(_, l)| *l).collect::<Vec<_>>().join("\n");
        let managed_text = lines[b..=e].join("\n");
        let (Ok(outside_doc), Ok(managed_doc)) = (outside_text.parse::<DocumentMut>(), managed_text.parse::<DocumentMut>()) else {
            return make(ClientStatusKind::Error, None, "Codex 配置中的 zGIS 托管块标记不完整或重复。".into(), false, managed_range, false);
        };

        match find_toml_zgis(&outside_doc) {
            Err(err) => return make(ClientStatusKind::Error, None, err, false, managed_range, false),
            Ok(Some((is_inline, zgis))) => return classify_unmanaged(zgis, is_inline),
            Ok(None) => {}
        }
        let managed_zgis = match find_toml_zgis(&managed_doc) {
            Ok(opt) => opt.map(|(_, z)| z),
            Err(err) => return make(ClientStatusKind::Error, None, err, false, managed_range, false),
        };
        // 防止用户在 # END zGIS MCP 之后直接追加无表头键值导致并入 [mcp_servers.zgis]
        if let Ok(Some((is_inline, full_zgis))) = find_toml_zgis(&full_doc) {
            if managed_zgis.is_none_or(|mz| is_inline || toml_table_has_extra_keys(full_zgis, mz)) {
                return classify_unmanaged(full_zgis, is_inline);
            }
        }
        if managed_zgis.is_some_and(|z| toml_item_is_legacy(z, false)) {
            return make(ClientStatusKind::Legacy, managed_zgis.and_then(extract_toml_command), "检测到旧版 zGIS 托管块，一键配置将升级为 stdio 桥接。".into(), true, managed_range, false);
        }
        let command = managed_zgis.and_then(extract_toml_command);
        let expected_str = expected_bridge.to_string_lossy();
        let detail = match &command {
            Some(cmd) if paths_equivalent(cmd, &expected_str) => "已由 zGIS 托管并指向稳定 stdio 桥接程序。".into(),
            Some(cmd) => format!("已存在 zGIS 托管块（当前路径：{cmd}），可重新配置同步到当前桥接路径。"),
            None => "已存在 zGIS 托管块，但缺少 command 字段，建议重新配置修复。".into(),
        };
        return make(ClientStatusKind::Configured, command, detail, true, managed_range, false);
    }

    // 4. 无托管块：检查整份文档中是否存在 mcp_servers.zgis（含根级行内表）
    match find_toml_zgis(&full_doc) {
        Err(err) => make(ClientStatusKind::Error, None, err, false, None, false),
        Ok(Some((is_inline, zgis))) => classify_unmanaged(zgis, is_inline),
        Ok(None) => make(ClientStatusKind::NotConfigured, None, "Codex 配置正常，尚未注册 zGIS MCP。".into(), true, None, false),
    }
}

fn find_toml_zgis(doc: &DocumentMut) -> Result<Option<(bool, &TomlItem)>, String> {
    let Some(servers) = doc.get("mcp_servers") else { return Ok(None); };
    if let Some(inline) = servers.as_inline_table() {
        return Ok(inline.get("zgis").map(|_| (true, servers)));
    }
    if let Some(table) = servers.as_table() {
        return Ok(table.get("zgis").map(|zgis| (false, zgis)));
    }
    Err(format!("Codex TOML 表头语法无效（第 {} 行）：{}", 1, "mcp_servers"))
}

fn toml_table_has_extra_keys(full: &TomlItem, managed: &TomlItem) -> bool {
    let (Some(ft), Some(mt)) = (full.as_table_like(), managed.as_table_like()) else { return false; };
    ft.iter().any(|(k, fv)| mt.get(k).is_none_or(|mv| toml_table_has_extra_keys(fv, mv)))
}

fn extract_toml_command(item: &TomlItem) -> Option<String> {
    item.as_table_like()?.get("command")?.as_str().map(str::to_owned)
}

fn is_helper_key_name(key: &str) -> bool {
    key.eq_ignore_ascii_case("http_headers_helper") || key.eq_ignore_ascii_case("headershelper")
}

fn toml_table_like_is_legacy(table: &dyn toml_edit::TableLike) -> bool {
    table.iter().any(|(k, v)| k.eq_ignore_ascii_case("zgis_agent_mcp_token") || toml_item_is_legacy(v, is_helper_key_name(k)))
}

fn toml_value_is_legacy(val: &TomlValue, is_helper_key: bool) -> bool {
    match val {
        TomlValue::String(s) => {
            let lower = s.value().to_ascii_lowercase();
            value_points_to_legacy_zgis(&lower) || (is_helper_key && lower.contains("zgis"))
        }
        TomlValue::Array(arr) => arr.iter().any(|v| toml_value_is_legacy(v, is_helper_key)),
        TomlValue::InlineTable(t) => toml_table_like_is_legacy(t),
        _ => false,
    }
}

fn toml_item_is_legacy(item: &TomlItem, is_helper_key: bool) -> bool {
    match item {
        TomlItem::Value(v) => toml_value_is_legacy(v, is_helper_key),
        TomlItem::Table(t) => toml_table_like_is_legacy(t),
        TomlItem::ArrayOfTables(arr) => arr.iter().any(|t| toml_table_like_is_legacy(t)),
        TomlItem::None => false,
    }
}

fn render_updated_codex_toml(raw: &str, analysis: &CodexInspection, bridge_path: &Path) -> Result<String, String> {
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let nl = analysis.newline;
    let without_managed = match analysis.managed_range {
        Some((b, e)) => content.lines().enumerate().filter(|(i, _)| *i < b || *i > e).map(|(_, l)| l).collect::<Vec<_>>().join(nl),
        None => content.to_string(),
    };
    let base = if analysis.remove_unmanaged_zgis {
        let mut doc = without_managed.parse::<DocumentMut>().map_err(|e| format!("Codex 配置文件无法安全写入：{e}"))?;
        if let Some(servers) = doc.get_mut("mcp_servers").and_then(TomlItem::as_table_mut) {
            servers.remove("zgis");
            if servers.is_empty() && servers.is_implicit() {
                doc.remove("mcp_servers");
            }
        }
        doc.to_string()
    } else {
        without_managed
    };
    let mut kept: Vec<&str> = base.lines().collect();
    while kept.last().is_some_and(|line| line.trim().is_empty()) {
        kept.pop();
    }
    let formatted_cmd = TomlValue::from(bridge_path.to_string_lossy().as_ref()).to_string();
    let block = format!("{CODEX_BEGIN_MARKER}{nl}[mcp_servers.zgis]{nl}command = {formatted_cmd}{nl}args = []{nl}{CODEX_END_MARKER}{nl}");
    let mut out = String::new();
    if analysis.has_bom {
        out.push('\u{feff}');
    }
    if !kept.is_empty() {
        out.push_str(&kept.join(nl));
        out.push_str(nl);
        out.push_str(nl);
    }
    out.push_str(&block);
    Ok(out)
}

fn value_points_to_legacy_zgis(lower: &str) -> bool {
    lower.contains("127.0.0.1:9420")
        || lower.contains("localhost:9420")
        || lower.contains("mcp-headers.ps1")
        || lower.contains("mcp-headers.sh")
        || lower.contains("mcp-headers-macos.sh")
        || lower.contains("zgis_agent_mcp_token")
}

// ----------------------------------------------------------------------------
// 2B. JSON 客户端声明式适配器（Antigravity / Claude Desktop / Claude Code）
// ----------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct JsonClientSpec {
    id: ClientId,
    allow_empty_object: bool,
    include_stdio_type: bool,
    not_detected_detail: &'static str,
    unchanged_msg: &'static str,
    legacy_msg: &'static str,
    configured_msg: &'static str,
}

const ANTIGRAVITY_SPEC: JsonClientSpec = JsonClientSpec {
    id: ClientId::Antigravity,
    allow_empty_object: true,
    include_stdio_type: false,
    not_detected_detail: "未检测到 Antigravity（~/.gemini 或 GEMINI_HOME）目录。",
    unchanged_msg: "Antigravity 已指向当前 zGIS 桥接程序，无需重复写入。",
    legacy_msg: "已备份旧配置并迁移 Antigravity 的 zGIS MCP 为 stdio 桥接。",
    configured_msg: "已将 zGIS MCP 写入 Antigravity 配置。",
};

const CLAUDE_DESKTOP_SPEC: JsonClientSpec = JsonClientSpec {
    id: ClientId::ClaudeDesktop,
    allow_empty_object: false,
    include_stdio_type: false,
    not_detected_detail: "未检测到 Claude Desktop 配置目录。",
    unchanged_msg: "Claude Desktop 已指向当前 zGIS 桥接程序，无需重复写入。",
    legacy_msg: "已备份旧配置并迁移 Claude Desktop 的 zGIS MCP，请彻底退出系统托盘后重启。",
    configured_msg: "已写入 Claude Desktop 配置，请彻底退出系统托盘后重启。",
};

const CLAUDE_CODE_SPEC: JsonClientSpec = JsonClientSpec {
    id: ClientId::ClaudeCode,
    allow_empty_object: false,
    include_stdio_type: true,
    not_detected_detail: "未检测到 claude CLI 及 ~/.claude.json。",
    unchanged_msg: "~/.claude.json 已指向当前 zGIS 桥接程序，无需重复写入。",
    legacy_msg: "已备份 ~/.claude.json 并通过 claude CLI 将旧版 zGIS MCP 迁移为 stdio 桥接。",
    configured_msg: "已通过 claude CLI 将 zGIS MCP 注册到用户级配置。",
};

fn json_client_spec(id: ClientId) -> &'static JsonClientSpec {
    match id {
        ClientId::Antigravity => &ANTIGRAVITY_SPEC,
        ClientId::ClaudeDesktop => &CLAUDE_DESKTOP_SPEC,
        ClientId::ClaudeCode => &CLAUDE_CODE_SPEC,
        ClientId::Codex => unreachable!("Codex uses TOML adapter"),
    }
}

struct JsonClientTarget {
    config_path: Option<PathBuf>,
    detected: bool,
    missing_path_detail: Option<&'static str>,
    plugin_path: Option<PathBuf>,
    cli_path: Option<PathBuf>,
}

fn resolve_json_target(env: &OnboardingEnv, id: ClientId) -> JsonClientTarget {
    match id {
        ClientId::Antigravity => {
            let gemini_home = env.gemini_home.clone().unwrap_or_else(|| env.home_dir.join(".gemini"));
            let candidates = [
                gemini_home.join("config").join("mcp_config.json"),
                gemini_home.join("antigravity").join("mcp_config.json"),
                gemini_home.join("antigravity-ide").join("mcp_config.json"),
                gemini_home.join("antigravity-cli").join("mcp_config.json"),
            ];
            let (config_path, detected) = match candidates.iter().find(|p| p.exists()) {
                Some(existing) => (existing.clone(), true),
                None => (
                    candidates[0].clone(),
                    env.gemini_home.is_some()
                        || gemini_home.is_dir()
                        || candidates.iter().any(|p| p.parent().is_some_and(Path::is_dir)),
                ),
            };
            let plugin_path = detect_antigravity_plugin_managed(&gemini_home);
            JsonClientTarget {
                config_path: Some(config_path),
                detected: detected || plugin_path.is_some(),
                missing_path_detail: None,
                plugin_path,
                cli_path: None,
            }
        }
        ClientId::ClaudeDesktop => {
            let config_path = if env.is_windows {
                env.appdata_dir.as_ref().map(|d| d.join("Claude").join("claude_desktop_config.json"))
            } else if env.is_macos {
                Some(env.home_dir.join("Library").join("Application Support").join("Claude").join("claude_desktop_config.json"))
            } else {
                Some(env.home_dir.join(".config").join("Claude").join("claude_desktop_config.json"))
            };
            let detected = config_path.as_ref().is_some_and(|p| p.exists() || p.parent().is_some_and(Path::is_dir));
            JsonClientTarget {
                missing_path_detail: config_path.is_none().then_some("无法解析 Claude Desktop 配置目录（缺少 APPDATA 环境变量）。"),
                config_path,
                detected,
                plugin_path: None,
                cli_path: None,
            }
        }
        ClientId::ClaudeCode => {
            let config_path = env.home_dir.join(".claude.json");
            let cli_path = detect_claude_cli(env);
            let detected = cli_path.is_some() || config_path.exists();
            JsonClientTarget { config_path: Some(config_path), detected, missing_path_detail: None, plugin_path: None, cli_path }
        }
        ClientId::Codex => unreachable!("Codex uses TOML adapter"),
    }
}

fn detect_antigravity_plugin_managed(gemini_home: &Path) -> Option<PathBuf> {
    let mut plugin_configs: Vec<PathBuf> = fs::read_dir(gemini_home.join("config").join("plugins"))
        .ok()?
        .flatten()
        .map(|entry| entry.path().join("mcp_config.json"))
        .filter(|path| path.is_file())
        .collect();
    plugin_configs.sort();
    plugin_configs.into_iter().find(|cfg_path| {
        read_utf8_config(cfg_path)
            .ok()
            .filter(|t| !t.trim().is_empty())
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v.get("mcpServers")?.as_object().map(|s| s.contains_key("zgis")))
            .unwrap_or(false)
    })
}

fn detect_claude_cli(env: &OnboardingEnv) -> Option<PathBuf> {
    if let Some(explicit) = env.claude_executable.as_ref().filter(|p| p.is_file()) {
        return Some(explicit.clone());
    }
    if let Some(found) = find_in_path_dirs(&env.path_dirs, "claude", env.is_windows) {
        return Some(found);
    }
    let local_bin = env.home_dir.join(".local").join("bin");
    let mut candidates = if env.is_windows {
        vec![local_bin.join("claude.exe"), local_bin.join("claude")]
    } else {
        vec![local_bin.join("claude")]
    };
    if env.is_windows {
        if let Some(local) = &env.local_appdata_dir {
            candidates.push(local.join("Programs").join("Claude").join("claude.exe"));
        }
        if let Some(appdata) = &env.appdata_dir {
            candidates.push(appdata.join("npm").join("claude.cmd"));
        }
    }
    candidates.into_iter().find(|path| path.is_file())
}

fn inspect_json_client(env: &OnboardingEnv, spec: &JsonClientSpec) -> ClientConfigStatus {
    let target = resolve_json_target(env, spec.id);
    let plugin_managed = target.plugin_path.is_some();
    let Some(config_path) = target.config_path else {
        return make_status(spec.id, ClientStatusKind::NotDetected, None, None, false, target.missing_path_detail.unwrap_or(spec.not_detected_detail), false);
    };
    let st = |kind, pm, detail: String, can_cfg| {
        make_status(spec.id, kind, Some(config_path.clone()), None, pm, detail, can_cfg)
    };
    if !target.detected {
        return st(ClientStatusKind::NotDetected, false, spec.not_detected_detail.into(), false);
    }
    let plugin_note = target.plugin_path.as_ref().map(|p| {
        format!("检测到插件配置已包含 zgis（{}），为避免重复注册一般无需在用户配置中再次写入。", p.display())
    });
    if !config_path.exists() {
        if let Some(note) = plugin_note {
            return st(ClientStatusKind::Configured, true, note, false);
        }
        let detail = if let Some(cli) = &target.cli_path {
            format!("已检测到 Claude Code CLI（{}），尚未配置 zGIS MCP。", cli.display())
        } else {
            format!("已检测到 {}，尚未配置 zGIS MCP。", spec.id.display_name())
        };
        return st(ClientStatusKind::NotConfigured, false, detail, true);
    }
    let root = match read_json_object_config(&config_path, spec.allow_empty_object) {
        Ok(root) => root,
        Err(err) => return st(ClientStatusKind::Error, plugin_managed, err, false),
    };
    let mut status = classify_json_mcp_config(spec.id, &config_path, &root, &env.bridge_binary_path());
    status.plugin_managed = plugin_managed;
    if let Some(note) = plugin_note {
        if status.status == ClientStatusKind::NotConfigured {
            status.status = ClientStatusKind::Configured;
            status.can_configure = false;
            status.detail = note;
        } else {
            status.detail = format!("{} {note}", status.detail);
        }
    }
    if spec.id == ClientId::ClaudeCode
        && target.cli_path.is_none()
        && matches!(status.status, ClientStatusKind::NotConfigured | ClientStatusKind::Configured | ClientStatusKind::Legacy)
    {
        status.detail = format!("{}（未在 PATH 中找到 claude CLI，将直接安全更新 ~/.claude.json）", status.detail);
    }
    status
}

fn configure_json_client(
    env: &OnboardingEnv,
    spec: &JsonClientSpec,
    bridge_path: &Path,
    current: &ClientConfigStatus,
) -> Result<ConfigureClientResult, String> {
    let target = resolve_json_target(env, spec.id);
    let config_path = target.config_path.ok_or_else(|| "无法解析 Claude Desktop 配置路径".to_string())?;

    // Claude Code 优先通过 claude CLI 注册，CLI 缺失时回退到安全写盘 ~/.claude.json
    if let Some(cli_path) = target.cli_path {
        if config_path.exists() {
            let root = read_json_object_config(&config_path, spec.allow_empty_object)?;
            ensure_writable_status(&classify_json_mcp_config(spec.id, &config_path, &root, bridge_path))?;
        }
        let backup_path = if config_path.exists() { Some(backup_existing_file(&config_path)?) } else { None };
        if matches!(current.status, ClientStatusKind::Configured | ClientStatusKind::Legacy) {
            let _ = run_claude_cli(&cli_path, &["mcp", "remove", "--scope", "user", "zgis"], env);
        }
        let bridge_str = bridge_path.to_string_lossy().into_owned();
        run_claude_cli(&cli_path, &["mcp", "add", "--transport", "stdio", "--scope", "user", "zgis", "--", &bridge_str], env)?;
        let message = if current.status == ClientStatusKind::Legacy { spec.legacy_msg } else { spec.configured_msg };
        return Ok(ConfigureClientResult {
            client: inspect_json_client(env, spec),
            backup_path: backup_path.map(path_to_string),
            changed: true,
            message: message.into(),
        });
    }

    let (backup_path, changed) = write_json_mcp_server(spec.id, &config_path, bridge_path, spec.allow_empty_object, spec.include_stdio_type)?;
    let message = if !changed {
        spec.unchanged_msg.into()
    } else if spec.id == ClientId::ClaudeCode {
        let manual_cmd = format!("claude mcp add --transport stdio --scope user zgis -- \"{}\"", bridge_path.display());
        format!("未检测到 claude CLI，已备份并安全更新 ~/.claude.json（也可手动执行：{manual_cmd}）。")
    } else if current.status == ClientStatusKind::Legacy {
        spec.legacy_msg.into()
    } else {
        spec.configured_msg.into()
    };
    Ok(ConfigureClientResult {
        client: inspect_json_client(env, spec),
        backup_path: backup_path.map(path_to_string),
        changed,
        message,
    })
}

fn run_claude_cli(cli_path: &Path, args: &[&str], env: &OnboardingEnv) -> Result<(), String> {
    let mut cmd = build_cli_command(cli_path, args, env.is_windows)?;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if !env.home_dir.as_os_str().is_empty() {
        cmd.env("HOME", &env.home_dir);
        if env.is_windows {
            cmd.env("USERPROFILE", &env.home_dir);
        }
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("无法启动 claude CLI（{}）：{e}", cli_path.display()))?;
    let deadline = Instant::now() + CLI_COMMAND_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stderr_buf = Vec::new();
                if let Some(stderr) = child.stderr.take() {
                    let _ = stderr
                        .take(MAX_STDERR_BYTES as u64)
                        .read_to_end(&mut stderr_buf);
                }
                if status.success() {
                    return Ok(());
                }
                let detail = sanitize_diagnostic(&String::from_utf8_lossy(&stderr_buf));
                return Err(if detail.is_empty() {
                    format!("claude CLI 执行失败（退出码：{status}）")
                } else {
                    format!("claude CLI 执行失败（退出码：{status}）：{detail}")
                });
            }
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("claude CLI 执行超时".into());
            }
            Ok(None) => thread::sleep(Duration::from_millis(50)),
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("等待 claude CLI 结束失败：{err}"));
            }
        }
    }
}

fn build_cli_command(cli_path: &Path, args: &[&str], is_windows: bool) -> Result<Command, String> {
    let is_batch = is_windows
        && cli_path
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"));

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if is_batch {
            let cli_str = cli_path.to_string_lossy();
            validate_cmd_arg(&cli_str)?;
            let mut joined = format!("call {}", quote_cmd_arg(&cli_str));
            for arg in args {
                validate_cmd_arg(arg)?;
                joined.push(' ');
                joined.push_str(&quote_cmd_arg(arg));
            }
            let mut cmd = Command::new("cmd.exe");
            cmd.args(["/D", "/S", "/C"])
                .raw_arg(format!("\"{joined}\""))
                .creation_flags(CREATE_NO_WINDOW);
            return Ok(cmd);
        }
        let mut cmd = Command::new(cli_path);
        cmd.args(args).creation_flags(CREATE_NO_WINDOW);
        Ok(cmd)
    }

    #[cfg(not(windows))]
    {
        let _ = is_batch;
        let mut cmd = Command::new(cli_path);
        cmd.args(args);
        Ok(cmd)
    }
}

#[cfg(windows)]
fn validate_cmd_arg(arg: &str) -> Result<(), String> {
    if arg.contains(['\r', '\n', '\0', '"']) {
        return Err("CLI 参数包含不安全控制字符或引号".into());
    }
    Ok(())
}

#[cfg(windows)]
fn quote_cmd_arg(arg: &str) -> String {
    if arg.is_empty()
        || arg.chars().any(|c| {
            c.is_whitespace() || matches!(c, '&' | '|' | '<' | '>' | '^' | '(' | ')' | '%')
        })
    {
        format!("\"{arg}\"")
    } else {
        arg.to_string()
    }
}

fn find_in_path_dirs(path_dirs: &[PathBuf], base_name: &str, is_windows: bool) -> Option<PathBuf> {
    let suffixes: &[&str] = if is_windows {
        &[".exe", ".cmd", ".bat", ""]
    } else {
        &[""]
    };
    path_dirs.iter().filter(|d| d.is_dir()).find_map(|dir| {
        suffixes
            .iter()
            .map(|s| dir.join(format!("{base_name}{s}")))
            .find(|p| p.is_file())
    })
}

// ----------------------------------------------------------------------------
// JSON 客户端共用分类与安全合并写盘
// ----------------------------------------------------------------------------

fn read_utf8_config(path: &Path) -> Result<String, String> {
    let meta = fs::metadata(path).map_err(|e| format!("无法读取配置文件元数据：{e}"))?;
    if meta.len() > MAX_CONFIG_BYTES {
        return Err("配置文件超过 16 MiB 上限，已拒绝解析".into());
    }
    let bytes = fs::read(path).map_err(|e| format!("无法读取配置文件：{e}"))?;
    String::from_utf8(bytes).map_err(|_| "配置文件不是有效的 UTF-8 编码".to_string())
}

fn parse_json_object_text(
    text: &str,
    allow_empty_object: bool,
) -> Result<Map<String, Value>, String> {
    let stripped = text.strip_prefix('\u{feff}').unwrap_or(text);
    if stripped.trim().is_empty() {
        return if allow_empty_object {
            Ok(Map::new())
        } else {
            Err("配置文件为空，不是合法 JSON 对象".into())
        };
    }
    match serde_json::from_str::<Value>(stripped).map_err(|e| format!("JSON 语法损坏：{e}"))? {
        Value::Object(map) => Ok(map),
        _ => Err("JSON 根节点必须是对象".into()),
    }
}

fn read_json_object_config(
    path: &Path,
    allow_empty_object: bool,
) -> Result<Map<String, Value>, String> {
    parse_json_object_text(&read_utf8_config(path)?, allow_empty_object)
}

fn classify_json_mcp_config(
    id: ClientId,
    config_path: &Path,
    root: &Map<String, Value>,
    expected_bridge: &Path,
) -> ClientConfigStatus {
    let status = |kind, cmd, detail: String, can_cfg| {
        make_status(
            id,
            kind,
            Some(config_path.to_path_buf()),
            cmd,
            false,
            detail,
            can_cfg,
        )
    };
    let not_configured = || {
        status(
            ClientStatusKind::NotConfigured,
            None,
            format!("已检测到 {}，尚未配置 zGIS MCP。", id.display_name()),
            true,
        )
    };

    let Some(servers_val) = root.get("mcpServers") else {
        return not_configured();
    };
    let Some(servers) = servers_val.as_object() else {
        return status(
            ClientStatusKind::Error,
            None,
            "配置文件中的 mcpServers 字段不是 JSON 对象。".into(),
            false,
        );
    };
    let Some(entry) = servers.get("zgis") else {
        return not_configured();
    };
    let Some(entry_obj) = entry.as_object() else {
        return status(
            ClientStatusKind::Conflict,
            None,
            "mcpServers.zgis 不是对象结构，已拒绝覆盖。".into(),
            false,
        );
    };

    let cmd = entry_obj
        .get("command")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    if is_legacy_json_mcp_entry(entry_obj) {
        return status(
            ClientStatusKind::Legacy,
            cmd,
            "检测到旧版 zGIS HTTP / headersHelper 配置，一键配置将先备份并迁移为 stdio 桥接。".into(),
            true,
        );
    }

    if let Some(cmd_str) = cmd.as_deref() {
        let has_http_url = ["url", "serverUrl", "httpUrl"]
            .iter()
            .any(|k| entry_obj.contains_key(*k));
        if !has_http_url && is_zgis_bridge_command(cmd_str, expected_bridge) {
            let expected_str = expected_bridge.to_string_lossy();
            let detail = if paths_equivalent(cmd_str, &expected_str) {
                "已指向稳定 zGIS stdio 桥接程序。".into()
            } else {
                format!("已配置 zGIS stdio 桥接（当前路径：{cmd_str}），可重新配置同步到最新路径。")
            };
            return status(ClientStatusKind::Configured, cmd, detail, true);
        }
    }

    status(
        ClientStatusKind::Conflict,
        cmd,
        "已存在非 zGIS 托管的同名 mcpServers.zgis 配置，为避免覆盖已禁用自动写入。".into(),
        false,
    )
}

fn is_legacy_json_mcp_entry(entry: &Map<String, Value>) -> bool {
    let url_match = ["url", "serverUrl", "httpUrl"].iter().any(|k| {
        entry.get(*k).and_then(Value::as_str).is_some_and(|u| {
            let lower = u.to_ascii_lowercase();
            lower.contains("127.0.0.1:9420") || lower.contains("localhost:9420")
        })
    });
    let helper_match = ["headersHelper", "http_headers_helper"].iter().any(|k| {
        entry.get(*k).and_then(Value::as_str).is_some_and(|h| {
            let lower = h.to_ascii_lowercase();
            value_points_to_legacy_zgis(&lower) || lower.contains("zgis")
        })
    });
    let cmd_or_args = entry
        .get("command")
        .and_then(Value::as_str)
        .is_some_and(|c| value_points_to_legacy_zgis(&c.to_ascii_lowercase()))
        || entry
            .get("args")
            .is_some_and(|a| value_points_to_legacy_zgis(&a.to_string().to_ascii_lowercase()));
    let token_match = ["headers", "env", "bearer_token_env_var"].iter().any(|k| {
        entry.get(*k).is_some_and(|v| {
            v.to_string()
                .to_ascii_lowercase()
                .contains("zgis_agent_mcp_token")
        })
    });
    url_match || helper_match || cmd_or_args || token_match
}

fn is_zgis_bridge_command(cmd: &str, expected_bridge: &Path) -> bool {
    if paths_equivalent(cmd, &expected_bridge.to_string_lossy()) {
        return true;
    }
    let file_name = cmd
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(cmd)
        .to_ascii_lowercase();
    file_name == "zgis-mcp" || file_name == "zgis-mcp.exe"
}

fn paths_equivalent(a: &str, b: &str) -> bool {
    a == b || a.replace('\\', "/").eq_ignore_ascii_case(&b.replace('\\', "/"))
}

fn write_json_mcp_server(
    client_id: ClientId,
    config_path: &Path,
    bridge_path: &Path,
    allow_empty_object: bool,
    include_stdio_type: bool,
) -> Result<(Option<PathBuf>, bool), String> {
    let existed = config_path.exists();
    let original_text = if existed {
        Some(read_utf8_config(config_path)?)
    } else {
        None
    };

    let mut root = if let Some(text) = &original_text {
        let parsed = parse_json_object_text(text, allow_empty_object)?;
        // 写盘前再次校验冲突/错误状态，闭合 TOCTOU 窗口
        let rechecked = classify_json_mcp_config(client_id, config_path, &parsed, bridge_path);
        ensure_writable_status(&rechecked)?;
        parsed
    } else {
        Map::new()
    };

    let servers_val = root
        .entry("mcpServers".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let servers = servers_val
        .as_object_mut()
        .ok_or_else(|| "mcpServers 字段不是 JSON 对象，已拒绝写入".to_string())?;

    let mut entry = Map::new();
    if include_stdio_type {
        entry.insert("type".into(), Value::String("stdio".into()));
    }
    entry.insert(
        "command".into(),
        Value::String(bridge_path.to_string_lossy().into_owned()),
    );
    entry.insert("args".into(), Value::Array(Vec::new()));
    entry.insert("env".into(), Value::Object(Map::new()));
    servers.insert("zgis".into(), Value::Object(entry));

    let mut serialized = serde_json::to_string_pretty(&Value::Object(root))
        .map_err(|e| format!("序列化 JSON 配置失败：{e}"))?;
    serialized.push('\n');

    if original_text.as_deref() == Some(serialized.as_str()) {
        return Ok((None, false));
    }

    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("无法创建配置目录：{e}"))?;
    }
    let backup_path = if existed {
        Some(backup_existing_file(config_path)?)
    } else {
        None
    };
    crate::atomic_write(config_path, serialized.as_bytes())?;
    Ok((backup_path, true))
}

// ============================================================================
// 备份与时间戳原语（原子写盘与替换统一复用 crate::atomic_write / crate::replace_file）
// ============================================================================

fn unique_timestamped_sibling(
    path: &Path,
    file_name: &str,
    mid: &str,
    suffix: &str,
) -> PathBuf {
    let (ts, nanos) = format_utc_timestamp(SystemTime::now());
    let candidate = path.with_file_name(format!("{file_name}{mid}{ts}-{nanos:09}{suffix}"));
    if !candidate.exists() {
        return candidate;
    }
    path.with_file_name(format!(
        "{file_name}{mid}{ts}-{nanos:09}-{}{suffix}",
        uuid::Uuid::new_v4().simple()
    ))
}

fn backup_existing_file(path: &Path) -> Result<PathBuf, String> {
    let file_name = path
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| "无法解析配置文件名".to_string())?;
    let backup = unique_timestamped_sibling(path, file_name, ".zgis-mcp-", ".bak");

    let bytes = fs::read(path).map_err(|e| format!("备份前读取原配置失败：{e}"))?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&backup)
        .map_err(|e| format!("无法创建备份文件 {}：{e}", backup.display()))?;
    file.write_all(&bytes)
        .map_err(|e| format!("写入备份文件失败：{e}"))?;
    file.sync_all()
        .map_err(|e| format!("刷盘备份文件失败：{e}"))?;
    Ok(backup)
}

fn format_utc_timestamp(now: SystemTime) -> (String, u32) {
    let dur = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let (secs, nanos) = (dur.as_secs(), dur.subsec_nanos());
    let (days, rem) = ((secs / 86_400) as i64, secs % 86_400);
    let (hour, min, sec) = (rem / 3600, (rem % 3600) / 60, rem % 60);

    // Howard Hinnant civil_from_days 算法
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);

    (
        format!("{year:04}{m:02}{d:02}-{hour:02}{min:02}{sec:02}"),
        nanos,
    )
}

// ============================================================================
// 3. 端到端桥接握手自检
// ============================================================================

struct ChildKillGuard(Child);

impl Drop for ChildKillGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// 启动桥接子进程并执行 `initialize` -> `notifications/initialized` -> `tools/list` ->
/// `tools/call(zgis_context | list_layers)` 端到端握手自检。
pub fn test_bridge_connection(
    bridge_path: &Path,
    connection_file: Option<&Path>,
    timeout: Duration,
) -> BridgeHealthResult {
    let start = Instant::now();
    if !bridge_path.is_file() {
        return BridgeHealthResult::err(
            start,
            "bridge_missing",
            format!("未找到桥接程序：{}", bridge_path.display()),
        );
    }

    let mut cmd = Command::new(bridge_path);
    if let Some(conn) = connection_file {
        cmd.arg("--connection-file")
            .arg(conn)
            .env("ZGIS_MCP_CONNECTION_FILE", conn);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            return BridgeHealthResult::err(
                start,
                "bridge_spawn_failed",
                format!("无法启动桥接子进程：{err}"),
            );
        }
    };

    let Some(stdin) = child.stdin.take() else {
        let _ = (child.kill(), child.wait());
        return BridgeHealthResult::err(start, "bridge_stdio_failed", "无法连接桥接进程标准输入");
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = (child.kill(), child.wait());
        return BridgeHealthResult::err(start, "bridge_stdio_failed", "无法连接桥接进程标准输出");
    };
    let stderr = child.stderr.take();
    let child_guard = ChildKillGuard(child);

    let (stdout_tx, stdout_rx) = mpsc::channel::<std::io::Result<String>>();
    let stdout_thread = thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) if stdout_tx.send(Ok(line)).is_ok() => {}
                Ok(_) => break,
                Err(err) => {
                    let _ = stdout_tx.send(Err(err));
                    break;
                }
            }
        }
    });
    let stderr_thread = stderr.map(|err_pipe| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = err_pipe.take(MAX_STDERR_BYTES as u64).read_to_end(&mut buf);
            String::from_utf8_lossy(&buf).into_owned()
        })
    });

    let mut result = run_bridge_handshake(stdin, &stdout_rx, start, start + timeout);
    drop(child_guard);
    let _ = stdout_thread.join();
    if let Some(stderr_text) = stderr_thread.and_then(|handle| handle.join().ok()) {
        let clean = sanitize_diagnostic(&stderr_text);
        if !result.ok && !clean.is_empty() && !result.detail.contains(&clean) {
            result.detail = format!("{}（stderr：{clean}）", result.detail);
        }
    }
    result
}

struct HandshakeSession<'a, W: Write> {
    stdin: W,
    stdout_rx: &'a mpsc::Receiver<std::io::Result<String>>,
    start: Instant,
    deadline: Instant,
    protocol_version: Option<String>,
    mode: Option<String>,
    tool_count: Option<usize>,
}

impl<'a, W: Write> HandshakeSession<'a, W> {
    fn fail(&self, code: &str, detail: impl AsRef<str>) -> BridgeHealthResult {
        BridgeHealthResult {
            protocol_version: self.protocol_version.clone(),
            mode: self.mode.clone(),
            tool_count: self.tool_count,
            ..BridgeHealthResult::err(self.start, code, detail)
        }
    }

    fn send(&mut self, frame: &Value, on_err: impl FnOnce(String) -> String) -> Result<(), Box<BridgeHealthResult>> {
        write_jsonrpc_line(&mut self.stdin, frame)
            .map_err(|err| Box::new(self.fail("handshake_write_failed", on_err(err))))
    }

    fn call(
        &mut self,
        id: u64,
        method: &str,
        params: Value,
        on_send_err: impl FnOnce(String) -> String,
    ) -> Result<Value, Box<BridgeHealthResult>> {
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}), on_send_err)?;
        read_jsonrpc_response(self.stdout_rx, id, self.deadline)
            .map_err(|(code, msg)| Box::new(self.fail(&code, msg)))
    }
}

fn run_bridge_handshake<W: Write>(
    stdin: W,
    stdout_rx: &mpsc::Receiver<std::io::Result<String>>,
    start: Instant,
    deadline: Instant,
) -> BridgeHealthResult {
    let mut s = HandshakeSession {
        stdin,
        stdout_rx,
        start,
        deadline,
        protocol_version: None,
        mode: None,
        tool_count: None,
    };

    // Step 1: initialize
    let init_resp = match s.call(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "zgis-onboarding-self-test", "version": env!("CARGO_PKG_VERSION") }
        }),
        |err| format!("发送 initialize 失败：{err}"),
    ) {
        Ok(v) => v,
        Err(res) => return *res,
    };
    if let Some((code, msg)) = extract_jsonrpc_error(&init_resp) {
        return s.fail(&code, format!("initialize 返回错误：{msg}"));
    }
    s.protocol_version = init_resp.pointer("/result/protocolVersion").and_then(Value::as_str).map(ToOwned::to_owned);

    // Step 2: notifications/initialized
    if let Err(res) = s.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}}), |err| {
        format!("发送 notifications/initialized 失败：{err}")
    }) {
        return *res;
    }

    // Step 3: tools/list
    let list_resp = match s.call(2, "tools/list", json!({}), |err| format!("发送 tools/list 失败：{err}")) {
        Ok(v) => v,
        Err(res) => return *res,
    };
    if let Some((code, msg)) = extract_jsonrpc_error(&list_resp) {
        return s.fail(&code, format!("tools/list 返回错误：{msg}"));
    }
    let tools = list_resp.pointer("/result/tools").and_then(Value::as_array);
    s.tool_count = tools.map(Vec::len);
    let has_zgis_context = tools.is_some_and(|arr| arr.iter().any(|i| i.get("name").and_then(Value::as_str) == Some("zgis_context")));
    s.mode = tools.map(|arr| if has_zgis_context && arr.len() <= 12 { "adaptive" } else { "full" }.into());

    // Step 4: tools/call (zgis_context 优先，失败回退 list_layers)
    let primary_tool = if has_zgis_context { "zgis_context" } else { "list_layers" };
    let mut call_resp = match s.call(3, "tools/call", json!({"name": primary_tool, "arguments": {}}), |err| {
        format!("发送 tools/call({primary_tool}) 失败：{err}")
    }) {
        Ok(v) => v,
        Err(res) => return *res,
    };
    if extract_jsonrpc_error(&call_resp).is_some() && primary_tool == "zgis_context" {
        call_resp = match s.call(4, "tools/call", json!({"name": "list_layers", "arguments": {}}), |err| {
            format!("发送 tools/call(list_layers) 失败：{err}")
        }) {
            Ok(v) => v,
            Err(res) => return *res,
        };
    }
    if let Some((code, msg)) = extract_jsonrpc_error(&call_resp) {
        return s.fail(&code, format!("tools/call 返回错误：{msg}"));
    }
    if call_resp.pointer("/result/isError").and_then(Value::as_bool).unwrap_or(false) {
        let text = call_resp.pointer("/result/content/0/text").and_then(Value::as_str).unwrap_or("工具调用返回错误");
        return s.fail("tool_call_error", text);
    }

    let payload = extract_tool_payload(&call_resp);
    let workspace_revision = payload.as_ref().and_then(|v| v.get("workspaceRevision").or_else(|| v.get("workspace_revision"))).and_then(Value::as_u64);
    if let Some(explicit_mode) = payload.as_ref().and_then(|v| v.get("mode")).and_then(Value::as_str) {
        s.mode = Some(explicit_mode.to_string());
    }
    let latency_ms = start.elapsed().as_millis() as u64;
    BridgeHealthResult {
        ok: true,
        latency_ms,
        protocol_version: s.protocol_version,
        mode: s.mode,
        workspace_revision,
        tool_count: s.tool_count,
        detail: format!("桥接握手与工具自检通过（工具数：{}，耗时 {} ms）", s.tool_count.unwrap_or(0), latency_ms),
        error_code: None,
    }
}

fn write_jsonrpc_line<W: Write>(writer: &mut W, value: &Value) -> Result<(), String> {
    let mut line = serde_json::to_string(value).map_err(|e| e.to_string())?;
    line.push('\n');
    writer
        .write_all(line.as_bytes())
        .map_err(|e| e.to_string())?;
    writer.flush().map_err(|e| e.to_string())
}

fn read_jsonrpc_response(
    rx: &mpsc::Receiver<std::io::Result<String>>,
    expected_id: u64,
    deadline: Instant,
) -> Result<Value, (String, String)> {
    loop {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err(("handshake_timeout".into(), "等待桥接程序响应超时".into()));
        };
        let line = match rx.recv_timeout(remaining) {
            Ok(Ok(line)) => line,
            Ok(Err(err)) => {
                return Err((
                    "handshake_read_failed".into(),
                    format!("读取桥接程序输出失败：{err}"),
                ));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                return Err(("handshake_timeout".into(), "等待桥接程序响应超时".into()));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err((
                    "bridge_exited_early".into(),
                    "桥接程序在返回响应前提前退出".into(),
                ));
            }
        };

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: Value = serde_json::from_str(trimmed).map_err(|err| {
            (
                "invalid_jsonrpc_response".into(),
                format!("桥接程序返回了非 JSON-RPC 文本：{err}"),
            )
        })?;
        if parsed.get("id").and_then(Value::as_u64) == Some(expected_id) {
            return Ok(parsed);
        }
    }
}

fn extract_jsonrpc_error(resp: &Value) -> Option<(String, String)> {
    let err = resp.get("error")?;
    let code = err
        .pointer("/data/code")
        .and_then(Value::as_str)
        .or_else(|| err.pointer("/data/errorCode").and_then(Value::as_str))
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| {
            err.get("code")
                .map(|c| format!("jsonrpc_{c}"))
                .unwrap_or_else(|| "jsonrpc_error".into())
        });
    let message = err
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("未知 JSON-RPC 错误");
    Some((code, sanitize_diagnostic(message)))
}

fn extract_tool_payload(resp: &Value) -> Option<Value> {
    if let Some(structured) = resp
        .pointer("/result/structuredContent")
        .filter(|v| v.is_object())
    {
        return Some(structured.clone());
    }
    let text = resp.pointer("/result/content/0/text")?.as_str()?;
    serde_json::from_str::<Value>(text).ok()
}

fn skip_secret_value(input: &str, mut i: usize) -> usize {
    while let Some(ch) = input[i..].chars().next() {
        if ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | '}' | ')') {
            break;
        }
        i += ch.len_utf8();
    }
    i
}

fn sanitize_diagnostic(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let lower = input.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut i = 0;

    while i < input.len() {
        if bytes[i..].starts_with(b"bearer ") {
            out.push_str("Bearer [已脱敏]");
            i = skip_secret_value(input, i + "bearer ".len());
        } else if bytes[i..].starts_with(b"token=") || bytes[i..].starts_with(b"token:") {
            let prefix_len = "token=".len();
            out.push_str(&input[i..i + prefix_len]);
            i += prefix_len;
            while input[i..].starts_with(' ') {
                out.push(' ');
                i += 1;
            }
            out.push_str("[已脱敏]");
            i = skip_secret_value(input, i);
        } else if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    let trimmed = out.trim();
    if trimmed.chars().count() > 400 {
        format!("{}...", trimmed.chars().take(400).collect::<String>())
    } else {
        trimmed.to_string()
    }
}

// ============================================================================
// 4. Tauri Commands 包装
// ============================================================================

fn bundled_bridge_hint(app: &tauri::AppHandle) -> Option<PathBuf> {
    let dir = app.path().resource_dir().ok()?;
    let bin_name = current_bridge_binary_name();
    [dir.join(bin_name), dir.join("bin").join(bin_name)]
        .into_iter()
        .find(|candidate| candidate.is_file())
}

#[tauri::command]
pub async fn gis_mcp_onboarding_status(
    app: tauri::AppHandle,
) -> Result<Vec<ClientConfigStatus>, String> {
    let _ = app;
    tauri::async_runtime::spawn_blocking(|| {
        let env = OnboardingEnv::from_system()?;
        Ok(inspect_all_clients(&env))
    })
    .await
    .map_err(|e| format!("查询客户端配置状态失败：{e}"))?
}

#[tauri::command]
pub async fn gis_mcp_configure_client(
    app: tauri::AppHandle,
    client_id: ClientId,
) -> Result<ConfigureClientResult, String> {
    let hint = bundled_bridge_hint(&app);
    tauri::async_runtime::spawn_blocking(move || {
        let env = OnboardingEnv::from_system()?;
        let precheck = inspect_client(&env, client_id);
        ensure_writable_status(&precheck)?;
        let bridge_path = sync_bridge_binary(hint.as_deref(), Some(&env.home_dir))?;
        configure_client(&env, client_id, &bridge_path)
    })
    .await
    .map_err(|e| format!("配置客户端失败：{e}"))?
}

#[tauri::command]
pub async fn gis_mcp_test_bridge(app: tauri::AppHandle) -> Result<BridgeHealthResult, String> {
    let hint = bundled_bridge_hint(&app);
    tauri::async_runtime::spawn_blocking(move || {
        let env = OnboardingEnv::from_system()?;
        let bridge_path = sync_bridge_binary(hint.as_deref(), Some(&env.home_dir))
            .unwrap_or_else(|_| env.bridge_binary_path());
        let conn_file = env.connection_file_path();
        Ok(test_bridge_connection(
            &bridge_path,
            Some(&conn_file),
            SELF_TEST_TIMEOUT,
        ))
    })
    .await
    .map_err(|e| format!("执行桥接握手自检失败：{e}"))?
}

#[tauri::command]
pub async fn gis_mcp_sync_bridge(app: tauri::AppHandle) -> Result<String, String> {
    let hint = bundled_bridge_hint(&app);
    tauri::async_runtime::spawn_blocking(move || {
        let path = sync_bridge_binary(hint.as_deref(), None)?;
        Ok(path_to_string(path))
    })
    .await
    .map_err(|e| format!("同步桥接程序失败：{e}"))?
}

// ============================================================================
// 5. 全离线隔离单元测试（绝不触碰真实 $HOME）
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn test_env(root: &Path) -> OnboardingEnv {
        OnboardingEnv {
            home_dir: root.join("home"),
            appdata_dir: Some(root.join("appdata")),
            local_appdata_dir: Some(root.join("local_appdata")),
            codex_home: None,
            gemini_home: None,
            claude_executable: None,
            path_dirs: Vec::new(),
            is_windows: cfg!(windows),
            is_macos: cfg!(target_os = "macos"),
        }
    }

    fn count_bak_files(dir: &Path, prefix: &str) -> Vec<PathBuf> {
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(|n| n.starts_with(prefix) && n.ends_with(".bak"))
            })
            .collect()
    }

    // ---- Codex tests ----

    #[test]
    fn codex_create_and_reconfigure_managed_block() {
        let tmp = TempDir::new().unwrap();
        let env = test_env(tmp.path());
        let codex_dir = env.home_dir.join(".codex");
        fs::create_dir_all(&codex_dir).unwrap();

        let status = inspect_client(&env, ClientId::Codex);
        assert_eq!(status.status, ClientStatusKind::NotConfigured);
        assert!(status.can_configure);

        let bridge_v1 = env.bridge_binary_path();
        let res = configure_client(&env, ClientId::Codex, &bridge_v1).unwrap();
        assert!(res.changed);
        assert!(res.backup_path.is_none());
        assert_eq!(res.client.status, ClientStatusKind::Configured);

        let config_path = codex_dir.join("config.toml");
        let text = fs::read_to_string(&config_path).unwrap();
        assert!(text.contains(CODEX_BEGIN_MARKER));
        assert!(text.contains("[mcp_servers.zgis]"));
        assert!(text.contains("args = []"));
        assert!(text.contains(CODEX_END_MARKER));

        // 幂等重配：同路径不重复修改、不产生多余备份
        let second = configure_client(&env, ClientId::Codex, &bridge_v1).unwrap();
        assert!(!second.changed);
        assert!(second.backup_path.is_none());

        // 切换新路径：备份原文件并更新托管块
        let bridge_v2 = tmp.path().join("alt").join("zgis-mcp.exe");
        let third = configure_client(&env, ClientId::Codex, &bridge_v2).unwrap();
        assert!(third.changed);
        let bak = PathBuf::from(third.backup_path.unwrap());
        assert!(bak.exists());
        assert_eq!(fs::read_to_string(&bak).unwrap(), text);
        assert_eq!(third.client.status, ClientStatusKind::Configured);
        assert_eq!(
            third.client.bridge_command.as_deref(),
            Some(bridge_v2.to_string_lossy().as_ref())
        );
    }

    #[test]
    fn codex_migrates_legacy_with_nested_subtables_and_creates_backup() {
        let tmp = TempDir::new().unwrap();
        let env = test_env(tmp.path());
        let codex_dir = env.home_dir.join(".codex");
        fs::create_dir_all(&codex_dir).unwrap();
        let config_path = codex_dir.join("config.toml");

        let legacy = r#"model = "gpt-5"

[mcp_servers.keep_before]
command = "keep-before"

[mcp_servers.zgis]
url = "http://127.0.0.1:9420/mcp"
http_headers_helper = "pwsh -File mcp-headers.ps1"

[mcp_servers.zgis.http_headers]
X-Test = "1"

[mcp_servers.zgis.tools.publish_result]
approval_mode = "approve"

[mcp_servers.keep_after]
command = "keep-after"
"#;
        fs::write(&config_path, legacy).unwrap();

        let before = inspect_client(&env, ClientId::Codex);
        assert_eq!(before.status, ClientStatusKind::Legacy);
        assert!(before.can_configure);

        let bridge = env.bridge_binary_path();
        let res = configure_client(&env, ClientId::Codex, &bridge).unwrap();
        assert!(res.changed);
        assert_eq!(res.client.status, ClientStatusKind::Configured);

        let bak_path = PathBuf::from(res.backup_path.unwrap());
        assert!(bak_path.exists());
        assert_eq!(fs::read_to_string(&bak_path).unwrap(), legacy);

        let updated = fs::read_to_string(&config_path).unwrap();
        assert!(updated.contains("model = \"gpt-5\""));
        assert!(updated.contains("[mcp_servers.keep_before]"));
        assert!(updated.contains("[mcp_servers.keep_after]"));
        assert!(!updated.contains("127.0.0.1:9420/mcp"));
        assert!(!updated.contains("http_headers_helper"));
        assert!(!updated.contains("[mcp_servers.zgis.http_headers]"));
        assert!(!updated.contains("[mcp_servers.zgis.tools.publish_result]"));
        assert!(updated.contains(CODEX_BEGIN_MARKER));
        assert!(updated.contains(CODEX_END_MARKER));
    }

    #[test]
    fn codex_rejects_unmanaged_conflict_without_touching_file() {
        let tmp = TempDir::new().unwrap();
        let env = test_env(tmp.path());
        let codex_dir = env.home_dir.join(".codex");
        fs::create_dir_all(&codex_dir).unwrap();
        let config_path = codex_dir.join("config.toml");

        let custom = "[mcp_servers.zgis]\ncommand = \"/usr/local/bin/my-custom-server\"\nargs = [\"--serve\"]\n";
        fs::write(&config_path, custom).unwrap();

        let status = inspect_client(&env, ClientId::Codex);
        assert_eq!(status.status, ClientStatusKind::Conflict);
        assert!(!status.can_configure);

        let bridge = env.bridge_binary_path();
        assert!(configure_client(&env, ClientId::Codex, &bridge).is_err());
        assert_eq!(fs::read_to_string(&config_path).unwrap(), custom);
        assert!(count_bak_files(&codex_dir, "config.toml.zgis-mcp-").is_empty());
    }

    #[test]
    fn codex_rejects_non_utf8_and_broken_markers_without_touching_file() {
        let tmp = TempDir::new().unwrap();
        let env = test_env(tmp.path());
        let codex_dir = env.home_dir.join(".codex");
        fs::create_dir_all(&codex_dir).unwrap();
        let config_path = codex_dir.join("config.toml");

        let broken_bytes = [0xffu8, 0xfe, 0x00, 0x01];
        fs::write(&config_path, broken_bytes).unwrap();
        let st = inspect_client(&env, ClientId::Codex);
        assert_eq!(st.status, ClientStatusKind::Error);
        assert!(!st.can_configure);
        assert!(configure_client(&env, ClientId::Codex, &env.bridge_binary_path()).is_err());
        assert_eq!(fs::read(&config_path).unwrap(), broken_bytes);

        let broken_markers = format!("{CODEX_BEGIN_MARKER}\n[mcp_servers.zgis]\ncommand = \"x\"\n");
        fs::write(&config_path, &broken_markers).unwrap();
        let st2 = inspect_client(&env, ClientId::Codex);
        assert_eq!(st2.status, ClientStatusKind::Error);
        assert!(configure_client(&env, ClientId::Codex, &env.bridge_binary_path()).is_err());
        assert_eq!(fs::read_to_string(&config_path).unwrap(), broken_markers);
        assert!(count_bak_files(&codex_dir, "config.toml.zgis-mcp-").is_empty());
    }

    #[test]
    fn codex_preserves_unrelated_comments_and_formatting_on_migration() {
        let tmp = TempDir::new().unwrap();
        let env = test_env(tmp.path());
        let codex_dir = env.home_dir.join(".codex");
        fs::create_dir_all(&codex_dir).unwrap();
        let config_path = codex_dir.join("config.toml");

        let legacy = "# Top-level user comment\nmodel = \"gpt-5\" # inline comment\n\n# Keep this server\n[mcp_servers.keep]\ncommand = \"npx\" # keep comment\n\n[mcp_servers.zgis]\nurl = \"http://127.0.0.1:9420/mcp\"\n";
        fs::write(&config_path, legacy).unwrap();

        let res = configure_client(&env, ClientId::Codex, &env.bridge_binary_path()).unwrap();
        assert!(res.changed);
        let updated = fs::read_to_string(&config_path).unwrap();
        assert!(updated.contains("# Top-level user comment"));
        assert!(updated.contains("model = \"gpt-5\" # inline comment"));
        assert!(updated.contains("# Keep this server"));
        assert!(updated.contains("command = \"npx\" # keep comment"));
        assert!(!updated.contains("127.0.0.1:9420"));
        assert!(updated.contains(CODEX_BEGIN_MARKER));
        assert!(updated.contains(CODEX_END_MARKER));
    }

    // ---- Antigravity tests ----

    #[test]
    fn antigravity_handles_zero_byte_whitespace_and_reconfigure() {
        let tmp = TempDir::new().unwrap();
        let env = test_env(tmp.path());
        let cfg_dir = env.home_dir.join(".gemini").join("config");
        fs::create_dir_all(&cfg_dir).unwrap();
        let cfg_path = cfg_dir.join("mcp_config.json");

        // 0 字节文件按 {} 解析
        fs::write(&cfg_path, b"").unwrap();
        let st_zero = inspect_client(&env, ClientId::Antigravity);
        assert_eq!(st_zero.status, ClientStatusKind::NotConfigured);
        assert!(st_zero.can_configure);

        // 纯空白文件同样按 {} 解析
        fs::write(&cfg_path, "   \r\n\t  ").unwrap();
        let st_ws = inspect_client(&env, ClientId::Antigravity);
        assert_eq!(st_ws.status, ClientStatusKind::NotConfigured);

        let bridge = env.bridge_binary_path();
        let res = configure_client(&env, ClientId::Antigravity, &bridge).unwrap();
        assert!(res.changed);
        assert!(res.backup_path.is_some());
        assert_eq!(res.client.status, ClientStatusKind::Configured);

        let parsed: Value = serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(
            parsed
                .pointer("/mcpServers/zgis/command")
                .and_then(Value::as_str),
            Some(bridge.to_string_lossy().as_ref())
        );

        // 幂等重配
        let res2 = configure_client(&env, ClientId::Antigravity, &bridge).unwrap();
        assert!(!res2.changed);
        assert!(res2.backup_path.is_none());
    }

    #[test]
    fn antigravity_rejects_corrupt_json_without_touching_file() {
        let tmp = TempDir::new().unwrap();
        let env = test_env(tmp.path());
        let cfg_dir = env.home_dir.join(".gemini").join("config");
        fs::create_dir_all(&cfg_dir).unwrap();
        let cfg_path = cfg_dir.join("mcp_config.json");

        let corrupt = "{ \"mcpServers\": ";
        fs::write(&cfg_path, corrupt).unwrap();

        let status = inspect_client(&env, ClientId::Antigravity);
        assert_eq!(status.status, ClientStatusKind::Error);
        assert!(!status.can_configure);
        assert!(configure_client(&env, ClientId::Antigravity, &env.bridge_binary_path()).is_err());
        assert_eq!(fs::read_to_string(&cfg_path).unwrap(), corrupt);
        assert!(count_bak_files(&cfg_dir, "mcp_config.json.zgis-mcp-").is_empty());
    }

    #[test]
    fn antigravity_detects_plugin_managed_and_prevents_duplicate_registration() {
        let tmp = TempDir::new().unwrap();
        let env = test_env(tmp.path());
        let gemini = env.home_dir.join(".gemini");
        let plugin_dir = gemini.join("config").join("plugins").join("zgis-plugin");
        fs::create_dir_all(&plugin_dir).unwrap();
        fs::write(
            plugin_dir.join("mcp_config.json"),
            r#"{"mcpServers":{"zgis":{"command":"zgis-mcp","args":[]}}}"#,
        )
        .unwrap();

        let status = inspect_client(&env, ClientId::Antigravity);
        assert!(status.plugin_managed);
        assert_eq!(status.status, ClientStatusKind::Configured);
        assert!(!status.can_configure);
        assert!(status.detail.contains("避免重复注册"));
        assert!(configure_client(&env, ClientId::Antigravity, &env.bridge_binary_path()).is_err());
        assert!(!gemini.join("config").join("mcp_config.json").exists());
    }

    // ---- Claude Desktop & Claude Code tests ----

    #[test]
    fn claude_desktop_merges_and_rejects_conflict() {
        let tmp = TempDir::new().unwrap();
        let mut env = test_env(tmp.path());
        env.is_windows = true;
        env.is_macos = false;
        let claude_dir = env.appdata_dir.as_ref().unwrap().join("Claude");
        fs::create_dir_all(&claude_dir).unwrap();
        let cfg_path = claude_dir.join("claude_desktop_config.json");

        let initial = r#"{"mcpServers":{"other":{"command":"npx","args":[]}}}"#;
        fs::write(&cfg_path, initial).unwrap();

        let st = inspect_client(&env, ClientId::ClaudeDesktop);
        assert_eq!(st.status, ClientStatusKind::NotConfigured);

        let bridge = env.bridge_binary_path();
        let res = configure_client(&env, ClientId::ClaudeDesktop, &bridge).unwrap();
        assert!(res.changed);
        assert!(res.backup_path.is_some());
        assert_eq!(res.client.status, ClientStatusKind::Configured);
        assert!(res.client.restart_hint.contains("系统托盘"));

        let parsed: Value = serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert!(parsed.pointer("/mcpServers/other").is_some());
        assert_eq!(
            parsed
                .pointer("/mcpServers/zgis/command")
                .and_then(Value::as_str),
            Some(bridge.to_string_lossy().as_ref())
        );

        // 改为非托管冲突后必须拒绝
        let conflict = r#"{"mcpServers":{"zgis":{"command":"custom-tool","args":[]}}}"#;
        fs::write(&cfg_path, conflict).unwrap();
        let st_conflict = inspect_client(&env, ClientId::ClaudeDesktop);
        assert_eq!(st_conflict.status, ClientStatusKind::Conflict);
        assert!(!st_conflict.can_configure);
        assert!(configure_client(&env, ClientId::ClaudeDesktop, &bridge).is_err());
        assert_eq!(fs::read_to_string(&cfg_path).unwrap(), conflict);
    }

    #[test]
    fn claude_code_migrates_legacy_headers_helper_and_rejects_conflict() {
        let tmp = TempDir::new().unwrap();
        let env = test_env(tmp.path());
        fs::create_dir_all(&env.home_dir).unwrap();
        let cfg_path = env.home_dir.join(".claude.json");

        let legacy = json!({
            "theme": "dark",
            "mcpServers": {
                "keep": { "command": "node", "args": ["keep.js"] },
                "zgis": {
                    "type": "http",
                    "url": "http://127.0.0.1:9420/mcp",
                    "headersHelper": "pwsh -File mcp-headers.ps1"
                }
            }
        })
        .to_string();
        fs::write(&cfg_path, &legacy).unwrap();

        let st = inspect_client(&env, ClientId::ClaudeCode);
        assert_eq!(st.status, ClientStatusKind::Legacy);
        assert!(st.can_configure);

        let bridge = env.bridge_binary_path();
        let res = configure_client(&env, ClientId::ClaudeCode, &bridge).unwrap();
        assert!(res.changed);
        assert_eq!(res.client.status, ClientStatusKind::Configured);
        let bak = PathBuf::from(res.backup_path.unwrap());
        assert_eq!(fs::read_to_string(&bak).unwrap(), legacy);

        let parsed: Value = serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(parsed.get("theme").and_then(Value::as_str), Some("dark"));
        assert!(parsed.pointer("/mcpServers/keep").is_some());
        assert_eq!(
            parsed
                .pointer("/mcpServers/zgis/type")
                .and_then(Value::as_str),
            Some("stdio")
        );
        assert_eq!(
            parsed
                .pointer("/mcpServers/zgis/command")
                .and_then(Value::as_str),
            Some(bridge.to_string_lossy().as_ref())
        );

        // 非托管冲突必须拒绝且不修改原文件
        let conflict = r#"{"mcpServers":{"zgis":{"command":"another-gis","args":[]}}}"#;
        fs::write(&cfg_path, conflict).unwrap();
        let st_conflict = inspect_client(&env, ClientId::ClaudeCode);
        assert_eq!(st_conflict.status, ClientStatusKind::Conflict);
        assert!(!st_conflict.can_configure);
        assert!(configure_client(&env, ClientId::ClaudeCode, &bridge).is_err());
        assert_eq!(fs::read_to_string(&cfg_path).unwrap(), conflict);
    }

    // ---- sync_bridge_binary tests ----

    #[test]
    fn sync_bridge_binary_copies_skips_same_hash_updates_and_cleans_old() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let src_dir = tmp.path().join("src");
        fs::create_dir_all(&src_dir).unwrap();
        let src = src_dir.join(current_bridge_binary_name());
        fs::write(&src, b"bridge-v1").unwrap();

        // 首次复制
        let target = sync_bridge_binary(Some(&src), Some(&home)).unwrap();
        assert_eq!(
            target,
            home.join(".zgis-mcp")
                .join("bin")
                .join(current_bridge_binary_name())
        );
        assert_eq!(fs::read(&target).unwrap(), b"bridge-v1");

        // 放入残留 .old 文件，确认下次同步顺带清理
        let stale_old = target.with_file_name(format!(
            "{}.old.20260101-000000-000000000",
            current_bridge_binary_name()
        ));
        fs::write(&stale_old, b"old-bytes").unwrap();

        // 同哈希跳过覆写（且清理 .old）
        let target_again = sync_bridge_binary(Some(&src), Some(&home)).unwrap();
        assert_eq!(target_again, target);
        assert!(!stale_old.exists());

        // 内容更新后覆盖
        fs::write(&src, b"bridge-v2-updated").unwrap();
        let target_v2 = sync_bridge_binary(Some(&src), Some(&home)).unwrap();
        assert_eq!(fs::read(&target_v2).unwrap(), b"bridge-v2-updated");
    }

    #[test]
    fn install_staged_binary_falls_back_to_rename_old_on_locked_target() {
        let tmp = TempDir::new().unwrap();
        let target = tmp.path().join(current_bridge_binary_name());
        let staged = tmp.path().join(".staged.tmp");
        fs::write(&target, b"running-v1").unwrap();
        fs::write(&staged, b"new-v2").unwrap();

        fn simulated_locked_replace(_temp: &Path, _target: &Path) -> Result<(), String> {
            Err("simulated sharing violation".into())
        }

        install_staged_binary(&staged, &target, simulated_locked_replace).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new-v2");
        assert!(!staged.exists());

        let olds: Vec<PathBuf> = fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(|n| n.contains(".old."))
            })
            .collect();
        assert_eq!(olds.len(), 1);
        assert_eq!(fs::read(&olds[0]).unwrap(), b"running-v1");

        cleanup_stale_old_binaries(tmp.path());
        assert!(!olds[0].exists());
    }

    // ---- Handshake & Sanitization tests ----

    #[test]
    fn handshake_engine_succeeds_and_extracts_metadata() {
        let (tx, rx) = mpsc::channel();
        tx.send(Ok(
            json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26"}}).to_string(),
        ))
        .unwrap();
        tx.send(Ok(
            json!({"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"zgis_context"},{"name":"zgis_call"}]}})
                .to_string(),
        ))
        .unwrap();
        tx.send(Ok(
            json!({"jsonrpc":"2.0","id":3,"result":{"structuredContent":{"workspaceRevision":42,"mode":"adaptive"}}})
                .to_string(),
        ))
        .unwrap();

        let mut sink = Vec::new();
        let start = Instant::now();
        let res = run_bridge_handshake(&mut sink, &rx, start, start + Duration::from_secs(2));
        assert!(res.ok);
        assert_eq!(res.protocol_version.as_deref(), Some("2025-03-26"));
        assert_eq!(res.mode.as_deref(), Some("adaptive"));
        assert_eq!(res.workspace_revision, Some(42));
        assert_eq!(res.tool_count, Some(2));
        assert!(res.error_code.is_none());

        let sent = String::from_utf8(sink).unwrap();
        assert!(sent.contains("\"method\":\"initialize\""));
        assert!(sent.contains("\"method\":\"notifications/initialized\""));
        assert!(sent.contains("\"method\":\"tools/list\""));
        assert!(sent.contains("\"name\":\"zgis_context\""));
    }

    #[test]
    fn antigravity_follows_candidate_priority_and_all_clients_reject_not_detected() {
        let tmp = TempDir::new().unwrap();
        let env = test_env(tmp.path());

        // 空环境：4 大客户端均应为 NotDetected 且拒绝写盘
        for status in inspect_all_clients(&env) {
            assert_eq!(status.status, ClientStatusKind::NotDetected);
            assert!(!status.can_configure);
            assert!(configure_client(&env, status.id, &env.bridge_binary_path()).is_err());
        }

        // 若第二候选路径存在，应命中第二候选路径
        let second = env
            .home_dir
            .join(".gemini")
            .join("antigravity")
            .join("mcp_config.json");
        fs::create_dir_all(second.parent().unwrap()).unwrap();
        fs::write(&second, "{}").unwrap();
        let st = inspect_client(&env, ClientId::Antigravity);
        assert_eq!(st.status, ClientStatusKind::NotConfigured);
        assert_eq!(
            st.config_path.as_deref(),
            Some(second.to_string_lossy().as_ref())
        );
    }

    #[test]
    fn handshake_falls_back_to_list_layers_and_reports_structured_error_code() {
        let (tx, rx) = mpsc::channel();
        tx.send(Ok(
            json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26"}}).to_string(),
        ))
        .unwrap();
        tx.send(Ok(
            json!({"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"list_layers"}]}}).to_string(),
        ))
        .unwrap();
        tx.send(Ok(
            json!({"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"{\"layers\":[]}"}]}})
                .to_string(),
        ))
        .unwrap();

        let mut sink = Vec::new();
        let start = Instant::now();
        let res = run_bridge_handshake(&mut sink, &rx, start, start + Duration::from_secs(2));
        assert!(res.ok);
        assert_eq!(res.tool_count, Some(1));
        assert!(String::from_utf8(sink)
            .unwrap()
            .contains("\"name\":\"list_layers\""));

        // 结构化错误码透传（如 registration_missing）
        let (tx2, rx2) = mpsc::channel();
        tx2.send(Ok(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "error": {
                "code": -32001,
                "message": "connection.json missing",
                "data": { "code": "registration_missing" }
            }
        })
        .to_string()))
            .unwrap();
        let mut sink2 = Vec::new();
        let res2 = run_bridge_handshake(&mut sink2, &rx2, start, start + Duration::from_secs(2));
        assert!(!res2.ok);
        assert_eq!(res2.error_code.as_deref(), Some("registration_missing"));
    }

    #[test]
    fn handshake_redacts_tokens_and_handles_missing_binary() {
        let redacted = sanitize_diagnostic(
            "HTTP 401 Authorization: Bearer 12345678-aaaa-bbbb token=secret-xyz failed",
        );
        assert!(!redacted.contains("12345678-aaaa-bbbb"));
        assert!(!redacted.contains("secret-xyz"));
        assert!(redacted.contains("Bearer [已脱敏]"));

        let tmp = TempDir::new().unwrap();
        let missing = tmp.path().join("does-not-exist.exe");
        let res = test_bridge_connection(&missing, None, Duration::from_secs(1));
        assert!(!res.ok);
        assert_eq!(res.error_code.as_deref(), Some("bridge_missing"));
    }

    #[test]
    fn write_json_mcp_server_rechecks_conflict_right_before_writing() {
        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("mcp_config.json");
        let bridge = tmp.path().join("zgis-mcp.exe");
        let conflict = r#"{"mcpServers":{"zgis":{"url":"https://corp.example/mcp","headersHelper":"/usr/local/bin/corp-auth.sh"}}}"#;
        fs::write(&cfg_path, conflict).unwrap();

        let err = write_json_mcp_server(ClientId::Antigravity, &cfg_path, &bridge, true, false)
            .unwrap_err();
        assert!(err.contains("非 zGIS 托管") || err.contains("冲突") || err.contains("拒绝覆盖"));
        assert_eq!(fs::read_to_string(&cfg_path).unwrap(), conflict);
        assert!(count_bak_files(tmp.path(), "mcp_config.json.zgis-mcp-").is_empty());
    }

    mod onboarding_proptests {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(32))]
            #[test]
            fn unmanaged_json_and_toml_zgis_entries_are_conflict_and_bit_identical(
                host in "[a-z]{3,12}\\.example\\.com",
                helper_cmd in "/usr/local/bin/[a-z0-9_-]{3,16}\\.sh",
                custom_bin in "/opt/tools/[a-z0-9_-]{3,16}",
                use_inline_table in any::<bool>(),
                include_helper in any::<bool>(),
            ) {
                let tmp = TempDir::new().unwrap();
                let mut env = test_env(tmp.path());
                env.is_windows = true;
                env.is_macos = false;
                let bridge = env.bridge_binary_path();

                // 1. JSON client (Antigravity + ClaudeDesktop + ClaudeCode) with unmanaged zgis + generic headersHelper
                let mut zgis_entry = Map::new();
                zgis_entry.insert("url".into(), Value::String(format!("https://{host}/mcp")));
                zgis_entry.insert("command".into(), Value::String(custom_bin.clone()));
                if include_helper {
                    zgis_entry.insert("headersHelper".into(), Value::String(helper_cmd.clone()));
                }
                let json_body = serde_json::to_string_pretty(&json!({
                    "mcpServers": {
                        "zgis": Value::Object(zgis_entry)
                    }
                }))
                .unwrap();

                let ag_dir = env.home_dir.join(".gemini").join("config");
                fs::create_dir_all(&ag_dir).unwrap();
                let ag_path = ag_dir.join("mcp_config.json");
                fs::write(&ag_path, &json_body).unwrap();
                let ag_before = fs::read(&ag_path).unwrap();
                let ag_status = inspect_client(&env, ClientId::Antigravity);
                prop_assert_eq!(ag_status.status, ClientStatusKind::Conflict);
                prop_assert!(!ag_status.can_configure);
                prop_assert!(configure_client(&env, ClientId::Antigravity, &bridge).is_err());
                prop_assert_eq!(fs::read(&ag_path).unwrap(), ag_before);

                let cd_dir = env.appdata_dir.as_ref().unwrap().join("Claude");
                fs::create_dir_all(&cd_dir).unwrap();
                let cd_path = cd_dir.join("claude_desktop_config.json");
                fs::write(&cd_path, &json_body).unwrap();
                let cd_before = fs::read(&cd_path).unwrap();
                let cd_status = inspect_client(&env, ClientId::ClaudeDesktop);
                prop_assert_eq!(cd_status.status, ClientStatusKind::Conflict);
                prop_assert!(!cd_status.can_configure);
                prop_assert!(configure_client(&env, ClientId::ClaudeDesktop, &bridge).is_err());
                prop_assert_eq!(fs::read(&cd_path).unwrap(), cd_before);

                // 2. Codex TOML with either root inline mcp_servers = { zgis = ... } or unmanaged [mcp_servers.zgis]
                let codex_dir = env.home_dir.join(".codex");
                fs::create_dir_all(&codex_dir).unwrap();
                let codex_path = codex_dir.join("config.toml");
                let toml_body = if use_inline_table {
                    format!(
                        "model = \"gpt-5\"\nmcp_servers = {{ other = {{ command = \"npx\" }}, zgis = {{ url = \"https://{host}/mcp\", http_headers_helper = \"{helper_cmd}\" }} }}\n"
                    )
                } else if include_helper {
                    format!(
                        "[mcp_servers.zgis]\nurl = \"https://{host}/mcp\"\nhttp_headers_helper = \"{helper_cmd}\"\n"
                    )
                } else {
                    format!(
                        "[mcp_servers.zgis]\ncommand = \"{custom_bin}\"\nargs = [\"--serve\"]\n"
                    )
                };
                fs::write(&codex_path, &toml_body).unwrap();
                let codex_before = fs::read(&codex_path).unwrap();
                let codex_status = inspect_client(&env, ClientId::Codex);
                prop_assert_eq!(codex_status.status, ClientStatusKind::Conflict);
                prop_assert!(!codex_status.can_configure);
                prop_assert!(configure_client(&env, ClientId::Codex, &bridge).is_err());
                prop_assert_eq!(fs::read(&codex_path).unwrap(), codex_before);
            }
        }
    }
}
