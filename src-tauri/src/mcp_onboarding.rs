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
            .map(|value| std::env::split_paths(&value).collect())
            .unwrap_or_default();

        #[cfg(target_os = "macos")]
        {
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
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn resolve_system_home() -> Result<PathBuf, String> {
    if cfg!(windows) {
        if let Some(profile) = non_empty_env_path("USERPROFILE") {
            return Ok(profile);
        }
        if let Some(home) = non_empty_env_path("HOME") {
            return Ok(home);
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
///
/// - 同步前顺带清理同目录残留的 `zgis-mcp*.old.*` 文件（仍被占用则忽略）。
/// - 按 SHA-256 比对源与目标；一致则直接返回，不覆写。
/// - 若目标在 Windows 下因运行中文件锁无法直接覆盖，先将其重命名为 `zgis-mcp.exe.old.<timestamp>`，
///   再将同目录临时文件原子重命名到位。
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
        install_staged_binary(&temp, &target, replace_file)?;
        Ok(())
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
            let (ts, nanos) = format_utc_timestamp(SystemTime::now());
            let mut old_path = target.with_file_name(format!("{file_name}.old.{ts}-{nanos:09}"));
            if old_path.exists() {
                old_path = target.with_file_name(format!(
                    "{file_name}.old.{ts}-{nanos:09}-{}",
                    uuid::Uuid::new_v4().simple()
                ));
            }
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
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(OsStr::to_str) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if lower.starts_with("zgis-mcp") && lower.contains(".old.") {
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
            for candidate in [hint.join(bin_name), hint.join("bin").join(bin_name)] {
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
            exe_dir.join("bin").join(bin_name),
            exe_dir.join("resources").join(bin_name),
            exe_dir.join("resources").join("bin").join(bin_name),
        ];
        #[cfg(target_os = "macos")]
        if let Some(contents_dir) = exe_dir.parent() {
            candidates.push(contents_dir.join("Resources").join(bin_name));
            candidates.push(contents_dir.join("Resources").join("bin").join(bin_name));
        }
        for ancestor in exe_dir.ancestors().take(5) {
            candidates.push(
                ancestor
                    .join("crates")
                    .join("zgis-mcp-bridge")
                    .join("target")
                    .join("release")
                    .join(bin_name),
            );
            candidates.push(
                ancestor
                    .join("crates")
                    .join("zgis-mcp-bridge")
                    .join("target")
                    .join("debug")
                    .join(bin_name),
            );
        }
        for candidate in candidates {
            if candidate.is_file() {
                return Ok(candidate);
            }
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
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    Ok(out)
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
        ClientId::ClaudeCode => inspect_claude_code(env),
        ClientId::Antigravity => inspect_antigravity(env),
        ClientId::ClaudeDesktop => inspect_claude_desktop(env),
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
        ClientId::ClaudeCode => configure_claude_code(env, bridge_path, &current),
        ClientId::Antigravity => configure_antigravity(env, bridge_path, &current),
        ClientId::ClaudeDesktop => configure_claude_desktop(env, bridge_path, &current),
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
// 2A. Codex (TOML 托管块与历史嵌套表清理)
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
    unmanaged_zgis_lines: Vec<usize>,
}

fn inspect_codex(env: &OnboardingEnv) -> ClientConfigStatus {
    let (config_path, detected) = codex_config_path(env);
    if !detected {
        return make_status(
            ClientId::Codex,
            ClientStatusKind::NotDetected,
            Some(config_path),
            None,
            false,
            "未检测到 Codex 配置目录（~/.codex 或 CODEX_HOME）及 codex CLI。",
            false,
        );
    }
    if !config_path.exists() {
        return make_status(
            ClientId::Codex,
            ClientStatusKind::NotConfigured,
            Some(config_path),
            None,
            false,
            "已检测到 Codex，尚未配置 zGIS MCP。",
            true,
        );
    }

    let text = match read_utf8_config(&config_path) {
        Ok(text) => text,
        Err(err) => {
            return make_status(
                ClientId::Codex,
                ClientStatusKind::Error,
                Some(config_path),
                None,
                false,
                err,
                false,
            );
        }
    };

    let parsed = analyze_codex_toml(&text, &env.bridge_binary_path());
    make_status(
        ClientId::Codex,
        parsed.status,
        Some(config_path),
        parsed.bridge_command,
        false,
        parsed.detail,
        parsed.can_configure,
    )
}

fn configure_codex(
    env: &OnboardingEnv,
    bridge_path: &Path,
    current: &ClientConfigStatus,
) -> Result<ConfigureClientResult, String> {
    let (config_path, _) = codex_config_path(env);
    let existed = config_path.exists();
    let original = if existed {
        read_utf8_config(&config_path)?
    } else {
        String::new()
    };

    let analysis = analyze_codex_toml(&original, bridge_path);
    match analysis.status {
        ClientStatusKind::NotConfigured
        | ClientStatusKind::Configured
        | ClientStatusKind::Legacy => {}
        ClientStatusKind::Conflict => {
            return Err("Codex 存在非托管同名 zgis 配置，已拒绝覆盖。".into());
        }
        ClientStatusKind::Error | ClientStatusKind::NotDetected => {
            return Err(format!("Codex 配置文件无法安全写入：{}", analysis.detail));
        }
    }

    let rendered = render_updated_codex_toml(&original, &analysis, bridge_path);
    if existed && rendered == original {
        let updated = inspect_codex(env);
        return Ok(ConfigureClientResult {
            client: updated,
            backup_path: None,
            changed: false,
            message: "Codex 已指向当前 zGIS 桥接程序，无需重复写入。".into(),
        });
    }

    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("无法创建 Codex 配置目录：{e}"))?;
    }
    let backup_path = if existed {
        Some(backup_existing_file(&config_path)?)
    } else {
        None
    };
    atomic_write_bytes(&config_path, rendered.as_bytes())?;

    let updated = inspect_codex(env);
    let message = match current.status {
        ClientStatusKind::Legacy => {
            "已备份旧配置并清理历史 [mcp_servers.zgis] 配置，升级为 zGIS stdio 桥接托管块。".into()
        }
        ClientStatusKind::Configured => "已备份并更新 Codex 中的 zGIS MCP 托管块。".into(),
        _ => "已将 zGIS MCP 托管块写入 Codex 配置。".into(),
    };
    Ok(ConfigureClientResult {
        client: updated,
        backup_path: backup_path.map(path_to_string),
        changed: true,
        message,
    })
}

fn analyze_codex_toml(raw: &str, expected_bridge: &Path) -> CodexInspection {
    let has_bom = raw.starts_with('\u{feff}');
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let newline = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let lines: Vec<&str> = split_lines_preserve_empty(content);

    // 1. 定位托管块标记
    let mut begin_indices = Vec::new();
    let mut end_indices = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed == CODEX_BEGIN_MARKER {
            begin_indices.push(idx);
        } else if trimmed == CODEX_END_MARKER {
            end_indices.push(idx);
        }
    }
    if begin_indices.len() > 1
        || end_indices.len() > 1
        || begin_indices.len() != end_indices.len()
        || (begin_indices.len() == 1 && begin_indices[0] >= end_indices[0])
    {
        return CodexInspection {
            status: ClientStatusKind::Error,
            bridge_command: None,
            detail: "Codex 配置中的 zGIS 托管块标记不完整或重复。".into(),
            can_configure: false,
            newline,
            has_bom,
            managed_range: None,
            unmanaged_zgis_lines: Vec::new(),
        };
    }
    let managed_range = if begin_indices.len() == 1 {
        Some((begin_indices[0], end_indices[0]))
    } else {
        None
    };

    // 2. 逐行解析 TOML 表结构，识别托管块内外的 zgis 表/嵌套子表、行内键及根级行内 mcp_servers 表
    let mut in_multiline: Option<&'static str> = None;
    let mut current_section: Vec<String> = Vec::new();
    let mut in_zgis_section = false;
    let mut managed_lines_text = Vec::new();
    let mut unmanaged_zgis_lines = Vec::new();
    let mut unmanaged_zgis_text = Vec::new();
    let mut root_inline_table_depth: usize = 0;
    let mut root_inline_bracket_depth: usize = 0;
    let mut root_inline_expect_key = false;
    let mut root_inline_key_buf = String::new();
    let mut has_inline_mcp_servers_conflict = false;

    for (idx, line) in lines.iter().enumerate() {
        let inside_managed = managed_range.is_some_and(|(b, e)| idx >= b && idx <= e);
        if inside_managed {
            managed_lines_text.push(*line);
            if managed_range.is_some_and(|(_, e)| idx == e) {
                // 托管块结束后不再吞并后续用户注释或空行
                in_zgis_section = false;
            }
        }

        if let Some(delim) = in_multiline {
            if !inside_managed && in_zgis_section {
                unmanaged_zgis_lines.push(idx);
                unmanaged_zgis_text.push(*line);
            }
            if contains_unescaped_multiline_close(line, delim) {
                in_multiline = None;
            }
            continue;
        }

        if root_inline_table_depth > 0 {
            scan_inline_table_chunk(
                line,
                &mut root_inline_table_depth,
                &mut root_inline_bracket_depth,
                &mut root_inline_expect_key,
                &mut root_inline_key_buf,
                &mut has_inline_mcp_servers_conflict,
            );
            continue;
        }

        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            if !inside_managed && in_zgis_section {
                unmanaged_zgis_lines.push(idx);
            }
            continue;
        }

        if trimmed.starts_with('[') {
            match parse_toml_table_header(trimmed) {
                Ok(segments) => {
                    in_zgis_section = is_zgis_toml_section(&segments);
                    current_section = segments;
                    if !inside_managed && in_zgis_section {
                        unmanaged_zgis_lines.push(idx);
                        unmanaged_zgis_text.push(*line);
                    }
                }
                Err(err) => {
                    return CodexInspection {
                        status: ClientStatusKind::Error,
                        bridge_command: None,
                        detail: format!("Codex TOML 表头语法无效（第 {} 行）：{err}", idx + 1),
                        can_configure: false,
                        newline,
                        has_bom,
                        managed_range,
                        unmanaged_zgis_lines: Vec::new(),
                    };
                }
            }
            continue;
        }

        // 检测根级行内表 mcp_servers = { ... zgis = ... }
        if !inside_managed && current_section.is_empty() {
            if let Some((lhs, rhs)) = split_toml_key_value(trimmed) {
                if parse_toml_dotted_keys(lhs).ok().as_deref() == Some(&["mcp_servers".to_string()])
                    && rhs.trim_start().starts_with('{')
                {
                    scan_inline_table_chunk(
                        rhs,
                        &mut root_inline_table_depth,
                        &mut root_inline_bracket_depth,
                        &mut root_inline_expect_key,
                        &mut root_inline_key_buf,
                        &mut has_inline_mcp_servers_conflict,
                    );
                    continue;
                }
            }
        }

        // 普通键值行
        let line_targets_zgis = in_zgis_section || is_zgis_inline_key(&current_section, trimmed);
        if !inside_managed && line_targets_zgis {
            unmanaged_zgis_lines.push(idx);
            unmanaged_zgis_text.push(*line);
        }

        if let Some(delim) = detect_unclosed_multiline_start(trimmed) {
            in_multiline = Some(delim);
        }
    }

    if in_multiline.is_some() || root_inline_table_depth > 0 {
        return CodexInspection {
            status: ClientStatusKind::Error,
            bridge_command: None,
            detail: "Codex TOML 存在未闭合的多行字符串。".into(),
            can_configure: false,
            newline,
            has_bom,
            managed_range,
            unmanaged_zgis_lines: Vec::new(),
        };
    }

    // 3. 分类：先检查托管块外是否存在 zgis 配置（含根级行内 mcp_servers 表）
    if has_inline_mcp_servers_conflict {
        return CodexInspection {
            status: ClientStatusKind::Conflict,
            bridge_command: None,
            detail: "检测到非 zGIS 托管的 [mcp_servers.zgis] 配置，为避免误覆盖已禁用一键写入。"
                .into(),
            can_configure: false,
            newline,
            has_bom,
            managed_range,
            unmanaged_zgis_lines: Vec::new(),
        };
    }

    if !unmanaged_zgis_text.is_empty() {
        let is_legacy = is_legacy_codex_block(&unmanaged_zgis_text);
        if is_legacy {
            return CodexInspection {
                status: ClientStatusKind::Legacy,
                bridge_command: extract_toml_string_field(&unmanaged_zgis_text, "command"),
                detail: "检测到旧版 zGIS HTTP/headers_helper 配置（含嵌套子表），一键配置将先备份并迁移为 stdio 桥接。"
                    .into(),
                can_configure: true,
                newline,
                has_bom,
                managed_range,
                unmanaged_zgis_lines,
            };
        }
        return CodexInspection {
            status: ClientStatusKind::Conflict,
            bridge_command: extract_toml_string_field(&unmanaged_zgis_text, "command"),
            detail: "检测到非 zGIS 托管的 [mcp_servers.zgis] 配置，为避免误覆盖已禁用一键写入。"
                .into(),
            can_configure: false,
            newline,
            has_bom,
            managed_range,
            unmanaged_zgis_lines,
        };
    }

    // 4. 仅存在托管块
    if managed_range.is_some() {
        if is_legacy_codex_block(&managed_lines_text) {
            return CodexInspection {
                status: ClientStatusKind::Legacy,
                bridge_command: extract_toml_string_field(&managed_lines_text, "command"),
                detail: "检测到旧版 zGIS 托管块，一键配置将升级为 stdio 桥接。".into(),
                can_configure: true,
                newline,
                has_bom,
                managed_range,
                unmanaged_zgis_lines: Vec::new(),
            };
        }
        let command = extract_toml_string_field(&managed_lines_text, "command");
        let expected_str = expected_bridge.to_string_lossy();
        let detail = match &command {
            Some(cmd) if paths_equivalent(cmd, &expected_str) => {
                "已由 zGIS 托管并指向稳定 stdio 桥接程序。".into()
            }
            Some(cmd) => {
                format!("已存在 zGIS 托管块（当前路径：{cmd}），可重新配置同步到当前桥接路径。")
            }
            None => "已存在 zGIS 托管块，但缺少 command 字段，建议重新配置修复。".into(),
        };
        return CodexInspection {
            status: ClientStatusKind::Configured,
            bridge_command: command,
            detail,
            can_configure: true,
            newline,
            has_bom,
            managed_range,
            unmanaged_zgis_lines: Vec::new(),
        };
    }

    // 5. 未配置
    CodexInspection {
        status: ClientStatusKind::NotConfigured,
        bridge_command: None,
        detail: "Codex 配置正常，尚未注册 zGIS MCP。".into(),
        can_configure: true,
        newline,
        has_bom,
        managed_range: None,
        unmanaged_zgis_lines: Vec::new(),
    }
}

fn render_updated_codex_toml(raw: &str, analysis: &CodexInspection, bridge_path: &Path) -> String {
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let lines = split_lines_preserve_empty(content);
    let mut kept: Vec<&str> = Vec::with_capacity(lines.len());

    for (idx, line) in lines.iter().enumerate() {
        let in_managed = analysis
            .managed_range
            .is_some_and(|(b, e)| idx >= b && idx <= e);
        let in_unmanaged_zgis = analysis.unmanaged_zgis_lines.binary_search(&idx).is_ok();
        if !in_managed && !in_unmanaged_zgis {
            kept.push(*line);
        }
    }

    // 清理末尾多余空行，保持配置文件整洁
    while kept.last().is_some_and(|line| line.trim().is_empty()) {
        kept.pop();
    }

    let nl = analysis.newline;
    let escaped_cmd = escape_toml_basic_string(&bridge_path.to_string_lossy());
    let block = format!(
        "{CODEX_BEGIN_MARKER}{nl}[mcp_servers.zgis]{nl}command = \"{escaped_cmd}\"{nl}args = []{nl}{CODEX_END_MARKER}{nl}"
    );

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
    out
}

fn split_lines_preserve_empty(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    text.lines().collect()
}

fn value_points_to_legacy_zgis(lower: &str) -> bool {
    lower.contains("127.0.0.1:9420")
        || lower.contains("localhost:9420")
        || lower.contains("mcp-headers.ps1")
        || lower.contains("mcp-headers.sh")
        || lower.contains("mcp-headers-macos.sh")
        || lower.contains("zgis_agent_mcp_token")
}

fn is_legacy_codex_block(lines: &[&str]) -> bool {
    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('[') {
            continue;
        }
        let Some((lhs, rhs)) = split_toml_key_value(trimmed) else {
            continue;
        };
        let lhs_lower = lhs.to_ascii_lowercase();
        let rhs_lower = rhs.to_ascii_lowercase();
        if value_points_to_legacy_zgis(&rhs_lower) {
            return true;
        }
        let is_helper_key = lhs_lower == "http_headers_helper"
            || lhs_lower == "headershelper"
            || lhs_lower.ends_with(".http_headers_helper")
            || lhs_lower.ends_with(".headershelper");
        if is_helper_key && rhs_lower.contains("zgis") {
            return true;
        }
    }
    false
}

