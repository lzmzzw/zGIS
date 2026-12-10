use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tauri::{Emitter, Manager, State};
use tokio::sync::Mutex as AsyncMutex;
use tokio_postgres::Client;
mod shapefile_export;
mod shapefile_save;
mod spatial;
mod processing;
mod analysis_runtime;
mod gis_mcp;
mod mcp_ui_bridge;
mod mcp_v2;
mod mcp_batch;
mod mcp_onboarding;
mod mcp_credentials;
mod proj_crs;
mod excel_import;
mod split_export;
mod vector_files;
mod preferences;
mod codex_agent;
mod basemap_preview;
mod app_info;
mod app_update;
mod postgis;
mod postgis_catalog;
mod mysql_catalog;
mod database_passwords;
mod recovery_upload;
mod recovery_wal;
mod staged_file;
mod file_content_upload;
mod locale;
mod gdb;
mod gdb_contract;
mod gdb_native;
pub use gdb::worker_entry as gdb_worker_entry;
pub(crate) use postgis::{
    scoped_metadata_sql, validate_bbox, validate_geometry, Change, Column, ConnectionConfig, Layer,
    SchemaChange,
};
#[cfg(any(target_os = "macos", test))]
mod macos_security;
#[cfg(any(target_os = "macos", test))]
mod macos_menu;

#[tauri::command]
async fn export_shapefile(
    state: State<'_, Backend>,
    features: Vec<Value>,
    suggested_name: String,
    crs: Option<String>,
) -> Result<Option<SavedFile>, String> {
    let files = state.files.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let stem = Path::new(&suggested_name)
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let stem = if stem.is_empty() {
            "layer".to_string()
        } else {
            stem
        };
        let bytes = shapefile_export::build_zip_crs(&features, &stem, crs.as_deref().unwrap_or("EPSG:4326"))?;
        let Some(path) = rfd::FileDialog::new()
            .set_title(locale::text("导出 Shapefile ZIP", "Export Shapefile ZIP"))
            .add_filter(locale::text("Shapefile ZIP", "Shapefile ZIP"), &["zip"])
            .set_file_name(format!("{stem}.zip"))
            .save_file()
        else {
            return Ok(None);
        };
        if !path
            .extension()
            .is_some_and(|x| x.to_string_lossy().eq_ignore_ascii_case("zip"))
        {
            return Err("SHP 另存仅允许 ZIP 文件；不会覆盖原 SHP 文件组".into());
        }
        let handles = files.lock().map_err(io_error)?;
        let target = fs::canonicalize(&path).ok();
        if handles.values().any(|h| {
            h.path == path
                || target
                    .as_ref()
                    .is_some_and(|t| fs::canonicalize(&h.path).ok().as_ref() == Some(t))
        }) {
            return Err("目标是已打开的来源文件，请选择新的 ZIP 文件名".into());
        }
        atomic_write_new(&path, &bytes)?;
        let id = uuid::Uuid::new_v4().to_string();
        Ok(Some(SavedFile {
            source_id: id,
            name: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into(),
            path: path.to_string_lossy().into(),
            source_hash: hash_text(&Sha256::digest(&bytes)),
        }))
    })
    .await
    .map_err(io_error)?
}

#[tauri::command]
async fn save_shapefile_folder(
    state: State<'_, Backend>,
    features: Vec<Value>,
    suggested_name: String,
    crs: Option<String>,
) -> Result<Option<SavedFile>, String> {
    let files = state.files.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let stem = Path::new(&suggested_name).file_stem().unwrap_or_default().to_string_lossy().into_owned();
        if stem.is_empty() || stem == "." || stem == ".." || stem.contains(['/', '\\', ':']) {
            return Err("无效 SHP 文件名".into());
        }
        let source_crs = crs.as_deref().unwrap_or("EPSG:4326");
        let code = if source_crs.starts_with("EPSG:") { source_crs } else { vector_files::identify_prj(source_crs)? };
        let components = shapefile_export::build_components_crs(&features, code)?;
        let Some(directory) = rfd::FileDialog::new().set_title(locale::text("另存 SHP：选择目标文件夹", "Save SHP as: choose a destination folder")).pick_folder() else {
            return Ok(None);
        };
        let path = write_shapefile_group(&directory, &stem, &components)?;
        let hash = fingerprint(&path)?;
        let source_hash = hash_text(&hash);
        let id = uuid::Uuid::new_v4().to_string();
        let mut handles = files.lock().map_err(io_error)?;
        handles.insert(id.clone(), FileHandle { path: path.clone(), hash });
        Ok(Some(SavedFile { source_id: id, name: format!("{stem}.shp"), path: path.to_string_lossy().into_owned(), source_hash }))
    }).await.map_err(io_error)?
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn save_shapefile_source(
    state: State<'_, Backend>,
    features: Vec<Value>,
    source_id: Option<String>,
    source_path: Option<String>,
    source_hash: Option<String>,
    crs: Option<String>,
    zip_member: Option<String>,
) -> Result<SavedFile, String> {
    let files = state.files.clone();
    tauri::async_runtime::spawn_blocking(move || shapefile_save::save_source(
        &files, &features, source_id.as_deref(), source_path.as_deref(),
        source_hash.as_deref(), crs.as_deref(), zip_member.as_deref(),
    )).await.map_err(io_error)?
}

fn write_shapefile_group(directory: &Path, stem: &str, components: &[(&str, Vec<u8>)]) -> Result<PathBuf, String> {
    let targets: Vec<_> = components.iter().map(|(ext, _)| directory.join(format!("{stem}.{ext}"))).collect();
    if targets.iter().any(|path| path.try_exists().unwrap_or(true)) {
        return Err("目标文件夹中已有同名 SHP 文件组，请选择其他文件夹；不会覆盖已有文件".into());
    }
    let mut written = Vec::new();
    for (path, (_, bytes)) in targets.iter().zip(components) {
        if let Err(error) = atomic_write_new(path, bytes) {
            for owned_path in written { let _ = fs::remove_file(owned_path); }
            return Err(error);
        }
        written.push(path);
    }
    Ok(directory.join(format!("{stem}.shp")))
}

const MAX_FILE: u64 = 256 * 1024 * 1024;
const STAGED_READ_TTL: Duration = Duration::from_secs(60);

struct StagedRead {
    bytes: Vec<u8>,
    created: std::time::Instant,
}

#[derive(Default)]
pub struct Backend {
    files: Arc<Mutex<HashMap<String, FileHandle>>>,
    staged_reads: Arc<Mutex<HashMap<String, StagedRead>>>,
    pub(crate) databases: ConnectionRegistry<Client>,
}
// 目录锁只保护注册表；同一连接顺序执行，独立连接互不阻塞。
pub(crate) struct ConnectionRegistry<T> {
    entries: AsyncMutex<HashMap<String, Arc<AsyncMutex<Option<T>>>>>,
}
impl<T> Default for ConnectionRegistry<T> {
    fn default() -> Self { Self { entries: AsyncMutex::new(HashMap::new()) } }
}
impl<T> ConnectionRegistry<T> {
    pub(crate) async fn insert(&self, id: String, client: T) -> Result<(), String> {
        let mut entries = self.entries.lock().await;
        if entries.len() >= 8 {
            return Err("连接数量已达上限，请断开不用的连接".into());
        }
        entries.insert(id, Arc::new(AsyncMutex::new(Some(client))));
        Ok(())
    }
    pub(crate) async fn acquire(&self, id: &str) -> Result<tokio::sync::OwnedMutexGuard<Option<T>>, String> {
        let connection = self.entries.lock().await.get(id).cloned().ok_or("连接已失效")?;
        let client = tokio::time::timeout(Duration::from_secs(35), connection.clone().lock_owned())
            .await.map_err(|_| "连接忙，请等待当前操作完成后重试")?;
        // 断开会先移除注册表项，已排队请求不得在断开后继续使用旧连接。
        if !self.entries.lock().await.get(id).is_some_and(|current| Arc::ptr_eq(current, &connection)) {
            return Err("连接已失效".into());
        }
        Ok(client)
    }
    pub(crate) async fn remove(&self, id: &str) -> Option<Arc<AsyncMutex<Option<T>>>> {
        self.entries.lock().await.remove(id)
    }
}
#[derive(Clone)]
struct FileHandle {
    path: PathBuf,
    hash: Vec<u8>,
}
fn hash_text(hash: &[u8]) -> String {
    hash.iter().map(|byte| format!("{byte:02x}")).collect()
}
fn fingerprint(path: &Path) -> Result<Vec<u8>, String> {
    if path.extension().is_some_and(|ext| ext.to_string_lossy().eq_ignore_ascii_case("shp")) {
        return shapefile_save::group_fingerprint(path);
    }
    file_fingerprint(path)
}
fn file_fingerprint(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut file = fs::File::open(path).map_err(io_error)?.take(MAX_FILE + 1);
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let read = file.read(&mut buffer).map_err(io_error)?;
        if read == 0 { break; }
        size += read as u64;
        if size > MAX_FILE { return Err("文件超过 256 MiB".into()); }
        hash.update(&buffer[..read]);
    }
    Ok(hash.finalize().to_vec())
}
pub(crate) fn ident(s: &str) -> Result<String, String> {
    if s.is_empty() || s.contains('\0') {
        return Err("无效 SQL 标识".into());
    }
    Ok(format!("\"{}\"", s.replace('"', "\"\"")))
}
pub(crate) fn table_sql(schema: &str, table: &str) -> Result<String, String> {
    Ok(format!("{}.{}", ident(schema)?, ident(table)?))
}
pub(crate) fn io_error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn is_credentials_segment(raw: &str) -> bool {
    let trimmed = raw.trim_end_matches(['.', ' ']);
    trimmed.eq_ignore_ascii_case("_credentials")
        || trimmed.to_ascii_uppercase().starts_with("_CREDE~")
}