fn scan_inline_table_chunk(
    text: &str,
    depth: &mut usize,
    bracket_depth: &mut usize,
    expect_key: &mut bool,
    key_buf: &mut String,
    found_zgis: &mut bool,
) {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for ch in text.chars() {
        if in_double {
            if *depth == 1 && *bracket_depth == 0 && *expect_key {
                key_buf.push(ch);
            }
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            continue;
        }
        if in_single {
            if *depth == 1 && *bracket_depth == 0 && *expect_key {
                key_buf.push(ch);
            }
            if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        match ch {
            '#' => break,
            '"' => {
                in_double = true;
                if *depth == 1 && *bracket_depth == 0 && *expect_key {
                    key_buf.push(ch);
                }
            }
            '\'' => {
                in_single = true;
                if *depth == 1 && *bracket_depth == 0 && *expect_key {
                    key_buf.push(ch);
                }
            }
            '{' => {
                *depth += 1;
                if *depth == 1 {
                    *expect_key = true;
                    key_buf.clear();
                }
            }
            '}' => {
                *depth = depth.saturating_sub(1);
                if *depth == 0 {
                    *expect_key = false;
                    key_buf.clear();
                    break;
                }
            }
            '[' => {
                *bracket_depth += 1;
            }
            ']' => {
                *bracket_depth = bracket_depth.saturating_sub(1);
            }
            '=' if *depth == 1 && *bracket_depth == 0 && *expect_key => {
                if let Ok(segs) = parse_toml_dotted_keys(key_buf.trim()) {
                    if segs.first().map(String::as_str) == Some("zgis") {
                        *found_zgis = true;
                    }
                }
                *expect_key = false;
                key_buf.clear();
            }
            ',' if *depth == 1 && *bracket_depth == 0 => {
                *expect_key = true;
                key_buf.clear();
            }
            _ => {
                if *depth == 1 && *bracket_depth == 0 && *expect_key {
                    key_buf.push(ch);
                }
            }
        }
    }
}

fn is_zgis_toml_section(segments: &[String]) -> bool {
    segments.len() >= 2 && segments[0] == "mcp_servers" && segments[1] == "zgis"
}

fn is_zgis_inline_key(current_section: &[String], trimmed_line: &str) -> bool {
    let Some((lhs, _)) = split_toml_key_value(trimmed_line) else {
        return false;
    };
    let Ok(key_segments) = parse_toml_dotted_keys(lhs) else {
        return false;
    };
    let mut full = current_section.to_vec();
    full.extend(key_segments);
    is_zgis_toml_section(&full)
}

fn parse_toml_table_header(trimmed: &str) -> Result<Vec<String>, String> {
    let is_array = trimmed.starts_with("[[");
    let rest = if is_array {
        &trimmed[2..]
    } else {
        &trimmed[1..]
    };

    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut close_idx = None;
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let ch = bytes[i] as char;
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else if ch == '"' {
            in_double = true;
        } else if ch == '\'' {
            in_single = true;
        } else if ch == ']' {
            if is_array {
                if i + 1 < bytes.len() && bytes[i + 1] == b']' {
                    close_idx = Some(i);
                    break;
                }
                return Err("数组表头缺少闭合 `]]`".into());
            } else {
                close_idx = Some(i);
                break;
            }
        }
        i += 1;
    }

    let Some(end) = close_idx else {
        return Err("表头缺少闭合 `]`".into());
    };
    let inner = &rest[..end];
    let trailing = rest[end + if is_array { 2 } else { 1 }..].trim();
    if !trailing.is_empty() && !trailing.starts_with('#') {
        return Err("表头尾部存在非法内容".into());
    }
    parse_toml_dotted_keys(inner)
}

fn parse_toml_dotted_keys(input: &str) -> Result<Vec<String>, String> {
    let mut segments = Vec::new();
    let mut chars = input.chars().peekable();

    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        let Some(&ch) = chars.peek() else {
            break;
        };
        let seg = if ch == '"' {
            chars.next();
            let mut s = String::new();
            let mut escaped = false;
            let mut closed = false;
            for c in chars.by_ref() {
                if escaped {
                    match c {
                        '\\' => s.push('\\'),
                        '"' => s.push('"'),
                        'n' => s.push('\n'),
                        'r' => s.push('\r'),
                        't' => s.push('\t'),
                        other => s.push(other),
                    }
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    closed = true;
                    break;
                } else {
                    s.push(c);
                }
            }
            if !closed {
                return Err("键名双引号未闭合".into());
            }
            s
        } else if ch == '\'' {
            chars.next();
            let mut s = String::new();
            let mut closed = false;
            for c in chars.by_ref() {
                if c == '\'' {
                    closed = true;
                    break;
                }
                s.push(c);
            }
            if !closed {
                return Err("键名单引号未闭合".into());
            }
            s
        } else {
            let mut s = String::new();
            while let Some(&c) = chars.peek() {
                if c == '.' || c.is_whitespace() {
                    break;
                }
                s.push(c);
                chars.next();
            }
            if s.is_empty() {
                return Err("存在空表名段".into());
            }
            s
        };
        segments.push(seg);

        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        match chars.peek() {
            Some('.') => {
                chars.next();
            }
            None => break,
            Some(other) => return Err(format!("表名中出现意外字符 `{other}`")),
        }
    }

    if segments.is_empty() {
        return Err("表名为空".into());
    }
    Ok(segments)
}