fn has_forbidden_raw_prefix(raw: &str, allow_verbatim_disk: bool) -> bool {
    if raw.starts_with("//") || raw.starts_with("\\/") || raw.starts_with("/\\") {
        return true;
    }
    if let Some(after_slashes) = raw.strip_prefix("\\\\") {
        if !allow_verbatim_disk {
            return true;
        }
        let bytes = after_slashes.as_bytes();
        let is_verbatim_disk = bytes.len() >= 5
            && bytes[0] == b'?'
            && bytes[1] == b'\\'
            && bytes[2].is_ascii_alphabetic()
            && bytes[3] == b':'
            && (bytes[4] == b'\\' || bytes[4] == b'/');
        return !is_verbatim_disk;
    }
    false
}

fn check_path_components(path: &Path, allow_verbatim_disk: bool) -> Result<(), String> {
    let raw = path.as_os_str().to_string_lossy();
    if raw.contains('\0') {
        return Err("路径包含非法字符".into());
    }
    if has_forbidden_raw_prefix(&raw, allow_verbatim_disk) {
        return Err("禁止访问网络共享路径或设备路径".into());
    }
    for comp in path.components() {
        match comp {
            std::path::Component::Prefix(prefix) => match prefix.kind() {
                std::path::Prefix::Disk(_) => {}
                std::path::Prefix::VerbatimDisk(_) if allow_verbatim_disk => {}
                _ => return Err("禁止访问网络共享路径或设备路径".into()),
            },
            std::path::Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.contains(':') {
                    return Err("路径包含非法冒号或备用数据流".into());
                }
                if is_credentials_segment(&s) {
                    return Err("禁止访问凭据目录".into());
                }
            }
            _ => {}
        }
    }
    Ok(())
}

pub(crate) fn reject_credentials_path(path: &Path) -> Result<(), String> {
    check_path_components(path, true)?;

    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    let mut current: Option<&Path> = Some(path);
    let mut canonical_ancestor: Option<PathBuf> = None;

    while let Some(candidate) = current {
        if candidate.as_os_str().is_empty() {
            canonical_ancestor = fs::canonicalize(".").ok();
            break;
        }
        if let Ok(resolved) = fs::canonicalize(candidate) {
            canonical_ancestor = Some(resolved);
            break;
        }
        if let Ok(meta) = fs::symlink_metadata(candidate) {
            if meta.file_type().is_symlink() {
                if let Ok(link_target) = fs::read_link(candidate) {
                    check_path_components(&link_target, true)?;
                }
            }
        }
        if let Some(name) = candidate.file_name() {
            suffix.push(name.to_os_string());
        }
        current = candidate.parent();
    }

    if let Some(resolved) = canonical_ancestor {
        check_path_components(&resolved, true)?;
    }
    for seg in &suffix {
        let s = seg.to_string_lossy();
        if s.contains(':') {
            return Err("路径包含非法冒号或备用数据流".into());
        }
        if is_credentials_segment(&s) {
            return Err("禁止访问凭据目录".into());
        }
    }
    Ok(())
}

pub(crate) fn ensure_safe_local_path(raw: &str, allow_dir: bool) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("导出路径不能为空".into());
    }
    if trimmed.contains('\0') {
        return Err("导出路径包含非法字符".into());
    }
    if has_forbidden_raw_prefix(trimmed, false) {
        return Err("禁止访问网络共享路径或设备路径".into());
    }
    let path = PathBuf::from(trimmed);
    if !path.is_absolute() {
        return Err("导出路径必须为绝对路径".into());
    }
    for comp in path.components() {
        if matches!(comp, std::path::Component::ParentDir) {
            return Err("导出路径不能包含上级目录跳转".into());
        }
    }
    reject_credentials_path(&path)?;
    if allow_dir {
        if path.exists() && !path.is_dir() {
            return Err("指定的输出路径已存在且不是目录".into());
        }
    } else {
        if path.file_name().is_none() {
            return Err("导出路径缺少有效文件名".into());
        }
        if path.is_dir() {
            return Err("导出目标路径不能是目录".into());
        }
    }
    Ok(path)
}
pub(crate) fn bounded_json_size(value: &impl Serialize, limit: usize) -> Result<usize, String> {
    struct Counter { bytes: usize, limit: usize }
    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > self.limit.saturating_sub(self.bytes) {
                return Err(std::io::Error::other("空间数据超过100 MiB，请减少加载条数"));
            }
            self.bytes += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }
    let mut counter = Counter { bytes: 0, limit };
    serde_json::to_writer(&mut counter, value).map_err(|_| "空间数据超过100 MiB，请减少加载条数")?;
    Ok(counter.bytes)
}
pub(crate) fn append_database_feature(features: &mut Vec<Value>, feature: Value, bytes: &mut usize) -> Result<(), String> {
    const MAX: usize = 100 * 1024 * 1024;
    let separator = usize::from(!features.is_empty());
    let size = bounded_json_size(&feature, MAX.saturating_sub(*bytes).saturating_sub(separator))?;
    if size + separator > MAX.saturating_sub(*bytes) {
        return Err("空间数据超过100 MiB，请减少加载条数".into());
    }
    *bytes += size + separator;
    features.push(feature);
    Ok(())
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct OpenFile {
    name: String,
    size: u64,
    source_id: String,
    source_path: String,
    source_hash: String,
}
fn read_file_and_hash(path: &Path) -> Result<(Vec<u8>, Vec<u8>), String> {
    use std::io::Read;
    let size = fs::metadata(path).map_err(io_error)?.len();
    if size > MAX_FILE {
        return Err("文件超过 256 MiB".into());
    }
    let mut file = fs::File::open(path).map_err(io_error)?.take(MAX_FILE + 1);
    let mut bytes = Vec::with_capacity(size as usize);
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(io_error)?;
        if read == 0 {
            break;
        }
        if bytes.len() as u64 + read as u64 > MAX_FILE {
            return Err("文件超过 256 MiB".into());
        }
        hash.update(&buffer[..read]);
        bytes.extend_from_slice(&buffer[..read]);
    }
    if bytes.len() as u64 != size {
        return Err("读取时文件发生变化，请重试".into());
    }
    Ok((bytes, hash.finalize().to_vec()))
}

fn store_staged_reads(
    cache: &Mutex<HashMap<String, StagedRead>>,
    entries: Vec<(String, Vec<u8>)>,
) {
    if entries.is_empty() {
        return;
    }
    let Ok(mut map) = cache.lock() else {
        return;
    };
    let now = std::time::Instant::now();
    map.retain(|_, item| now.saturating_duration_since(item.created) <= STAGED_READ_TTL);
    let incoming: usize = entries.iter().map(|(_, b)| b.len()).sum();
    let max_bytes = MAX_FILE as usize;
    if incoming > max_bytes {
        map.clear();
        return;
    }
    let mut total: usize = map.values().map(|v| v.bytes.len()).sum();
    while total.saturating_add(incoming) > max_bytes {
        let Some(oldest_key) = map
            .iter()
            .min_by_key(|(_, v)| v.created)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        if let Some(removed) = map.remove(&oldest_key) {
            total = total.saturating_sub(removed.bytes.len());
        }
    }
    for (id, bytes) in entries {
        map.insert(id, StagedRead { bytes, created: now });
    }
}

fn take_staged_read(
    cache: &Mutex<HashMap<String, StagedRead>>,
    source_id: &str,
) -> Option<Vec<u8>> {
    let Ok(mut map) = cache.lock() else {
        return None;
    };
    let now = std::time::Instant::now();
    map.retain(|_, item| now.saturating_duration_since(item.created) <= STAGED_READ_TTL);
    map.remove(source_id).map(|item| item.bytes)
}

#[tauri::command]
async fn open_files(state: State<'_, Backend>) -> Result<Vec<OpenFile>, String> {
    let files = state.files.clone();
    let staged_reads = state.staged_reads.clone();
    tauri::async_runtime::spawn_blocking(move || open_files_blocking(&files, &staged_reads))
        .await
        .map_err(io_error)?
}
#[tauri::command]
async fn read_open_file(state: State<'_, Backend>, source_id: String) -> Result<tauri::ipc::Response, String> {
    let handle = state.files.lock().map_err(io_error)?.get(&source_id).cloned()
        .ok_or("文件来源已失效，请重新打开")?;
    if let Some(bytes) = take_staged_read(&state.staged_reads, &source_id) {
        return Ok(tauri::ipc::Response::new(bytes));
    }
    tauri::async_runtime::spawn_blocking(move || read_open_file_bytes(&handle).map(tauri::ipc::Response::new))
        .await.map_err(io_error)?
}
fn read_open_file_bytes(handle: &FileHandle) -> Result<Vec<u8>, String> {
    let is_shp = handle
        .path
        .extension()
        .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case("shp"));
    let (bytes, file_hash) = read_file_and_hash(&handle.path)?;
    let hash = if is_shp {
        fingerprint(&handle.path)?
    } else {
        file_hash
    };
    if hash != handle.hash { return Err("读取时文件发生变化，请重试".into()); }
    Ok(bytes)
}
fn shapefile_group(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>, String> {
    let mut result = paths.clone();
    for path in paths {
        if path
            .extension()
            .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case("shp"))
        {
            let parent = path.parent().ok_or("来源目录无效")?;
            let stem = path.file_stem().unwrap_or_default().to_string_lossy();
            for entry in fs::read_dir(parent).map_err(io_error)? {
                let sibling = entry.map_err(io_error)?.path();
                if sibling.is_file()
                    && sibling
                        .file_stem()
                        .is_some_and(|s| s.to_string_lossy().eq_ignore_ascii_case(&stem))
                    && sibling.extension().is_some_and(|e| {
                        ["dbf", "prj", "cpg", "shx"]
                            .contains(&e.to_string_lossy().to_ascii_lowercase().as_str())
                    })
                    && !result.contains(&sibling)
                {
                    result.push(sibling);
                }
            }
        }
    }
    Ok(result)
}
fn open_files_blocking(
    files: &Mutex<HashMap<String, FileHandle>>,
    staged_reads: &Mutex<HashMap<String, StagedRead>>,
) -> Result<Vec<OpenFile>, String> {
    let paths = rfd::FileDialog::new()
        .set_title(locale::text("打开空间文件", "Open spatial files"))
        .add_filter(
            "GIS",
            &[
                "geojson", "json", "csv", "shp", "shx", "dbf", "prj", "cpg", "zip",
            ],
        )
        .pick_files()
        .unwrap_or_default();
    read_selected_files_with_cache(paths, files, Some(staged_reads))
}
// Paths come only from a native dialog or the window's OS drag/drop callback.
#[cfg(test)]
fn read_selected_files(
    paths: Vec<PathBuf>,
    files: &Mutex<HashMap<String, FileHandle>>,
) -> Result<Vec<OpenFile>, String> {
    read_selected_files_with_cache(paths, files, None)
}
fn read_selected_files_with_cache(
    paths: Vec<PathBuf>,
    files: &Mutex<HashMap<String, FileHandle>>,
    staged_reads: Option<&Mutex<HashMap<String, StagedRead>>>,
) -> Result<Vec<OpenFile>, String> {
    if paths.len() > 100 { return Err("每次最多导入 100 个文件".into()); }
    let mut unique = Vec::new();
    for path in paths {
        reject_credentials_path(&path)?;
        let path = fs::canonicalize(path).map_err(io_error)?;
        if !path.is_file() { return Err("请拖入矢量文件，不支持目录".into()); }
        reject_credentials_path(&path).map_err(|_| "不能导入凭据目录中的文件".to_string())?;
        let extension = path.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
        if !["geojson", "json", "csv", "shp", "shx", "dbf", "prj", "cpg", "zip"].contains(&extension.as_str()) {
            return Err("仅支持 GeoJSON、CSV、SHP 文件组和 ZIP".into());
        }
        if !unique.contains(&path) { unique.push(path); }
    }
    let mut out = Vec::new();
    let mut pending = Vec::new();
    let mut cached_bytes = Vec::new();
    let mut total = 0u64;
    for path in shapefile_group(unique)? {
        let size = fs::metadata(&path).map_err(io_error)?.len();
        total = total.checked_add(size).ok_or("文件过大")?;
        if size > MAX_FILE || total > MAX_FILE {
            return Err("单次导入文件总大小不能超过 256 MiB".into());
        }
        let is_shp = path
            .extension()
            .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case("shp"));
        let (hash, staged) = if staged_reads.is_some() {
            // Single-pass read + SHA-256: reuse bytes on the immediate `read_open_file` IPC call.
            let (bytes, file_hash) = read_file_and_hash(&path)?;
            let hash = if is_shp {
                shapefile_save::group_fingerprint(&path)?
            } else {
                file_hash
            };
            (hash, Some(bytes))
        } else {
            (fingerprint(&path)?, None)
        };
        if fs::metadata(&path).map_err(io_error)?.len() != size {
            return Err("读取时文件发生变化，请重试".into());
        }
        let id = uuid::Uuid::new_v4().to_string();
        let source_hash = hash_text(&hash);
        if let Some(bytes) = staged {
            cached_bytes.push((id.clone(), bytes));
        }
        pending.push((id.clone(), FileHandle { path: path.clone(), hash }));
        out.push(OpenFile {
            name: path.file_name().unwrap_or_default().to_string_lossy().into(),
            size,
            source_id: id,
            source_path: path.to_string_lossy().into_owned(),
            source_hash,
        });
    }
    files.lock().map_err(io_error)?.extend(pending);
    if let Some(cache) = staged_reads {
        store_staged_reads(cache, cached_bytes);
    }
    Ok(out)
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DroppedFiles {
    files: Vec<OpenFile>,
    error: Option<String>,
}
fn handle_drop(window: &tauri::Window, paths: Vec<PathBuf>) {
    let backend = window.state::<Backend>();
    let handles = backend.files.clone();
    let staged_reads = backend.staged_reads.clone();
    let window = window.clone();
    tauri::async_runtime::spawn(async move {
        let result = tauri::async_runtime::spawn_blocking(move || {
            read_selected_files_with_cache(paths, &handles, Some(&staged_reads))
        })
        .await;
        let payload = match result {
            Ok(Ok(files)) => DroppedFiles { files, error: None },
            Ok(Err(error)) => DroppedFiles { files: vec![], error: Some(error) },
            Err(error) => DroppedFiles { files: vec![], error: Some(io_error(error)) },
        };
        let _ = window.emit("gis-files-dropped", payload);
    });
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SavedFile {
    source_id: String,
    name: String,
    path: String,
    source_hash: String,
}
#[tauri::command]
async fn rename_source_file(state: State<'_, Backend>, source_id: String, new_name: String) -> Result<SavedFile, String> {
    let files = state.files.clone();
    tauri::async_runtime::spawn_blocking(move || rename_source_file_blocking(&files, &source_id, &new_name))
        .await.map_err(io_error)?
}

fn rename_source_file_blocking(files: &Mutex<HashMap<String, FileHandle>>, source_id: &str, new_name: &str) -> Result<SavedFile, String> {
    let mut handles = files.lock().map_err(io_error)?;
    let source = handles.get(source_id).ok_or("文件句柄失效，请重新打开图层")?.path.clone();
    let extension = source.extension().ok_or("来源文件没有扩展名")?.to_string_lossy();
    if !["csv", "geojson", "json", "shp", "zip"].contains(&extension.to_ascii_lowercase().as_str()) {
        return Err("该来源格式不支持重命名".into());
    }
    let trimmed = new_name.trim();
    let suffix = format!(".{extension}");
    let stem = if trimmed.to_ascii_lowercase().ends_with(&suffix.to_ascii_lowercase()) {
        &trimmed[..trimmed.len() - suffix.len()]
    } else { trimmed };
    let reserved = stem.split('.').next().unwrap_or_default().to_ascii_uppercase();
    if stem.is_empty() || stem.ends_with(['.', ' ']) || stem.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        || stem.chars().any(char::is_control) || ["CON", "PRN", "AUX", "NUL"].contains(&reserved.as_str())
        || (reserved.len() == 4 && (reserved.starts_with("COM") || reserved.starts_with("LPT")) && reserved.ends_with(['1','2','3','4','5','6','7','8','9'])) {
        return Err("文件名无效，请输入不含路径或保留字符的名称".into());
    }
    let parent = source.parent().ok_or("来源目录无效")?;
    let is_shp = extension.eq_ignore_ascii_case("shp");
    let sources = if is_shp { shapefile_save::group_paths(&source)? } else { vec![source.clone()] };
    let source_stem = source.file_stem().unwrap_or_default().to_string_lossy();
    let pairs: Vec<_> = sources.iter().map(|path| {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let suffix = if is_shp { name[source_stem.len()..].to_string() } else { format!(".{}", path.extension().unwrap_or_default().to_string_lossy()) };
        (path.clone(), parent.join(format!("{stem}{suffix}")))
    }).collect();
    let mut primary_hash: Option<Vec<u8>> = None;
    for (idx, (old, _)) in pairs.iter().enumerate() {
        let hash = fingerprint(old)?;
        if handles.values().any(|handle| handle.path == *old && handle.hash != hash) {
            return Err("源文件已被外部修改，请重新打开后重命名".into());
        }
        if idx == 0 {
            primary_hash = Some(hash);
        }
    }
    rename_file_group(&pairs, move_file_new)?;
    for handle in handles.values_mut() {
        if let Some((_, target)) = pairs.iter().find(|(old, _)| *old == handle.path) {
            // 重命名不改变内容，已核验的指纹继续用于后续保存冲突检查。
            handle.path = target.clone();
        }
    }
    let target = &pairs[0].1;
    let source_hash = match primary_hash {
        Some(h) => hash_text(&h),
        None => hash_text(&fingerprint(target)?),
    };
    Ok(SavedFile { source_id: source_id.into(), name: target.file_name().unwrap_or_default().to_string_lossy().into_owned(), path: target.to_string_lossy().into_owned(), source_hash })
}

fn move_file_new(source: &Path, target: &Path) -> Result<(), String> {
    publish_new(source, target)?;
    #[cfg(not(windows))]
    if let Err(error) = fs::remove_file(source) {
        let _ = fs::remove_file(target);
        return Err(io_error(error));
    }
    Ok(())
}

fn rename_file_group(pairs: &[(PathBuf, PathBuf)], mut move_file: impl FnMut(&Path, &Path) -> Result<(), String>) -> Result<(), String> {
    if pairs.iter().all(|(old, new)| old == new) { return Ok(()); }
    for (old, target) in pairs {
        let same_source = old.to_string_lossy().eq_ignore_ascii_case(&target.to_string_lossy());
        if target.try_exists().map_err(io_error)? && !same_source {
            return Err("目标目录中已有同名文件，不能覆盖，请使用其他名称".into());
        }
    }
    // 先暂存全部组件，兼容仅改变字母大小写，并在任何一步失败时还原文件组。
    let mut staged: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut published = 0usize;
    let result = (|| {
        for (old, _) in pairs {
            let temp = old.with_file_name(format!(".zgis-rename-{}.tmp", uuid::Uuid::new_v4()));
            move_file(old, &temp)?;
            staged.push((old.clone(), temp));
        }
        for ((_, temp), (_, target)) in staged.iter().zip(pairs) {
            move_file(temp, target)?;
            published += 1;
        }
        Ok(())
    })();
    if let Err(error) = result {
        let mut rollback_errors = Vec::new();
        for (index, (old, temp)) in staged.iter().enumerate().rev() {
            let current = if index < published { &pairs[index].1 } else { temp };
            if let Err(rollback_error) = move_file_new(current, old) { rollback_errors.push(rollback_error); }
        }
        return if rollback_errors.is_empty() { Err(error) } else { Err(format!("{error}；还原文件组失败：{}", rollback_errors.join("；"))) };
    }
    Ok(())
}
fn atomic_write(path: &Path, content: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let temp = path.with_file_name(format!(".zgis-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(io_error)?;
        file.write_all(content).map_err(io_error)?;
        file.sync_all().map_err(io_error)?;
        drop(file);
        verify_file_content(&temp, content)?;
        replace_file(&temp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}
/// Publish a new export without replacing an existing file, including races after the dialog.
fn atomic_write_new(path: &Path, content: &[u8]) -> Result<(), String> {
    use std::io::Write;
    if path.exists() {
        return Err("SHP 另存必须使用新 ZIP 文件名，不能覆盖已有文件".into());
    }
    let temp = path.with_file_name(format!(".zgis-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(io_error)?;
        file.write_all(content).map_err(io_error)?;
        file.sync_all().map_err(io_error)?;
        drop(file);
        verify_file_content(&temp, content)?;
        publish_new(&temp, path)?;
        Ok(())
    })();
    let _ = fs::remove_file(&temp);
    result
}
fn verify_file_content(path: &Path, content: &[u8]) -> Result<(), String> {
    use std::io::Read;
    let mut file = fs::File::open(path).map_err(io_error)?;
    if file.metadata().map_err(io_error)?.len() != content.len() as u64 {
        return Err("写入核验失败".into());
    }
    let mut buffer = [0u8; 64 * 1024];
    for expected in content.chunks(buffer.len()) {
        file.read_exact(&mut buffer[..expected.len()]).map_err(io_error)?;
        if &buffer[..expected.len()] != expected {
            return Err("写入核验失败".into());
        }
    }
    if file.read(&mut buffer[..1]).map_err(io_error)? != 0 {
        return Err("写入核验失败".into());
    }
    Ok(())
}
fn publish_new(temp: &Path, path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let source: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
        let target: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // No MOVEFILE_REPLACE_EXISTING: a target created after validation must survive.
        let result = unsafe {
            windows_sys::Win32::Storage::FileSystem::MoveFileExW(
                source.as_ptr(),
                target.as_ptr(),
                0,
            )
        };
        if result == 0 {
            return Err(format!(
                "新文件保存失败（目标可能已存在）：{}",
                std::io::Error::last_os_error()
            ));
        }
    }
    #[cfg(not(windows))]
    fs::hard_link(temp, path).map_err(|e| format!("新文件保存失败（目标可能已存在）：{e}"))?;
    Ok(())
}
#[cfg(windows)]
fn replace_file(temp: &Path, path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    if !path.exists() {
        return fs::rename(temp, path).map_err(io_error);
    }
    let target: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let source: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
    let result = unsafe {
        windows_sys::Win32::Storage::FileSystem::ReplaceFileW(
            target.as_ptr(),
            source.as_ptr(),
            std::ptr::null(),
            0,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if result == 0 {
        Err(std::io::Error::last_os_error().to_string())
    } else {
        Ok(())
    }
}
#[cfg(not(windows))]
fn replace_file(temp: &Path, path: &Path) -> Result<(), String> {
    fs::rename(temp, path).map_err(io_error)
}
#[tauri::command]
#[allow(clippy::too_many_arguments)] // 保持现有 Tauri IPC 的独立参数与恢复来源兼容。
async fn save_file(
    state: State<'_, Backend>,
    source_id: Option<String>,
    source_path: Option<String>,
    source_hash: Option<String>,
    suggested_name: String,
    content: Option<String>,
    transfer_id: Option<String>,
    overwrite: bool,
    preserve_extension: Option<String>,
) -> Result<Option<SavedFile>, String> {
    let content = match (content, transfer_id) {
        (Some(content), None) => staged_file::FileSaveContent::Inline(content),
        (None, Some(id)) => staged_file::FileSaveContent::Staged(file_content_upload::take(&id).await?),
        _ => return Err("保存正文与传输标识必须二选一".into()),
    };
    if content.len() > MAX_FILE {
        return Err("输出超过 256 MiB".into());
    }
    let files = state.files.clone();
    tauri::async_runtime::spawn_blocking(move || save_file_blocking(
        &files, source_id, source_path, source_hash, suggested_name, content,
        overwrite, preserve_extension,
    )).await.map_err(|_| "文件保存失败".to_string())?
}

#[allow(clippy::too_many_arguments)]
fn save_file_blocking(
    files: &Mutex<HashMap<String, FileHandle>>,
    source_id: Option<String>,
    source_path: Option<String>,
    source_hash: Option<String>,
    suggested_name: String,
    mut content: staged_file::FileSaveContent,
    overwrite: bool,
    preserve_extension: Option<String>,
) -> Result<Option<SavedFile>, String> {
    if overwrite {
        let mut handles = files.lock().map_err(io_error)?;
        let (path, expected_hash) = if let Some(handle) = handles.get(source_id.as_deref().unwrap_or("")) {
            let handle_hash = hash_text(&handle.hash);
            if let Some(caller_hash) = source_hash.as_deref() {
                if caller_hash != handle_hash {
                    return Err("源文件已被外部修改，请另存或重新打开".into());
                }
            }
            (handle.path.clone(), handle_hash)
        } else {
            let path = source_path.ok_or("文件句柄失效，请重新打开图层")?;
            let expected = source_hash.ok_or("来源指纹缺失，请重新打开图层")?;
            (PathBuf::from(path), expected)
        };
        reject_credentials_path(&path)?;
        let extension = path
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase();
        if !["csv", "geojson", "json"].contains(&extension.as_str()) {
            return Err("只允许保存 CSV、GeoJSON 或 JSON；SHP 文件组只读".into());
        }
        if preserve_extension.is_some() {
            return Err("另存为必须保留原文件扩展名，请通过导出为转换格式".into());
        }
        if hash_text(&fingerprint(&path)?) != expected_hash {
            return Err("源文件已被外部修改，请另存或重新打开".into());
        }
        content.publish(&path, false)?;
        let id = source_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let hash = fingerprint(&path)?;
        let current_hash = hash_text(&hash);
        handles.insert(
            id.clone(),
            FileHandle {
                path: path.clone(),
                hash,
            },
        );
        return Ok(Some(SavedFile {
            source_id: id,
            name: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into(),
            path: path.to_string_lossy().into(),
            source_hash: current_hash,
        }));
    }

    let selection = rfd::FileDialog::new()
        .set_title(locale::text("另存图层", "Save layer as"))
        .set_file_name(
            Path::new(&suggested_name)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy(),
        )
        .save_file();
    let Some(path) = selection else {
        return Ok(None);
    };
    reject_credentials_path(&path)?;
    let extension = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    if !["csv", "geojson", "json"].contains(&extension.as_str()) {
        return Err("只允许保存 CSV、GeoJSON 或 JSON；SHP 文件组只读".into());
    }
    let new_only = if let Some(expected) = preserve_extension {
        if !["csv", "geojson", "json"].contains(&expected.as_str()) || extension != expected {
            return Err("另存为必须保留原文件扩展名，请通过导出为转换格式".into());
        }
        true
    } else {
        false
    };
    let mut handles = files.lock().map_err(io_error)?;
    content.publish(&path, new_only)?;
    let id = source_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let hash = fingerprint(&path)?;
    let current_hash = hash_text(&hash);
    handles.insert(
        id.clone(),
        FileHandle {
            path: path.clone(),
            hash,
        },
    );
    Ok(Some(SavedFile {
        source_id: id,
        name: path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into(),
        path: path.to_string_lossy().into(),
        source_hash: current_hash,
    }))
}
#[tauri::command]
async fn stage_file_content(request: tauri::ipc::Request<'_>) -> Result<(), String> {
    file_content_upload::stage(request).await
}
#[tauri::command]
async fn save_recovery(app: tauri::AppHandle, request: tauri::ipc::Request<'_>) -> Result<(), String> {
    let packet = recovery_upload::parse_headers(request.headers()).and_then(|part| {
        let limit = if part.is_some() { recovery_upload::MAX_CHUNK_BYTES } else { MAX_FILE as usize };
        recovery_request_bytes(request.body(), limit).map(|bytes| (part, bytes))
    });
    let state = recovery_upload_state();
    // 同一锁覆盖分片接收和最终发布；部分接收绝不触及正式恢复文件。
    let mut guard = state.upload.clone().lock_owned().await;
    let dir = match app.path().app_local_data_dir() {
        Ok(dir) => dir,
        Err(error) => {
            guard.clear();
            state.wake.notify_one();
            return Err(io_error(error));
        }
    };
    let wake = state.wake.clone();
    let result = match tauri::async_runtime::spawn_blocking(move || {
        let result = save_recovery_packet(&mut guard, packet, &dir, std::time::Instant::now());
        // 即使前端已断开或不再等待响应，清理任务仍能观察到已接收的分片。
        wake.notify_one();
        result
    }).await {
        Ok(result) => result,
        Err(_) => {
            state.upload.lock().await.clear();
            state.wake.notify_one();
            Err("恢复数据保存失败".into())
        }
    };
    result
}

struct RecoveryUploadState {
    upload: Arc<AsyncMutex<recovery_upload::RecoveryUpload>>,
    wake: Arc<tokio::sync::Notify>,
}

fn recovery_upload_state() -> &'static RecoveryUploadState {
    static STATE: std::sync::OnceLock<RecoveryUploadState> = std::sync::OnceLock::new();
    STATE.get_or_init(|| {
        let upload = Arc::new(AsyncMutex::new(recovery_upload::RecoveryUpload::new(MAX_FILE as usize)));
        let wake = Arc::new(tokio::sync::Notify::new());
        let cleaner_upload = upload.clone();
        let cleaner_wake = wake.clone();
        // 单个清理任务，成功分片会刷新空闲期限；不为每个分片创建定时任务。
        tauri::async_runtime::spawn(async move {
            loop {
                let notified = cleaner_wake.notified();
                let delay = cleaner_upload.lock().await.expiration_delay(std::time::Instant::now());
                if let Some(delay) = delay {
                    let _ = tokio::time::timeout(delay, notified).await;
                } else {
                    notified.await;
                }
            }
        });
        RecoveryUploadState { upload, wake }
    })
}

type RecoveryPacket = Result<(Option<recovery_upload::RecoveryPart>, Vec<u8>), String>;

fn save_recovery_packet(
    upload: &mut recovery_upload::RecoveryUpload,
    packet: RecoveryPacket,
    dir: &Path,
    now: std::time::Instant,
) -> Result<(), String> {
    let (part, bytes) = match packet {
        Ok(packet) => packet,
        Err(error) => {
            upload.clear();
            return Err(error);
        }
    };
    if let Some(mut content) = upload.accept(part, bytes, now)? {
        fs::create_dir_all(dir).map_err(io_error)?;
        content.publish(&dir.join("recovery.json"), false)?;
        let _ = recovery_wal::clear_at_dir(dir);
    }
    Ok(())
}
#[tauri::command]
async fn load_recovery(app: tauri::AppHandle) -> Result<tauri::ipc::Response, String> {
    let path = app
        .path()
        .app_local_data_dir()
        .map_err(io_error)?
        .join("recovery.json");
    tauri::async_runtime::spawn_blocking(move || read_recovery_bytes(&path).map(tauri::ipc::Response::new))
        .await.map_err(|_| "恢复数据读取失败".to_string())?
}
fn recovery_request_bytes(body: &tauri::ipc::InvokeBody, limit: usize) -> Result<Vec<u8>, String> {
    if let tauri::ipc::InvokeBody::Json(Value::Array(values)) = body {
        // Tauri 的 postMessage 降级传输将 Raw 请求转为字节数组。
        if values.len() > limit { return Err("恢复数据过大".into()); }
        return values.iter().map(|value| value.as_u64().filter(|n| *n <= 255)
            .map(|n| n as u8).ok_or_else(|| "恢复数据结构无效".to_string())).collect();
    }
    let bytes = match body {
        tauri::ipc::InvokeBody::Raw(bytes) => bytes.as_slice(),
        // 保留旧原生测试及同版本内部调用的 JSON 参数兼容。
        tauri::ipc::InvokeBody::Json(value) => value.get("content").and_then(Value::as_str)
            .ok_or("恢复数据结构无效")?.as_bytes(),
    };
    if bytes.len() > limit { return Err("恢复数据过大".into()); }
    Ok(bytes.to_vec())
}
fn read_recovery_bytes(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(io_error(error)),
    };
    if file.metadata().map_err(io_error)?.len() > MAX_FILE { return Err("恢复数据过大".into()); }
    let mut bytes = Vec::new();
    file.take(MAX_FILE + 1).read_to_end(&mut bytes).map_err(io_error)?;
    if bytes.len() as u64 > MAX_FILE { return Err("恢复数据过大".into()); }
    std::str::from_utf8(&bytes).map_err(|_| "恢复数据编码无效".to_string())?;
    Ok(bytes)
}


pub fn run() {
    tauri::Builder::default()
        .manage(Backend::default())
        .manage(gdb::GdbState::default())
        .manage(app_update::UpdateState::default())
        .manage(mysql_catalog::MysqlBackend::default())
        .manage(database_passwords::PasswordStore::default())
        .manage(processing::ProcessingState)
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) = event {
                handle_drop(window, paths.clone());
            }
        })
        .manage(gis_mcp::GisMcp::default())
        .manage(codex_agent::CodexAgent::default())
        .setup(|app| {
            #[cfg(target_os = "macos")]
            macos_menu::install(app)?;
            // 完成启动尝试后再显示前端；失败详情由设置页状态呈现，不阻止地图工作区。
            let mcp = app.state::<gis_mcp::GisMcp>().inner().clone();
            mcp.attach_app_handle(app.handle().clone());
            let _ = tauri::async_runtime::block_on(mcp.enable());
            let app_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let _ = mcp_onboarding::gis_mcp_sync_bridge(app_handle).await;
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            locale::set_locale,
            gdb::gdb_open,
            gdb::gdb_read,
            gdb::gdb_cancel,
            processing::gis_run_analysis,
            processing::gis_run_analysis_by_id,
            processing::gis_cancel_analysis,
            gis_mcp::gis_mcp_status,
            gis_mcp::gis_mcp_set_mode,
            gis_mcp::gis_mcp_tool_catalog,
            gis_mcp::gis_mcp_set_enabled,
            gis_mcp::gis_workspace_sync,
            gis_mcp::gis_workspace_patch,
            gis_mcp::gis_results_drain,
            gis_mcp::gis_results_ack,
            gis_mcp::gis_mcp_audit,
            mcp_ui_bridge::gis_mcp_ui_ack,
            mcp_ui_bridge::gis_l3_pending_list,
            mcp_ui_bridge::gis_l3_confirm_decide,
            mcp_onboarding::gis_mcp_onboarding_status,
            mcp_onboarding::gis_mcp_configure_client,
            mcp_onboarding::gis_mcp_test_bridge,
            mcp_onboarding::gis_mcp_sync_bridge,
            excel_import::gis_excel_preview,
            excel_import::gis_excel_import,
            split_export::gis_plan_split_export,
            split_export::gis_execute_split_export,
            codex_agent::agent_open,
            codex_agent::agent_current,
            codex_agent::agent_read,
            codex_agent::agent_write,
            codex_agent::agent_resize,
            codex_agent::agent_close,
            export_shapefile,
            save_shapefile_folder,
            save_shapefile_source,
            open_files,
            read_open_file,
            save_file,
            stage_file_content,
            rename_source_file,
            save_recovery,
            load_recovery,
            recovery_wal::recovery_wal_append,
            recovery_wal::recovery_wal_read,
            recovery_wal::recovery_wal_clear,
            preferences::load_preferences,
            preferences::save_preferences,
            basemap_preview::fetch_basemap_tile,
            app_info::check_app_update,
            app_update::download_app_update,
            app_update::install_app_update,
            app_info::open_project_link,
            postgis::connect_database,
            postgis::disconnect_database,
            database_passwords::load_database_source_password,
            database_passwords::save_database_source_password,
            database_passwords::delete_database_source_password,
            mysql_catalog::connect_mysql_database,
            mysql_catalog::disconnect_mysql_database,
            mysql_catalog::load_mysql_sources,
            mysql_catalog::save_mysql_sources,
            mysql_catalog::discover_mysql_tables,
            mysql_catalog::preview_mysql_table,
            mysql_catalog::commit_mysql_changes,
            mysql_catalog::query_mysql_geometry,
            postgis_catalog::load_database_sources,
            postgis_catalog::save_database_sources,
            postgis_catalog::discover_database_tables,
            postgis_catalog::preview_database_table,
            postgis::discover_layers,
            postgis::query_layer,
            postgis::commit_changes,
            postgis::export_database
        ])
        .build(tauri::generate_context!())
        .expect("zGIS 启动失败")
        .run(|app, event| {
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::ExitRequested { code: None, api, .. } = &event {
                // 最后一个窗口已关闭时允许退出；尚有窗口的运行时请求继续经过确认。
                if let Some(window) = app.get_webview_window("main") {
                    api.prevent_exit();
                    let _ = window.close();
                }
            }
            if matches!(event, tauri::RunEvent::Exit) {
                app.state::<gdb::GdbState>().shutdown();
                proj_crs::shutdown_worker();
                let _ = app.state::<codex_agent::CodexAgent>().shutdown();
                app.state::<gis_mcp::GisMcp>().shutdown();
            }
        });
}
#[cfg(test)]
mod tests {
    use super::{ConnectionRegistry, Duration, bounded_json_size, append_database_feature};
    use serde_json::json;
    use std::future::Future;
    #[test]
    fn database_output_budget_counts_complete_baseline_utf8_and_json_escaping() {
        let baseline = serde_json::json!({"id":1,"名称":"中文 🎯\n\"","nested":{"items":["full","text"]}});
        let feature = serde_json::json!({"id":"1","geometry":null,"properties":baseline,"dbKey":{"id":1},"baseline":baseline});
        let base = serde_json::json!({"features":[],"srid":4326,"truncated":false});
        let mut bytes = bounded_json_size(&base, 100 * 1024 * 1024).unwrap();
        let mut features = vec![];
        append_database_feature(&mut features, feature.clone(), &mut bytes).unwrap();
        append_database_feature(&mut features, feature.clone(), &mut bytes).unwrap();
        let result = serde_json::json!({"features":features,"srid":4326,"truncated":false});
        assert_eq!(bytes, serde_json::to_vec(&result).unwrap().len());
        assert_eq!(result["features"][0]["baseline"], baseline);
        let actual = serde_json::to_vec(&feature).unwrap().len();
        assert_eq!(bounded_json_size(&feature, actual).unwrap(), actual);
        assert!(bounded_json_size(&feature, actual - 1).is_err());
    }
    #[test]
    fn oversized_database_feature_is_rejected_without_partial_append() {
        let feature = serde_json::json!({"baseline":{"required":"完整记录"}});
        let size = bounded_json_size(&feature, usize::MAX).unwrap();
        let mut bytes = 100 * 1024 * 1024 - size;
        let mut features = vec![];
        append_database_feature(&mut features, feature.clone(), &mut bytes).unwrap();
        assert_eq!(bytes, 100 * 1024 * 1024);
        assert!(append_database_feature(&mut features, feature.clone(), &mut bytes).is_err());
        assert_eq!(features, vec![feature]);
        assert_eq!(bytes, 100 * 1024 * 1024);
    }
    #[tokio::test]
    async fn busy_connection_does_not_block_other_connections_or_registration() {
        let registry = ConnectionRegistry::default();
        registry.insert("busy".into(), 1).await.unwrap();
        registry.insert("other".into(), 2).await.unwrap();
        let _busy = registry.acquire("busy").await.unwrap();
        let independent = async {
            assert_eq!(*registry.acquire("other").await.unwrap(), Some(2));
            registry.insert("new".into(), 3).await.unwrap();
            assert!(registry.remove("new").await.is_some());
        };
        tokio::time::timeout(Duration::from_secs(1), independent).await.unwrap();
    }
    #[tokio::test]
    async fn queued_operation_cannot_reuse_disconnected_connection() {
        let registry = ConnectionRegistry::default();
        registry.insert("connection".into(), 1).await.unwrap();
        let held = registry.acquire("connection").await.unwrap();
        let pending = registry.acquire("connection");
        tokio::pin!(pending);
        assert!(std::future::poll_fn(|cx| match pending.as_mut().poll(cx) {
            std::task::Poll::Pending => std::task::Poll::Ready(true),
            std::task::Poll::Ready(_) => std::task::Poll::Ready(false),
        }).await);
        registry.remove("connection").await.unwrap();
        drop(held);
        assert!(pending.await.is_err());
    }
    #[tokio::test]
    async fn connection_limit_and_timeout_invalidation_are_preserved() {
        let registry = ConnectionRegistry::default();
        for index in 0..8 { registry.insert(index.to_string(), index).await.unwrap(); }
        assert!(registry.insert("extra".into(), 8).await.is_err());
        let mut timed_out = registry.acquire("0").await.unwrap();
        timed_out.take();
        registry.remove("0").await;
        drop(timed_out);
        assert!(registry.acquire("0").await.is_err());
        registry.insert("extra".into(), 8).await.unwrap();
    }
    use super::*;
    #[test]
    fn rename_source_preserves_extension_and_registered_handles() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("original.geojson");
        fs::write(&source, b"{}").unwrap();
        let handles = Mutex::new(HashMap::new());
        let opened = read_selected_files(vec![source.clone()], &handles).unwrap();
        let saved = rename_source_file_blocking(&handles, &opened[0].source_id, "new.geojson").unwrap();
        assert_eq!(saved.name, "new.geojson");
        assert_eq!(saved.source_id, opened[0].source_id);
        assert!(!source.exists());
        let registry = handles.lock().unwrap();
        let handle = &registry[&saved.source_id];
        assert_eq!(handle.path.file_name().unwrap(), "new.geojson");
        assert_eq!(fingerprint(&handle.path).unwrap(), handle.hash);
    }
    #[test]
    fn rename_source_rejects_collision_invalid_names_and_external_changes() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("original.csv");
        fs::write(&source, b"a,b").unwrap();
        fs::write(dir.path().join("taken.csv"), b"other").unwrap();
        let handles = Mutex::new(HashMap::new());
        let opened = read_selected_files(vec![source.clone()], &handles).unwrap();
        for name in ["taken", "../outside", "CON", "LPT1", "bad.", "bad:", ""] {
            assert!(rename_source_file_blocking(&handles, &opened[0].source_id, name).is_err(), "{name}");
        }
        assert!(rename_source_file_blocking(&handles, "missing", "valid").is_err());
        assert_eq!(fs::read(dir.path().join("taken.csv")).unwrap(), b"other");
        assert_eq!(fs::read(&source).unwrap(), b"a,b");
        fs::write(&source, b"changed").unwrap();
        assert!(rename_source_file_blocking(&handles, &opened[0].source_id, "valid").is_err());
        assert!(source.exists());
    }
    #[test]
    fn rename_source_shapefile_updates_all_component_handles_and_rejects_partial_collision() {
        let dir = tempfile::tempdir().unwrap();
        for ext in ["shp", "shx", "dbf", "prj", "cpg"] { fs::write(dir.path().join(format!("old.{ext}")), ext).unwrap(); }
        let handles = Mutex::new(HashMap::new());
        let opened = read_selected_files(vec![dir.path().join("old.shp")], &handles).unwrap();
        fs::write(dir.path().join("new.dbf"), "existing").unwrap();
        assert!(rename_source_file_blocking(&handles, &opened[0].source_id, "new").is_err());
        assert!(dir.path().join("old.shp").exists());
        fs::remove_file(dir.path().join("new.dbf")).unwrap();
        rename_source_file_blocking(&handles, &opened[0].source_id, "new").unwrap();
        assert_eq!(handles.lock().unwrap().len(), 5);
        for handle in handles.lock().unwrap().values() {
            assert_eq!(handle.path.file_stem().unwrap(), "new");
            assert_eq!(fingerprint(&handle.path).unwrap(), handle.hash);
            assert!(!dir.path().join(format!("old.{}", handle.path.extension().unwrap().to_string_lossy())).exists());
        }
    }
    #[test]
    fn rename_source_group_rolls_back_partial_publication() {
        let dir = tempfile::tempdir().unwrap();
        let pairs: Vec<_> = ["shp", "dbf", "shx"].iter().map(|ext| {
            let old = dir.path().join(format!("old.{ext}"));
            fs::write(&old, ext).unwrap();
            (old, dir.path().join(format!("new.{ext}")))
        }).collect();
        let mut calls = 0;
        assert!(rename_file_group(&pairs, |old, new| {
            calls += 1;
            if calls == 5 { return Err("模拟组件发布失败".into()); }
            move_file_new(old, new)
        }).is_err());
        for (old, new) in &pairs { assert!(old.exists()); assert!(!new.exists()); }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
    }
    #[test]
    fn rename_source_case_only_preserves_content() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("old.csv");
        fs::write(&source, b"a,b").unwrap();
        let handles = Mutex::new(HashMap::new());
        let opened = read_selected_files(vec![source], &handles).unwrap();
        let renamed = rename_source_file_blocking(&handles, &opened[0].source_id, "OLD").unwrap();
        assert_eq!(renamed.name, "OLD.csv");
        assert_eq!(fs::read(&renamed.path).unwrap(), b"a,b");
    }
    #[test]
    fn selected_files_register_deduplicated_native_sources() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.geojson");
        fs::write(&path, b"{}").unwrap();
        let handles = Mutex::new(HashMap::new());
        let opened = read_selected_files(vec![path.clone(), path.clone()], &handles).unwrap();
        assert_eq!(opened.len(), 1);
        let registered = handles.lock().unwrap();
        assert_eq!(registered[&opened[0].source_id].path, fs::canonicalize(path).unwrap());
        assert_eq!(registered[&opened[0].source_id].hash, Sha256::digest(b"{}").to_vec());
        assert_eq!(opened[0].size, 2);
        assert!(serde_json::to_value(&opened[0]).unwrap().get("bytes").is_none());
        assert_eq!(read_open_file_bytes(&registered[&opened[0].source_id]).unwrap(), b"{}");
    }
    #[test]
    fn staged_open_reads_and_hashes_once_and_consumes_cache() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("staged.geojson");
        let payload = br#"{"type":"FeatureCollection","features":[]}"#;
        fs::write(&path, payload).unwrap();
        let handles = Mutex::new(HashMap::new());
        let staged = Mutex::new(HashMap::new());
        let opened = read_selected_files_with_cache(vec![path], &handles, Some(&staged)).unwrap();
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].source_hash, hash_text(&Sha256::digest(payload)));
        assert_eq!(
            take_staged_read(&staged, &opened[0].source_id).as_deref(),
            Some(payload.as_slice())
        );
        // One-shot consumption frees cached bytes immediately.
        assert!(take_staged_read(&staged, &opened[0].source_id).is_none());
    }
    #[test]
    fn binary_read_rejects_changed_and_oversized_source() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("changed.geojson");
        fs::write(&path, b"old").unwrap();
        let handle = FileHandle { path: path.clone(), hash: fingerprint(&path).unwrap() };
        fs::write(&path, b"new").unwrap();
        assert!(read_open_file_bytes(&handle).unwrap_err().contains("发生变化"));
        fs::File::create(&path).unwrap().set_len(MAX_FILE + 1).unwrap();
        assert!(read_open_file_bytes(&handle).unwrap_err().contains("256 MiB"));
        let handles = Mutex::new(HashMap::new());
        assert!(read_selected_files(vec![path], &handles).is_err());
        assert!(handles.lock().unwrap().is_empty());
    }
    #[test]
    fn recovery_binary_transport_preserves_bytes_and_read_bounds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recovery.json");
        assert!(read_recovery_bytes(&path).unwrap().is_empty());
        let content = r#"{"note":"中文\\\"","layers":[]}"#.as_bytes();
        fs::write(&path, content).unwrap();
        assert_eq!(read_recovery_bytes(&path).unwrap(), content);
        assert_eq!(recovery_request_bytes(&tauri::ipc::InvokeBody::Raw(content.to_vec()), MAX_FILE as usize).unwrap(), content);
        assert_eq!(recovery_request_bytes(&tauri::ipc::InvokeBody::Json(json!(content)), MAX_FILE as usize).unwrap(), content);
        assert!(recovery_request_bytes(&tauri::ipc::InvokeBody::Json(json!([256])), MAX_FILE as usize).is_err());
        assert!(recovery_request_bytes(&tauri::ipc::InvokeBody::Json(json!([1.5])), MAX_FILE as usize).is_err());
        assert_eq!(recovery_request_bytes(&tauri::ipc::InvokeBody::Json(json!({"content": std::str::from_utf8(content).unwrap()})), MAX_FILE as usize).unwrap(), content);
        assert!(recovery_request_bytes(&tauri::ipc::InvokeBody::Json(json!({"content": 1})), MAX_FILE as usize).is_err());
        assert!(recovery_request_bytes(&tauri::ipc::InvokeBody::Raw(content.to_vec()), content.len() - 1).is_err());
        assert!(recovery_request_bytes(&tauri::ipc::InvokeBody::Json(json!(content)), content.len() - 1).is_err());
        fs::write(&path, [0xff]).unwrap();
        assert!(read_recovery_bytes(&path).unwrap_err().contains("编码"));
        fs::File::create(&path).unwrap().set_len(MAX_FILE + 1).unwrap();
        assert!(read_recovery_bytes(&path).unwrap_err().contains("过大"));
    }
    #[test]
    fn recovery_split_packets_only_publish_a_complete_valid_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recovery.json");
        let original = b"{\"version\":1}";
        atomic_write(&path, original).unwrap();
        let now = std::time::Instant::now();
        let mut upload = recovery_upload::RecoveryUpload::new(MAX_FILE as usize);
        let packet = |index: usize, final_part: bool, bytes: &[u8]| {
            let mut headers = tauri::http::HeaderMap::new();
            headers.insert("x-zgis-recovery-id", "56be7bdd-0f21-4ec3-b9ee-482ec27f6242".parse().unwrap());
            headers.insert("x-zgis-recovery-part", index.to_string().parse().unwrap());
            headers.insert("x-zgis-recovery-final", final_part.to_string().parse().unwrap());
            recovery_upload::parse_headers(&headers).map(|part| (part, bytes.to_vec()))
        };
        save_recovery_packet(&mut upload, packet(0, false, b"["), dir.path(), now).unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(save_recovery_packet(&mut upload, packet(1, true, b"}"), dir.path(), now).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        save_recovery_packet(&mut upload, packet(0, false, b"["), dir.path(), now).unwrap();
        assert!(save_recovery_packet(&mut upload, Err("invalid header".into()), dir.path(), now).is_err());
        assert!(save_recovery_packet(&mut upload, packet(1, true, b"]"), dir.path(), now).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        let snapshot = "{\"note\":\"中文\"}".as_bytes();
        save_recovery_packet(&mut upload, packet(0, false, &snapshot[..10]), dir.path(), now).unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
        save_recovery_packet(&mut upload, packet(1, true, &snapshot[10..]), dir.path(), now).unwrap();
        assert_eq!(fs::read(&path).unwrap(), snapshot);
        let untouched = dir.path().join("no-partial-files");
        save_recovery_packet(&mut upload, packet(0, false, b"["), &untouched, now).unwrap();
        assert!(!untouched.exists());
    }
    #[test]
    fn recovery_snapshot_publish_clears_stale_wal_only_after_final_commit() {
        let dir = tempfile::tempdir().unwrap();
        assert!(recovery_wal::append_at_dir(
            dir.path(),
            1,
            json!({"kind": "rename", "layerId": "l1", "displayName": "Pending"})
        )
        .unwrap());
        assert_eq!(recovery_wal::read_at_dir(dir.path()).unwrap().len(), 1);

        let now = std::time::Instant::now();
        let mut upload = recovery_upload::RecoveryUpload::new(MAX_FILE as usize);
        let mut h0 = tauri::http::HeaderMap::new();
        h0.insert("x-zgis-recovery-id", "56be7bdd-0f21-4ec3-b9ee-482ec27f6243".parse().unwrap());
        h0.insert("x-zgis-recovery-part", "0".parse().unwrap());
        h0.insert("x-zgis-recovery-final", "false".parse().unwrap());
        let p0 = recovery_upload::parse_headers(&h0).map(|p| (p, b"{\"layers\":".to_vec()));
        save_recovery_packet(&mut upload, p0, dir.path(), now).unwrap();
        // Partial chunk must NOT clear existing WAL.
        assert_eq!(recovery_wal::read_at_dir(dir.path()).unwrap().len(), 1);

        let mut h1 = tauri::http::HeaderMap::new();
        h1.insert("x-zgis-recovery-id", "56be7bdd-0f21-4ec3-b9ee-482ec27f6243".parse().unwrap());
        h1.insert("x-zgis-recovery-part", "1".parse().unwrap());
        h1.insert("x-zgis-recovery-final", "true".parse().unwrap());
        let p1 = recovery_upload::parse_headers(&h1).map(|p| (p, b"[]}".to_vec()));
        save_recovery_packet(&mut upload, p1, dir.path(), now).unwrap();
        // Final compacted snapshot publish must automatically clear stale WAL.
        assert!(recovery_wal::read_at_dir(dir.path()).unwrap().is_empty());
        assert_eq!(fs::read(dir.path().join("recovery.json")).unwrap(), b"{\"layers\":[]}");
    }
    #[test]
    fn selected_files_failure_does_not_register_partial_batch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.geojson");
        fs::write(&path, b"{}").unwrap();
        let bad = dir.path().join("a.exe"); fs::write(&bad, b"x").unwrap();
        let handles = Mutex::new(HashMap::new());
        assert!(read_selected_files(vec![path, bad], &handles).is_err());
        assert!(read_selected_files(vec![dir.path().to_path_buf()], &handles).is_err());
        let credentials = dir.path().join("_credentials"); fs::create_dir(&credentials).unwrap();
        let secret = credentials.join("private.json"); fs::write(&secret, b"{}").unwrap();
        assert!(read_selected_files(vec![secret], &handles).is_err());
        assert!(handles.lock().unwrap().is_empty());
    }
    #[test]
    fn selected_shp_includes_companions_once() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a.shp", "a.dbf", "a.prj", "b.dbf"] { fs::write(dir.path().join(name), b"x").unwrap(); }
        let handles = Mutex::new(HashMap::new());
        let files = read_selected_files(vec![dir.path().join("a.shp"), dir.path().join("a.dbf")], &handles).unwrap();
        assert_eq!(files.len(), 3);
        assert!(!files.iter().any(|f| f.name == "b.dbf"));
    }
    #[test]
    fn shapefile_only_adds_same_stem_companions() {
        let dir = tempfile::tempdir().unwrap();
        for file in ["a.SHP", "a.dbf", "a.PRJ", "b.dbf", "a.txt"] {
            fs::write(dir.path().join(file), b"x").unwrap();
        }
        let group = shapefile_group(vec![dir.path().join("a.SHP")]).unwrap();
        assert_eq!(group.len(), 3);
        assert!(!group.contains(&dir.path().join("b.dbf")));
        assert!(!group.contains(&dir.path().join("a.txt")));
    }
    #[test]
    fn identifiers_are_quoted() {
        assert_eq!(
            ident("a\";DROP TABLE x;--").unwrap(),
            "\"a\"\";DROP TABLE x;--\""
        );
        assert!(ident("\0").is_err());
    }
    #[test]
    fn atomic_save_and_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("数据.csv");
        atomic_write(&path, b"old").unwrap();
        let first = fingerprint(&path).unwrap();
        atomic_write(&path, b"new").unwrap();
        assert_ne!(first, fingerprint(&path).unwrap());
        assert_eq!(fs::read(path).unwrap(), b"new");
    }
    #[test]
    fn streaming_write_verification_checks_every_block_and_length() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("verify.csv");
        let content = vec![b'a'; 2 * 64 * 1024 + 37];
        atomic_write(&path, &content).unwrap();
        verify_file_content(&path, &content).unwrap();
        let mut changed = content.clone();
        changed[64 * 1024 + 1] = b'b';
        assert!(verify_file_content(&path, &changed).is_err());
        assert!(verify_file_content(&path, &content[..content.len() - 1]).is_err());
        changed.push(b'c');
        assert!(verify_file_content(&path, &changed).is_err());
        atomic_write(&path, b"").unwrap();
        verify_file_content(&path, b"").unwrap();
    }
    #[test]
    fn text_save_keeps_source_conflicts_and_final_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.csv");
        fs::write(&path, b"old").unwrap();
        let files = Mutex::new(HashMap::from([("source".to_string(), FileHandle {
            path: path.clone(), hash: fingerprint(&path).unwrap(),
        })]));
        fs::write(&path, b"external").unwrap();
        let save = |content: &str, preserve| save_file_blocking(
            &files, Some("source".into()), None, None, "source.csv".into(), content.to_string().into(), true, preserve,
        );
        assert!(save("new", None).err().unwrap().contains("外部修改"));
        assert_eq!(fs::read(&path).unwrap(), b"external");
        files.lock().unwrap().get_mut("source").unwrap().hash = fingerprint(&path).unwrap();
        assert!(save("new", Some("csv".into())).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"external");
        let result = save("new", None).unwrap().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        let actual = fingerprint(&path).unwrap();
        assert_eq!(result.source_hash, hash_text(&actual));
        assert_eq!(files.lock().unwrap().get("source").unwrap().hash, actual);
        let mut staged = staged_file::StagedFile::new().unwrap();
        staged.append(&[b'x'; 64 * 1024]).unwrap();
        staged.append("中文😀".as_bytes()).unwrap();
        staged.finish(false).unwrap();
        let saved = save_file_blocking(
            &files, Some("source".into()), None, None, "source.csv".into(),
            staged_file::FileSaveContent::Staged(staged), true, None,
        ).unwrap().unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), 64 * 1024 + 10);
        assert_eq!(saved.source_hash, hash_text(&fingerprint(&path).unwrap()));
    }
    #[test]
    fn shp_folder_roundtrip_has_five_files_without_zip() {
        let dir = tempfile::tempdir().unwrap();
        let features = vec![json!({"type":"Feature", "geometry":{"type":"Point", "coordinates":[116.4,39.9]}, "properties":{"name":"北京"}})];
        let parts = shapefile_export::build_components_crs(&features, "EPSG:3857").unwrap();
        let path = write_shapefile_group(dir.path(), "points", &parts).unwrap();
        assert_eq!(path, dir.path().join("points.shp"));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 5);
        let mut reader = shapefile::Reader::from_path(path).unwrap();
        let records = reader.read().unwrap();
        assert_eq!(records.len(), 1);
        assert!(matches!(&records[0].0, shapefile::Shape::Point(p) if (p.x - 12957588.728).abs() < 1.0));
        assert!(fs::read_to_string(dir.path().join("points.prj")).unwrap().contains("3857"));
        assert_eq!(fs::read_to_string(dir.path().join("points.cpg")).unwrap(), "UTF-8");
    }
    #[test]
    fn shp_folder_conflict_preserves_existing_group_and_rolls_back_failure() {
        let dir = tempfile::tempdir().unwrap();
        let existing = dir.path().join("points.dbf");
        fs::write(&existing, b"original").unwrap();
        let parts = vec![("shp", b"new".to_vec()), ("dbf", b"new".to_vec())];
        assert!(write_shapefile_group(dir.path(), "points", &parts).is_err());
        assert_eq!(fs::read(&existing).unwrap(), b"original");
        assert!(!dir.path().join("points.shp").exists());
        let broken = vec![("shp", b"new".to_vec()), ("missing/dbf", b"new".to_vec())];
        assert!(write_shapefile_group(dir.path(), "other", &broken).is_err());
        assert!(!dir.path().join("other.shp").exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
    #[test]
    fn new_export_never_replaces_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new.zip");
        atomic_write_new(&path, b"original").unwrap();
        assert!(atomic_write_new(&path, b"replacement").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
    #[test]
    fn publish_rejects_target_created_after_validation() {
        let dir = tempfile::tempdir().unwrap();
        let temp = dir.path().join("pending.tmp");
        let target = dir.path().join("new.zip");
        assert!(!target.exists());
        fs::write(&temp, b"new").unwrap();
        fs::write(&target, b"created-by-another-process").unwrap();
        assert!(publish_new(&temp, &target).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"created-by-another-process");
        assert_eq!(fs::read(&temp).unwrap(), b"new");
    }
    #[test]
    fn save_file_verifies_caller_source_hash_and_rejects_credentials_paths() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.csv");
        fs::write(&path, b"v1").unwrap();
        let h1 = fingerprint(&path).unwrap();
        let files = Mutex::new(HashMap::from([(
            "src-1".to_string(),
            FileHandle {
                path: path.clone(),
                hash: h1.clone(),
            },
        )]));

        // Stale caller source_hash must be rejected even when source_id exists in handles
        let stale_err = save_file_blocking(
            &files,
            Some("src-1".into()),
            None,
            Some("0000000000000000000000000000000000000000000000000000000000000000".into()),
            "data.csv".into(),
            "v2".to_string().into(),
            true,
            None,
        )
        .err()
        .unwrap();
        assert!(stale_err.contains("外部修改"));
        assert_eq!(fs::read(&path).unwrap(), b"v1");

        // Matching caller source_hash succeeds and updates handle hash atomically
        let saved = save_file_blocking(
            &files,
            Some("src-1".into()),
            None,
            Some(hash_text(&h1)),
            "data.csv".into(),
            "v2".to_string().into(),
            true,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"v2");
        assert_eq!(saved.source_hash, hash_text(&fingerprint(&path).unwrap()));

        // _credentials target must be rejected even via overwrite handle or fallback source_path
        let cred_dir = dir.path().join("_credentials");
        fs::create_dir_all(&cred_dir).unwrap();
        let cred_file = cred_dir.join("leak.csv");
        fs::write(&cred_file, b"secret").unwrap();
        let cred_hash = hash_text(&fingerprint(&cred_file).unwrap());
        assert!(save_file_blocking(
            &files,
            None,
            Some(cred_file.to_string_lossy().into_owned()),
            Some(cred_hash),
            "leak.csv".into(),
            "overwrite".to_string().into(),
            true,
            None,
        )
        .is_err());
        assert_eq!(fs::read(&cred_file).unwrap(), b"secret");
    }
    #[test]
    fn ensure_safe_local_path_blocks_unc_device_ads_traversal_and_credentials_variants() {
        let dir = tempfile::tempdir().unwrap();
        let valid = dir.path().join("safe.geojson");
        assert!(ensure_safe_local_path(&valid.to_string_lossy(), false).is_ok());

        for bad in [
            "",
            "relative/out.geojson",
            "C:\\tmp\\a\0b.geojson",
            r"\\192.168.1.10\share\out.geojson",
            "//192.168.1.10/share/out.geojson",
            r"\\?\UNC\server\share\out.geojson",
            r"\\.\PhysicalDrive0",
            r"C:\tmp\file.geojson:hidden",
            r"C:\tmp\_credentials::$INDEX_ALLOCATION\out.geojson",
            r"C:\tmp\_CREDENTIALS\out.geojson",
            r"C:\tmp\_CREDE~1\out.geojson",
            r"C:\tmp\_credentials.\out.geojson",
            r"C:\tmp\..\escape.geojson",
        ] {
            assert!(
                ensure_safe_local_path(bad, false).is_err(),
                "expected ensure_safe_local_path to reject: {bad}"
            );
        }

        // Canonicalizing existing ancestor catches symlinks into _credentials even for nonexistent leaf
        let cred_dir = dir.path().join("_credentials");
        fs::create_dir(&cred_dir).unwrap();
        let link_dir = dir.path().join("innocent_link");
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_dir(&cred_dir, &link_dir);
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&cred_dir, &link_dir);
        if linked.is_ok() {
            let escaped = link_dir.join("new_export.geojson");
            assert!(ensure_safe_local_path(&escaped.to_string_lossy(), false).is_err());
            assert!(reject_credentials_path(&escaped).is_err());
        }
    }
}