fn split_toml_key_value(line: &str) -> Option<(&str, &str)> {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else if ch == '"' {
            in_double = true;
        } else if ch == '\'' {
            in_single = true;
        } else if ch == '=' {
            return Some((line[..idx].trim(), line[idx + 1..].trim()));
        } else if ch == '#' {
            return None;
        }
    }
    None
}

fn extract_toml_string_field(lines: &[&str], field: &str) -> Option<String> {
    for line in lines {
        let trimmed = line.trim();
        let Some((lhs, rhs)) = split_toml_key_value(trimmed) else {
            continue;
        };
        if lhs != field {
            continue;
        }
        if let Some(val) = parse_toml_string_value(rhs) {
            return Some(val);
        }
    }
    None
}

fn parse_toml_string_value(rhs: &str) -> Option<String> {
    let s = rhs.trim();
    if let Some(rest) = s.strip_prefix('"') {
        let mut out = String::new();
        let mut escaped = false;
        for ch in rest.chars() {
            if escaped {
                match ch {
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    other => out.push(other),
                }
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                return Some(out);
            } else {
                out.push(ch);
            }
        }
        None
    } else if let Some(rest) = s.strip_prefix('\'') {
        let end = rest.find('\'')?;
        Some(rest[..end].to_string())
    } else {
        None
    }
}

fn escape_toml_basic_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

fn detect_unclosed_multiline_start(trimmed: &str) -> Option<&'static str> {
    let (_, rhs) = split_toml_key_value(trimmed)?;
    let val = rhs.trim();
    if val
        .strip_prefix("\"\"\"")
        .is_some_and(|after| !contains_unescaped_multiline_close(after, "\"\"\""))
    {
        return Some("\"\"\"");
    }
    if val
        .strip_prefix("'''")
        .is_some_and(|after| !after.contains("'''"))
    {
        return Some("'''");
    }
    None
}

fn contains_unescaped_multiline_close(text: &str, delim: &str) -> bool {
    if delim == "'''" {
        return text.contains("'''");
    }
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if &bytes[i..i + 3] == b"\"\"\"" {
            return true;
        }
        i += 1;
    }
    false
}

// ----------------------------------------------------------------------------
// 2B. Antigravity
// ----------------------------------------------------------------------------

fn antigravity_paths(env: &OnboardingEnv) -> (PathBuf, PathBuf, bool) {
    let gemini_home = env
        .gemini_home
        .clone()
        .unwrap_or_else(|| env.home_dir.join(".gemini"));
    let candidates = [
        gemini_home.join("config").join("mcp_config.json"),
        gemini_home.join("antigravity").join("mcp_config.json"),
        gemini_home.join("antigravity-ide").join("mcp_config.json"),
        gemini_home.join("antigravity-cli").join("mcp_config.json"),
    ];

    if let Some(existing) = candidates.iter().find(|path| path.exists()) {
        return (gemini_home, existing.clone(), true);
    }

    let detected = env.gemini_home.is_some()
        || gemini_home.is_dir()
        || candidates
            .iter()
            .any(|path| path.parent().is_some_and(Path::is_dir));
    (gemini_home, candidates[0].clone(), detected)
}

fn detect_antigravity_plugin_managed(gemini_home: &Path) -> Option<PathBuf> {
    let plugins_dir = gemini_home.join("config").join("plugins");
    let entries = fs::read_dir(&plugins_dir).ok()?;
    let mut plugin_configs: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path().join("mcp_config.json"))
        .filter(|path| path.is_file())
        .collect();
    plugin_configs.sort();

    for cfg_path in plugin_configs {
        let Ok(text) = read_utf8_config(&cfg_path) else {
            continue;
        };
        if text.trim().is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if value
            .get("mcpServers")
            .and_then(Value::as_object)
            .is_some_and(|servers| servers.contains_key("zgis"))
        {
            return Some(cfg_path);
        }
    }
    None
}

fn inspect_antigravity(env: &OnboardingEnv) -> ClientConfigStatus {
    let (gemini_home, config_path, detected) = antigravity_paths(env);
    let plugin_path = detect_antigravity_plugin_managed(&gemini_home);
    let plugin_managed = plugin_path.is_some();

    if !detected && !plugin_managed {
        return make_status(
            ClientId::Antigravity,
            ClientStatusKind::NotDetected,
            Some(config_path),
            None,
            false,
            "未检测到 Antigravity（~/.gemini 或 GEMINI_HOME）目录。",
            false,
        );
    }

    let plugin_note = plugin_path.as_ref().map(|p| {
        format!(
            "检测到插件配置已包含 zgis（{}），为避免重复注册一般无需在用户配置中再次写入。",
            p.display()
        )
    });

    if !config_path.exists() {
        if let Some(note) = plugin_note {
            return make_status(
                ClientId::Antigravity,
                ClientStatusKind::Configured,
                Some(config_path),
                None,
                true,
                note,
                false,
            );
        }
        return make_status(
            ClientId::Antigravity,
            ClientStatusKind::NotConfigured,
            Some(config_path),
            None,
            false,
            "已检测到 Antigravity，尚未配置 zGIS MCP。",
            true,
        );
    }

    let root = match read_json_object_config(&config_path, true) {
        Ok(root) => root,
        Err(err) => {
            return make_status(
                ClientId::Antigravity,
                ClientStatusKind::Error,
                Some(config_path),
                None,
                plugin_managed,
                err,
                false,
            );
        }
    };

    let mut status = classify_json_mcp_config(
        ClientId::Antigravity,
        &config_path,
        &root,
        &env.bridge_binary_path(),
    );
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
    status
}

fn configure_antigravity(
    env: &OnboardingEnv,
    bridge_path: &Path,
    current: &ClientConfigStatus,
) -> Result<ConfigureClientResult, String> {
    let (_, config_path, _) = antigravity_paths(env);
    let (backup_path, changed) =
        write_json_mcp_server(ClientId::Antigravity, &config_path, bridge_path, true, false)?;
    let updated = inspect_antigravity(env);
    let message = if !changed {
        "Antigravity 已指向当前 zGIS 桥接程序，无需重复写入。".into()
    } else if current.status == ClientStatusKind::Legacy {
        "已备份旧配置并迁移 Antigravity 的 zGIS MCP 为 stdio 桥接。".into()
    } else {
        "已将 zGIS MCP 写入 Antigravity 配置。".into()
    };
    Ok(ConfigureClientResult {
        client: updated,
        backup_path: backup_path.map(path_to_string),
        changed,
        message,
    })
}

// ----------------------------------------------------------------------------
// 2C. Claude Desktop
// ----------------------------------------------------------------------------

fn claude_desktop_config_path(env: &OnboardingEnv) -> Option<PathBuf> {
    if env.is_windows {
        env.appdata_dir
            .as_ref()
            .map(|dir| dir.join("Claude").join("claude_desktop_config.json"))
    } else if env.is_macos {
        Some(
            env.home_dir
                .join("Library")
                .join("Application Support")
                .join("Claude")
                .join("claude_desktop_config.json"),
        )
    } else {
        Some(
            env.home_dir
                .join(".config")
                .join("Claude")
                .join("claude_desktop_config.json"),
        )
    }
}

fn inspect_claude_desktop(env: &OnboardingEnv) -> ClientConfigStatus {
    let Some(config_path) = claude_desktop_config_path(env) else {
        return make_status(
            ClientId::ClaudeDesktop,
            ClientStatusKind::NotDetected,
            None,
            None,
            false,
            "无法解析 Claude Desktop 配置目录（缺少 APPDATA 环境变量）。",
            false,
        );
    };
    let parent_exists = config_path.parent().is_some_and(Path::is_dir);
    if !config_path.exists() && !parent_exists {
        return make_status(
            ClientId::ClaudeDesktop,
            ClientStatusKind::NotDetected,
            Some(config_path),
            None,
            false,
            "未检测到 Claude Desktop 配置目录。",
            false,
        );
    }
    if !config_path.exists() {
        return make_status(
            ClientId::ClaudeDesktop,
            ClientStatusKind::NotConfigured,
            Some(config_path),
            None,
            false,
            "已检测到 Claude Desktop，尚未配置 zGIS MCP。",
            true,
        );
    }

    let root = match read_json_object_config(&config_path, false) {
        Ok(root) => root,
        Err(err) => {
            return make_status(
                ClientId::ClaudeDesktop,
                ClientStatusKind::Error,
                Some(config_path),
                None,
                false,
                err,
                false,
            );
        }
    };

    classify_json_mcp_config(
        ClientId::ClaudeDesktop,
        &config_path,
        &root,
        &env.bridge_binary_path(),
    )
}

fn configure_claude_desktop(
    env: &OnboardingEnv,
    bridge_path: &Path,
    current: &ClientConfigStatus,
) -> Result<ConfigureClientResult, String> {
    let config_path = claude_desktop_config_path(env)
        .ok_or_else(|| "无法解析 Claude Desktop 配置路径".to_string())?;
    let (backup_path, changed) =
        write_json_mcp_server(ClientId::ClaudeDesktop, &config_path, bridge_path, false, false)?;
    let updated = inspect_claude_desktop(env);
    let message = if !changed {
        "Claude Desktop 已指向当前 zGIS 桥接程序，无需重复写入。".into()
    } else if current.status == ClientStatusKind::Legacy {
        "已备份旧配置并迁移 Claude Desktop 的 zGIS MCP，请彻底退出系统托盘后重启。".into()
    } else {
        "已写入 Claude Desktop 配置，请彻底退出系统托盘后重启。".into()
    };
    Ok(ConfigureClientResult {
        client: updated,
        backup_path: backup_path.map(path_to_string),
        changed,
        message,
    })
}

// ----------------------------------------------------------------------------
// 2D. Claude Code
// ----------------------------------------------------------------------------

fn detect_claude_cli(env: &OnboardingEnv) -> Option<PathBuf> {
    if let Some(explicit) = env.claude_executable.as_ref().filter(|p| p.is_file()) {
        return Some(explicit.clone());
    }
    if let Some(found) = find_in_path_dirs(&env.path_dirs, "claude", env.is_windows) {
        return Some(found);
    }

    let mut candidates = Vec::new();
    if env.is_windows {
        candidates.push(env.home_dir.join(".local").join("bin").join("claude.exe"));
        candidates.push(env.home_dir.join(".local").join("bin").join("claude"));
        if let Some(local) = &env.local_appdata_dir {
            candidates.push(local.join("Programs").join("Claude").join("claude.exe"));
        }
        if let Some(appdata) = &env.appdata_dir {
            candidates.push(appdata.join("npm").join("claude.cmd"));
        }
    } else {
        candidates.push(env.home_dir.join(".local").join("bin").join("claude"));
    }

    candidates.into_iter().find(|path| path.is_file())
}

fn claude_code_config_path(env: &OnboardingEnv) -> PathBuf {
    env.home_dir.join(".claude.json")
}

fn inspect_claude_code(env: &OnboardingEnv) -> ClientConfigStatus {
    let cli = detect_claude_cli(env);
    let config_path = claude_code_config_path(env);

    if cli.is_none() && !config_path.exists() {
        return make_status(
            ClientId::ClaudeCode,
            ClientStatusKind::NotDetected,
            Some(config_path),
            None,
            false,
            "未检测到 claude CLI 及 ~/.claude.json。",
            false,
        );
    }

    if !config_path.exists() {
        return make_status(
            ClientId::ClaudeCode,
            ClientStatusKind::NotConfigured,
            Some(config_path),
            None,
            false,
            format!(
                "已检测到 Claude Code CLI（{}），尚未配置 zGIS MCP。",
                cli.as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default()
            ),
            true,
        );
    }

    let root = match read_json_object_config(&config_path, false) {
        Ok(root) => root,
        Err(err) => {
            return make_status(
                ClientId::ClaudeCode,
                ClientStatusKind::Error,
                Some(config_path),
                None,
                false,
                err,
                false,
            );
        }
    };

    let mut status = classify_json_mcp_config(
        ClientId::ClaudeCode,
        &config_path,
        &root,
        &env.bridge_binary_path(),
    );
    if cli.is_none()
        && matches!(
            status.status,
            ClientStatusKind::NotConfigured
                | ClientStatusKind::Configured
                | ClientStatusKind::Legacy
        )
    {
        status.detail = format!(
            "{}（未在 PATH 中找到 claude CLI，将直接安全更新 ~/.claude.json）",
            status.detail
        );
    }
    status
}

fn configure_claude_code(
    env: &OnboardingEnv,
    bridge_path: &Path,
    current: &ClientConfigStatus,
) -> Result<ConfigureClientResult, String> {
    let config_path = claude_code_config_path(env);
    let cli = detect_claude_cli(env);

    if let Some(cli_path) = cli {
        if config_path.exists() {
            let root = read_json_object_config(&config_path, false)?;
            let rechecked = classify_json_mcp_config(
                ClientId::ClaudeCode,
                &config_path,
                &root,
                bridge_path,
            );
            ensure_writable_status(&rechecked)?;
        }
        let backup_path = if config_path.exists() {
            Some(backup_existing_file(&config_path)?)
        } else {
            None
        };

        if matches!(
            current.status,
            ClientStatusKind::Configured | ClientStatusKind::Legacy
        ) {
            let _ = run_claude_cli(
                &cli_path,
                &["mcp", "remove", "--scope", "user", "zgis"],
                env,
            );
        }

        let bridge_str = bridge_path.to_string_lossy().into_owned();
        run_claude_cli(
            &cli_path,
            &[
                "mcp",
                "add",
                "--transport",
                "stdio",
                "--scope",
                "user",
                "zgis",
                "--",
                &bridge_str,
            ],
            env,
        )?;

        let updated = inspect_claude_code(env);
        let message = if current.status == ClientStatusKind::Legacy {
            "已备份 ~/.claude.json 并通过 claude CLI 将旧版 zGIS MCP 迁移为 stdio 桥接。".into()
        } else {
            "已通过 claude CLI 将 zGIS MCP 注册到用户级配置。".into()
        };
        return Ok(ConfigureClientResult {
            client: updated,
            backup_path: backup_path.map(path_to_string),
            changed: true,
            message,
        });
    }

    // CLI 缺失时，在严格 6 态校验与 .bak 备份保护下直接安全合并 ~/.claude.json
    let (backup_path, changed) =
        write_json_mcp_server(ClientId::ClaudeCode, &config_path, bridge_path, false, true)?;
    let updated = inspect_claude_code(env);
    let manual_cmd = format!(
        "claude mcp add --transport stdio --scope user zgis -- \"{}\"",
        bridge_path.display()
    );
    let message = if !changed {
        "~/.claude.json 已指向当前 zGIS 桥接程序，无需重复写入。".into()
    } else {
        format!(
            "未检测到 claude CLI，已备份并安全更新 ~/.claude.json（也可手动执行：{manual_cmd}）。"
        )
    };
    Ok(ConfigureClientResult {
        client: updated,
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
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("claude CLI 执行超时".into());
                }
                thread::sleep(Duration::from_millis(50));
            }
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
    let candidates: &[&str] = if is_windows {
        &[".exe", ".cmd", ".bat", ""]
    } else {
        &[""]
    };
    for dir in path_dirs {
        if !dir.is_dir() {
            continue;
        }
        for suffix in candidates {
            let full = dir.join(format!("{base_name}{suffix}"));
            if full.is_file() {
                return Some(full);
            }
        }
    }
    None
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
    let parsed: Value =
        serde_json::from_str(stripped).map_err(|e| format!("JSON 语法损坏：{e}"))?;
    match parsed {
        Value::Object(map) => Ok(map),
        _ => Err("JSON 根节点必须是对象".into()),
    }
}

fn read_json_object_config(
    path: &Path,
    allow_empty_object: bool,
) -> Result<Map<String, Value>, String> {
    let text = read_utf8_config(path)?;
    parse_json_object_text(&text, allow_empty_object)
}

fn classify_json_mcp_config(
    id: ClientId,
    config_path: &Path,
    root: &Map<String, Value>,
    expected_bridge: &Path,
) -> ClientConfigStatus {
    let Some(servers_val) = root.get("mcpServers") else {
        return make_status(
            id,
            ClientStatusKind::NotConfigured,
            Some(config_path.to_path_buf()),
            None,
            false,
            format!("已检测到 {}，尚未配置 zGIS MCP。", id.display_name()),
            true,
        );
    };

    let Some(servers) = servers_val.as_object() else {
        return make_status(
            id,
            ClientStatusKind::Error,
            Some(config_path.to_path_buf()),
            None,
            false,
            "配置文件中的 mcpServers 字段不是 JSON 对象。",
            false,
        );
    };

    let Some(entry) = servers.get("zgis") else {
        return make_status(
            id,
            ClientStatusKind::NotConfigured,
            Some(config_path.to_path_buf()),
            None,
            false,
            format!("已检测到 {}，尚未配置 zGIS MCP。", id.display_name()),
            true,
        );
    };

    let Some(entry_obj) = entry.as_object() else {
        return make_status(
            id,
            ClientStatusKind::Conflict,
            Some(config_path.to_path_buf()),
            None,
            false,
            "mcpServers.zgis 不是对象结构，已拒绝覆盖。",
            false,
        );
    };

    if is_legacy_json_mcp_entry(entry_obj) {
        let cmd = entry_obj
            .get("command")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        return make_status(
            id,
            ClientStatusKind::Legacy,
            Some(config_path.to_path_buf()),
            cmd,
            false,
            "检测到旧版 zGIS HTTP / headersHelper 配置，一键配置将先备份并迁移为 stdio 桥接。",
            true,
        );
    }

    if let Some(cmd) = entry_obj.get("command").and_then(Value::as_str) {
        let has_http_url = entry_obj.contains_key("url")
            || entry_obj.contains_key("serverUrl")
            || entry_obj.contains_key("httpUrl");
        if !has_http_url && is_zgis_bridge_command(cmd, expected_bridge) {
            let expected_str = expected_bridge.to_string_lossy();
            let detail = if paths_equivalent(cmd, &expected_str) {
                "已指向稳定 zGIS stdio 桥接程序。".into()
            } else {
                format!("已配置 zGIS stdio 桥接（当前路径：{cmd}），可重新配置同步到最新路径。")
            };
            return make_status(
                id,
                ClientStatusKind::Configured,
                Some(config_path.to_path_buf()),
                Some(cmd.to_string()),
                false,
                detail,
                true,
            );
        }
    }

    make_status(
        id,
        ClientStatusKind::Conflict,
        Some(config_path.to_path_buf()),
        entry_obj
            .get("command")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        false,
        "已存在非 zGIS 托管的同名 mcpServers.zgis 配置，为避免覆盖已禁用自动写入。",
        false,
    )
}

fn is_legacy_json_mcp_entry(entry: &Map<String, Value>) -> bool {
    for key in ["url", "serverUrl", "httpUrl"] {
        if let Some(url) = entry.get(key).and_then(Value::as_str) {
            let lower = url.to_ascii_lowercase();
            if lower.contains("127.0.0.1:9420") || lower.contains("localhost:9420") {
                return true;
            }
        }
    }
    for key in ["headersHelper", "http_headers_helper"] {
        if let Some(helper) = entry.get(key).and_then(Value::as_str) {
            let lower = helper.to_ascii_lowercase();
            if value_points_to_legacy_zgis(&lower) || lower.contains("zgis") {
                return true;
            }
        }
    }
    if let Some(cmd) = entry.get("command").and_then(Value::as_str) {
        let lower = cmd.to_ascii_lowercase();
        if value_points_to_legacy_zgis(&lower) {
            return true;
        }
    }
    if let Some(args) = entry.get("args") {
        let lower = args.to_string().to_ascii_lowercase();
        if value_points_to_legacy_zgis(&lower) {
            return true;
        }
    }
    for key in ["headers", "env", "bearer_token_env_var"] {
        if let Some(val) = entry.get(key) {
            if val
                .to_string()
                .to_ascii_lowercase()
                .contains("zgis_agent_mcp_token")
            {
                return true;
            }
        }
    }
    false
}

fn is_zgis_bridge_command(cmd: &str, expected_bridge: &Path) -> bool {
    let expected_str = expected_bridge.to_string_lossy();
    if paths_equivalent(cmd, &expected_str) {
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
    if a == b {
        return true;
    }
    let norm = |s: &str| s.replace('\\', "/").to_ascii_lowercase();
    norm(a) == norm(b)
}

fn write_json_mcp_server(
    client_id: ClientId,
    config_path: &Path,
    bridge_path: &Path,
    allow_empty_object: bool,
    include_stdio_type: bool,
) -> Result<(Option<PathBuf>, bool), String> {
    let existed = config_path.exists();
    let original_bytes = if existed {
        let meta = fs::metadata(config_path).map_err(|e| format!("无法读取配置文件元数据：{e}"))?;
        if meta.len() > MAX_CONFIG_BYTES {
            return Err("配置文件超过 16 MiB 上限，已拒绝解析".into());
        }
        Some(fs::read(config_path).map_err(|e| format!("无法读取配置文件：{e}"))?)
    } else {
        None
    };

    let mut root = if let Some(bytes) = &original_bytes {
        let text =
            String::from_utf8(bytes.clone()).map_err(|_| "配置文件不是有效的 UTF-8 编码".to_string())?;
        let parsed = parse_json_object_text(&text, allow_empty_object)?;
        // Re-verify conflict/error state right before writing to close TOCTOU races.
        let rechecked = classify_json_mcp_config(client_id, config_path, &parsed, bridge_path);
        ensure_writable_status(&rechecked)?;
        parsed
    } else {
        Map::new()
    };

    if let Some(existing_servers) = root.get("mcpServers") {
        if !existing_servers.is_object() {
            return Err("mcpServers 字段不是 JSON 对象，已拒绝写入".into());
        }
    } else {
        root.insert("mcpServers".into(), Value::Object(Map::new()));
    }

    let bridge_str = bridge_path.to_string_lossy().into_owned();
    let mut entry = Map::new();
    if include_stdio_type {
        entry.insert("type".into(), Value::String("stdio".into()));
    }
    entry.insert("command".into(), Value::String(bridge_str));
    entry.insert("args".into(), Value::Array(Vec::new()));
    entry.insert("env".into(), Value::Object(Map::new()));

    let servers = root
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| "无法访问 mcpServers 对象".to_string())?;
    servers.insert("zgis".into(), Value::Object(entry));

    let mut serialized = serde_json::to_string_pretty(&Value::Object(root))
        .map_err(|e| format!("序列化 JSON 配置失败：{e}"))?;
    serialized.push('\n');

    if original_bytes.as_deref() == Some(serialized.as_bytes()) {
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
    atomic_write_bytes(config_path, serialized.as_bytes())?;
    Ok((backup_path, true))
}

// ============================================================================
// 备份与原子写盘原语
// ============================================================================

fn backup_existing_file(path: &Path) -> Result<PathBuf, String> {
    let file_name = path
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| "无法解析配置文件名".to_string())?;
    let (ts, nanos) = format_utc_timestamp(SystemTime::now());
    let mut backup = path.with_file_name(format!("{file_name}.zgis-mcp-{ts}-{nanos:09}.bak"));
    if backup.exists() {
        backup = path.with_file_name(format!(
            "{file_name}.zgis-mcp-{ts}-{nanos:09}-{}.bak",
            uuid::Uuid::new_v4().simple()
        ));
    }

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

fn atomic_write_bytes(path: &Path, content: &[u8]) -> Result<(), String> {
    let temp = path.with_file_name(format!(".zgis-mcp-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| -> Result<(), String> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|e| format!("无法创建临时文件：{e}"))?;
        file.write_all(content)
            .map_err(|e| format!("写入临时文件失败：{e}"))?;
        file.sync_all()
            .map_err(|e| format!("刷盘临时文件失败：{e}"))?;
        drop(file);
        replace_file(&temp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(windows)]
fn replace_file(temp: &Path, target: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    if !target.exists() {
        return fs::rename(temp, target).map_err(|e| e.to_string());
    }
    let target_w: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    let source_w: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::ReplaceFileW(
            target_w.as_ptr(),
            source_w.as_ptr(),
            std::ptr::null(),
            0,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if ok == 0 {
        Err(std::io::Error::last_os_error().to_string())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_file(temp: &Path, target: &Path) -> Result<(), String> {
    fs::rename(temp, target).map_err(|e| e.to_string())
}

fn format_utc_timestamp(now: SystemTime) -> (String, u32) {
    let dur = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = dur.as_secs();
    let nanos = dur.subsec_nanos();
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;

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
///
/// 无论成功、失败或超时，都会强制终止并回收子进程，且绝不输出明文令牌。
pub fn test_bridge_connection(
    bridge_path: &Path,
    connection_file: Option<&Path>,
    timeout: Duration,
) -> BridgeHealthResult {
    let start = Instant::now();
    if !bridge_path.is_file() {
        return BridgeHealthResult {
            ok: false,
            latency_ms: start.elapsed().as_millis() as u64,
            protocol_version: None,
            mode: None,
            workspace_revision: None,
            tool_count: None,
            detail: format!("未找到桥接程序：{}", bridge_path.display()),
            error_code: Some("bridge_missing".into()),
        };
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
            return BridgeHealthResult {
                ok: false,
                latency_ms: start.elapsed().as_millis() as u64,
                protocol_version: None,
                mode: None,
                workspace_revision: None,
                tool_count: None,
                detail: format!(
                    "无法启动桥接子进程：{}",
                    sanitize_diagnostic(&err.to_string())
                ),
                error_code: Some("bridge_spawn_failed".into()),
            };
        }
    };

    let stdin = match child.stdin.take() {
        Some(stdin) => stdin,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            return BridgeHealthResult {
                ok: false,
                latency_ms: start.elapsed().as_millis() as u64,
                protocol_version: None,
                mode: None,
                workspace_revision: None,
                tool_count: None,
                detail: "无法连接桥接进程标准输入".into(),
                error_code: Some("bridge_stdio_failed".into()),
            };
        }
    };
    let stdout = match child.stdout.take() {
        Some(stdout) => stdout,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            return BridgeHealthResult {
                ok: false,
                latency_ms: start.elapsed().as_millis() as u64,
                protocol_version: None,
                mode: None,
                workspace_revision: None,
                tool_count: None,
                detail: "无法连接桥接进程标准输出".into(),
                error_code: Some("bridge_stdio_failed".into()),
            };
        }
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
                Ok(_) => {
                    if stdout_tx.send(Ok(line)).is_err() {
                        break;
                    }
                }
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

    let deadline = start + timeout;
    let mut result = run_bridge_handshake(stdin, &stdout_rx, start, deadline);

    // 显式终止子进程，确保 stderr/stdout 读取线程迅速退出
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

fn run_bridge_handshake<W: Write>(
    mut stdin: W,
    stdout_rx: &mpsc::Receiver<std::io::Result<String>>,
    start: Instant,
    deadline: Instant,
) -> BridgeHealthResult {
    let fail = |code: &str,
                detail: String,
                proto: Option<String>,
                mode: Option<String>,
                count: Option<usize>| {
        BridgeHealthResult {
            ok: false,
            latency_ms: start.elapsed().as_millis() as u64,
            protocol_version: proto,
            mode,
            workspace_revision: None,
            tool_count: count,
            detail: sanitize_diagnostic(&detail),
            error_code: Some(code.to_string()),
        }
    };

    // Step 1: initialize
    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {
                "name": "zgis-onboarding-self-test",
                "version": env!("CARGO_PKG_VERSION")
            }
        }
    });
    if let Err(err) = write_jsonrpc_line(&mut stdin, &init_req) {
        return fail(
            "handshake_write_failed",
            format!("发送 initialize 失败：{err}"),
            None,
            None,
            None,
        );
    }
    let init_resp = match read_jsonrpc_response(stdout_rx, 1, deadline) {
        Ok(v) => v,
        Err((code, msg)) => return fail(&code, msg, None, None, None),
    };
    if let Some((code, msg)) = extract_jsonrpc_error(&init_resp) {
        return fail(
            &code,
            format!("initialize 返回错误：{msg}"),
            None,
            None,
            None,
        );
    }
    let protocol_version = init_resp
        .pointer("/result/protocolVersion")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    // Step 2: notifications/initialized
    let initialized_notif = json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized",
        "params": {}
    });
    if let Err(err) = write_jsonrpc_line(&mut stdin, &initialized_notif) {
        return fail(
            "handshake_write_failed",
            format!("发送 notifications/initialized 失败：{err}"),
            protocol_version,
            None,
            None,
        );
    }

    // Step 3: tools/list
    let list_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
        "params": {}
    });
    if let Err(err) = write_jsonrpc_line(&mut stdin, &list_req) {
        return fail(
            "handshake_write_failed",
            format!("发送 tools/list 失败：{err}"),
            protocol_version,
            None,
            None,
        );
    }
    let list_resp = match read_jsonrpc_response(stdout_rx, 2, deadline) {
        Ok(v) => v,
        Err((code, msg)) => return fail(&code, msg, protocol_version, None, None),
    };
    if let Some((code, msg)) = extract_jsonrpc_error(&list_resp) {
        return fail(
            &code,
            format!("tools/list 返回错误：{msg}"),
            protocol_version,
            None,
            None,
        );
    }
    let tools = list_resp.pointer("/result/tools").and_then(Value::as_array);
    let tool_count = tools.map(Vec::len);
    let has_zgis_context = tools.is_some_and(|arr| {
        arr.iter()
            .any(|item| item.get("name").and_then(Value::as_str) == Some("zgis_context"))
    });
    let mut mode = tools.map(|arr| {
        if has_zgis_context && arr.len() <= 12 {
            "adaptive".to_string()
        } else {
            "full".to_string()
        }
    });

    // Step 4: tools/call (zgis_context 优先，回退 list_layers)
    let primary_tool = if has_zgis_context {
        "zgis_context"
    } else {
        "list_layers"
    };
    let call_req = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": primary_tool,
            "arguments": {}
        }
    });
    if let Err(err) = write_jsonrpc_line(&mut stdin, &call_req) {
        return fail(
            "handshake_write_failed",
            format!("发送 tools/call({primary_tool}) 失败：{err}"),
            protocol_version,
            mode,
            tool_count,
        );
    }
    let mut call_resp = match read_jsonrpc_response(stdout_rx, 3, deadline) {
        Ok(v) => v,
        Err((code, msg)) => return fail(&code, msg, protocol_version, mode, tool_count),
    };

    if extract_jsonrpc_error(&call_resp).is_some() && primary_tool == "zgis_context" {
        let fallback_req = json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "list_layers",
                "arguments": {}
            }
        });
        if let Err(err) = write_jsonrpc_line(&mut stdin, &fallback_req) {
            return fail(
                "handshake_write_failed",
                format!("发送 tools/call(list_layers) 失败：{err}"),
                protocol_version,
                mode,
                tool_count,
            );
        }
        call_resp = match read_jsonrpc_response(stdout_rx, 4, deadline) {
            Ok(v) => v,
            Err((code, msg)) => return fail(&code, msg, protocol_version, mode, tool_count),
        };
    }

    if let Some((code, msg)) = extract_jsonrpc_error(&call_resp) {
        return fail(
            &code,
            format!("tools/call 返回错误：{msg}"),
            protocol_version,
            mode,
            tool_count,
        );
    }

    if call_resp
        .pointer("/result/isError")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        let text = call_resp
            .pointer("/result/content/0/text")
            .and_then(Value::as_str)
            .unwrap_or("工具调用返回错误");
        return fail(
            "tool_call_error",
            text.to_string(),
            protocol_version,
            mode,
            tool_count,
        );
    }

    let payload = extract_tool_payload(&call_resp);
    let workspace_revision = payload
        .as_ref()
        .and_then(|v| {
            v.get("workspaceRevision")
                .or_else(|| v.get("workspace_revision"))
        })
        .and_then(Value::as_u64);
    if let Some(explicit_mode) = payload
        .as_ref()
        .and_then(|v| v.get("mode"))
        .and_then(Value::as_str)
    {
        mode = Some(explicit_mode.to_string());
    }

    let latency_ms = start.elapsed().as_millis() as u64;
    BridgeHealthResult {
        ok: true,
        latency_ms,
        protocol_version,
        mode,
        workspace_revision,
        tool_count,
        detail: format!(
            "桥接握手与工具自检通过（工具数：{}，耗时 {} ms）",
            tool_count.unwrap_or(0),
            latency_ms
        ),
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
        // 跳过不带 id 的服务端通知，仅匹配对应 id 的响应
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
        .unwrap_or("未知 JSON-RPC 错误")
        .to_string();
    Some((code, sanitize_diagnostic(&message)))
}

fn extract_tool_payload(resp: &Value) -> Option<Value> {
    if let Some(structured) = resp
        .pointer("/result/structuredContent")
        .filter(|v| v.is_object())
    {
        return Some(structured.clone());
    }
    let text = resp
        .pointer("/result/content/0/text")
        .and_then(Value::as_str)?;
    serde_json::from_str::<Value>(text).ok()
}

fn sanitize_diagnostic(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let lower = input.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut i = 0;

    while i < input.len() {
        if bytes[i..].starts_with(b"bearer ") {
            out.push_str("Bearer [已脱敏]");
            i += "bearer ".len();
            while i < input.len() {
                let Some(ch) = input[i..].chars().next() else {
                    break;
                };
                if ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | '}' | ')') {
                    break;
                }
                i += ch.len_utf8();
            }
            continue;
        }
        if bytes[i..].starts_with(b"token=") || bytes[i..].starts_with(b"token:") {
            let prefix_len = "token=".len();
            out.push_str(&input[i..i + prefix_len]);
            i += prefix_len;
            while i < input.len() && input[i..].starts_with(' ') {
                out.push(' ');
                i += 1;
            }
            out.push_str("[已脱敏]");
            while i < input.len() {
                let Some(ch) = input[i..].chars().next() else {
                    break;
                };
                if ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | '}' | ')') {
                    break;
                }
                i += ch.len_utf8();
            }
            continue;
        }
        let Some(ch) = input[i..].chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }

    let trimmed = out.trim();
    if trimmed.chars().count() > 400 {
        let truncated: String = trimmed.chars().take(400).collect();
        format!("{truncated}...")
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
