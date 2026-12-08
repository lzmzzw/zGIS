use serde::{Deserialize, Serialize};
use futures_util::TryStreamExt;
use serde_json::{json, Value};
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
use tokio_postgres::{Client, NoTls};
mod shapefile_export;
mod shapefile_save;
mod spatial;
mod processing;
mod analysis_runtime;
mod gis_mcp;
mod mcp_credentials;
mod vector_files;
mod preferences;
mod codex_agent;
mod basemap_preview;
mod app_info;
mod app_update;
mod postgis_catalog;
mod mysql_catalog;
mod database_passwords;
mod recovery_upload;
mod staged_file;
mod file_content_upload;
mod locale;
mod gdb;
mod gdb_contract;
mod gdb_native;
pub use gdb::worker_entry as gdb_worker_entry;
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
            source_hash: hash_text(&fingerprint(&path)?),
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
#[derive(Default)]
pub struct Backend {
    files: Arc<Mutex<HashMap<String, FileHandle>>>,
    databases: ConnectionRegistry<Client>,
}
// 目录锁只保护注册表；同一连接顺序执行，独立连接互不阻塞。
pub(crate) struct ConnectionRegistry<T> {
    entries: AsyncMutex<HashMap<String, Arc<AsyncMutex<Option<T>>>>>,
}
impl<T> Default for ConnectionRegistry<T> {
    fn default() -> Self { Self { entries: AsyncMutex::new(HashMap::new()) } }
}
impl<T> ConnectionRegistry<T> {
    async fn insert(&self, id: String, client: T) -> Result<(), String> {
        let mut entries = self.entries.lock().await;
        if entries.len() >= 8 {
            return Err("连接数量已达上限，请断开不用的连接".into());
        }
        entries.insert(id, Arc::new(AsyncMutex::new(Some(client))));
        Ok(())
    }
    async fn acquire(&self, id: &str) -> Result<tokio::sync::OwnedMutexGuard<Option<T>>, String> {
        let connection = self.entries.lock().await.get(id).cloned().ok_or("连接已失效")?;
        let client = tokio::time::timeout(Duration::from_secs(35), connection.clone().lock_owned())
            .await.map_err(|_| "连接忙，请等待当前操作完成后重试")?;
        // 断开会先移除注册表项，已排队请求不得在断开后继续使用旧连接。
        if !self.entries.lock().await.get(id).is_some_and(|current| Arc::ptr_eq(current, &connection)) {
            return Err("连接已失效".into());
        }
        Ok(client)
    }
    async fn remove(&self, id: &str) -> Option<Arc<AsyncMutex<Option<T>>>> {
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
fn ident(s: &str) -> Result<String, String> {
    if s.is_empty() || s.contains('\0') {
        return Err("无效 SQL 标识".into());
    }
    Ok(format!("\"{}\"", s.replace('"', "\"\"")))
}
fn table_sql(schema: &str, table: &str) -> Result<String, String> {
    Ok(format!("{}.{}", ident(schema)?, ident(table)?))
}
fn io_error(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn bounded_json_size(value: &impl Serialize, limit: usize) -> Result<usize, String> {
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
fn append_database_feature(features: &mut Vec<Value>, feature: Value, bytes: &mut usize) -> Result<(), String> {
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
#[tauri::command]
async fn open_files(state: State<'_, Backend>) -> Result<Vec<OpenFile>, String> {
    let files = state.files.clone();
    tauri::async_runtime::spawn_blocking(move || open_files_blocking(&files))
        .await
        .map_err(io_error)?
}
#[tauri::command]
async fn read_open_file(state: State<'_, Backend>, source_id: String) -> Result<tauri::ipc::Response, String> {
    let handle = state.files.lock().map_err(io_error)?.get(&source_id).cloned()
        .ok_or("文件来源已失效，请重新打开")?;
    tauri::async_runtime::spawn_blocking(move || read_open_file_bytes(&handle).map(tauri::ipc::Response::new))
        .await.map_err(io_error)?
}
fn read_open_file_bytes(handle: &FileHandle) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let size = fs::metadata(&handle.path).map_err(io_error)?.len();
    if size > MAX_FILE { return Err("文件超过 256 MiB".into()); }
    let mut bytes = Vec::with_capacity(size as usize);
    fs::File::open(&handle.path).map_err(io_error)?.take(MAX_FILE + 1)
        .read_to_end(&mut bytes).map_err(io_error)?;
    if bytes.len() as u64 != size { return Err("读取时文件发生变化，请重试".into()); }
    let hash = if handle.path.extension().is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case("shp")) {
        fingerprint(&handle.path)?
    } else { Sha256::digest(&bytes).to_vec() };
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
    read_selected_files(paths, files)
}
// Paths come only from a native dialog or the window's OS drag/drop callback.
fn read_selected_files(
    paths: Vec<PathBuf>,
    files: &Mutex<HashMap<String, FileHandle>>,
) -> Result<Vec<OpenFile>, String> {
    if paths.len() > 100 { return Err("每次最多导入 100 个文件".into()); }
    let mut unique = Vec::new();
    for path in paths {
        let path = fs::canonicalize(path).map_err(io_error)?;
        if !path.is_file() { return Err("请拖入矢量文件，不支持目录".into()); }
        if path.components().any(|c| c.as_os_str().to_string_lossy().eq_ignore_ascii_case("_credentials")) {
            return Err("不能导入凭据目录中的文件".into());
        }
        let extension = path.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
        if !["geojson", "json", "csv", "shp", "shx", "dbf", "prj", "cpg", "zip"].contains(&extension.as_str()) {
            return Err("仅支持 GeoJSON、CSV、SHP 文件组和 ZIP".into());
        }
        if !unique.contains(&path) { unique.push(path); }
    }
    let mut out = Vec::new();
    let mut pending = Vec::new();
    let mut total = 0u64;
    for path in shapefile_group(unique)? {
        let size = fs::metadata(&path).map_err(io_error)?.len();
        total = total.checked_add(size).ok_or("文件过大")?;
        if size > MAX_FILE || total > MAX_FILE {
            return Err("单次导入文件总大小不能超过 256 MiB".into());
        }
        let hash = fingerprint(&path)?;
        if fs::metadata(&path).map_err(io_error)?.len() != size {
            return Err("读取时文件发生变化，请重试".into());
        }
        let id = uuid::Uuid::new_v4().to_string();
        let source_hash = hash_text(&hash);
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
    Ok(out)
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DroppedFiles {
    files: Vec<OpenFile>,
    error: Option<String>,
}
fn handle_drop(window: &tauri::Window, paths: Vec<PathBuf>) {
    let handles = window.state::<Backend>().files.clone();
    let window = window.clone();
    tauri::async_runtime::spawn(async move {
        let result = tauri::async_runtime::spawn_blocking(move || read_selected_files(paths, &handles)).await;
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
    for (old, _) in &pairs {
        let hash = fingerprint(old)?;
        if handles.values().any(|handle| handle.path == *old && handle.hash != hash) {
            return Err("源文件已被外部修改，请重新打开后重命名".into());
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
    Ok(SavedFile { source_id: source_id.into(), name: target.file_name().unwrap_or_default().to_string_lossy().into_owned(), path: target.to_string_lossy().into_owned(), source_hash: hash_text(&fingerprint(target)?) })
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
    let path = if overwrite {
        let (path, expected_hash) = {
            let handles = files.lock().map_err(io_error)?;
            if let Some(handle) = handles.get(source_id.as_deref().unwrap_or("")) {
                (handle.path.clone(), hash_text(&handle.hash))
            } else {
                let path = source_path.ok_or("文件句柄失效，请重新打开图层")?;
                let expected = source_hash.ok_or("来源指纹缺失，请重新打开图层")?;
                (PathBuf::from(path), expected)
            }
        };
        if hash_text(&fingerprint(&path)?) != expected_hash {
            return Err("源文件已被外部修改，请另存或重新打开".into());
        }
        path
    } else {
        let selection = rfd::FileDialog::new()
            .set_title(locale::text("另存图层", "Save layer as"))
            .set_file_name(
                Path::new(&suggested_name)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy(),
            )
            .save_file();
        match selection {
            Some(path) => path,
            None => return Ok(None),
        }
    };
    let extension = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    if !["csv", "geojson", "json"].contains(&extension.as_str()) {
        return Err("只允许保存 CSV、GeoJSON 或 JSON；SHP 文件组只读".into());
    }
    if let Some(expected) = preserve_extension {
        if overwrite || !["csv", "geojson", "json"].contains(&expected.as_str()) || extension != expected {
            return Err("另存为必须保留原文件扩展名，请通过导出为转换格式".into());
        }
        content.publish(&path, true)?;
    } else {
        content.publish(&path, false)?;
    }
    let id = source_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let hash = fingerprint(&path)?;
    let current_hash = hash_text(&hash);
    let mut handles = files.lock().map_err(io_error)?;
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConnectionConfig {
    host: String,
    port: u16,
    database: String,
    user: String,
    password: String,
    ssl_mode: String,
}
#[tauri::command]
async fn connect_database(
    state: State<'_, Backend>,
    config: ConnectionConfig,
) -> Result<String, String> {
    let mut cfg = tokio_postgres::Config::new();
    cfg.host(&config.host)
        .port(config.port)
        .dbname(&config.database)
        .user(&config.user)
        .password(&config.password)
        .connect_timeout(Duration::from_secs(10));
    let client = tokio::time::timeout(Duration::from_secs(10), async {
        Ok::<_, String>(match config.ssl_mode.as_str() {
        "disable" => {
            let (c, connection) = cfg
                .connect(NoTls)
                .await
                .map_err(|_| "数据库连接失败，请检查连接参数".to_string())?;
            tauri::async_runtime::spawn(async move {
                let _ = connection.await;
            });
            c
        }
        "require" | "prefer" => {
            cfg.ssl_mode(tokio_postgres::config::SslMode::Require);
            let tls = postgres_native_tls::MakeTlsConnector::new(
                native_tls::TlsConnector::new().map_err(io_error)?,
            );
            let (c, connection) = cfg
                .connect(tls)
                .await
                .map_err(|_| "TLS 数据库连接失败，请检查连接参数与受信证书".to_string())?;
            tauri::async_runtime::spawn(async move {
                let _ = connection.await;
            });
            c
        }
        _ => return Err("sslMode 必须为 disable、require 或 prefer".into()),
        })
    }).await.map_err(|_| "数据库连接超时")??;
    tokio::time::timeout(Duration::from_secs(10),
        client.batch_execute("SET statement_timeout='30s'; SET lock_timeout='5s'"))
        .await.map_err(|_| "数据库会话初始化超时")?
        .map_err(|_| "数据库会话初始化失败")?;
    let id = uuid::Uuid::new_v4().to_string();
    state.databases.insert(id.clone(), client).await?;
    Ok(id)
}
#[tauri::command]
async fn disconnect_database(
    state: State<'_, Backend>,
    connection_id: String,
) -> Result<(), String> {
    // 执行中事务允许完成；最后一个操作归还连接时自动释放，不阻塞窗口断开。
    state.databases.remove(&connection_id).await;
    Ok(())
}
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct Column {
    name: String,
    #[serde(rename = "type")]
    data_type: String,
    nullable: bool,
    #[serde(default)]
    generated: bool,
    #[serde(default)]
    has_default: bool,
}
#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Layer {
    schema: String,
    table: String,
    geometry_column: String,
    geometry_kind: String,
    srid: i32,
    key_columns: Vec<String>,
    columns: Vec<Column>,
}
async fn discover(client: &Client) -> Result<Vec<Layer>, String> {
    discover_scoped(client, None).await
}
fn scoped_metadata_sql(base: &str, schema_column: &str, table_column: &str, targeted: bool, order: &str) -> String {
    let filter = if targeted { format!(" AND {schema_column}=$1 AND {table_column}=$2") } else { String::new() };
    format!("{base}{filter}{order} LIMIT 100001")
}
async fn discover_scoped(client: &Client, target: Option<(&str, &str)>) -> Result<Vec<Layer>, String> {
    let (schema, table) = target.unwrap_or(("", ""));
    let params: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = if target.is_some() { vec![&schema, &table] } else { vec![] };
    let sql = scoped_metadata_sql("SELECT table_schema,table_name,column_name,data_type,is_nullable,(is_identity='YES' OR is_generated<>'NEVER'),(column_default IS NOT NULL) FROM information_schema.columns WHERE table_schema NOT IN ('pg_catalog','information_schema')", "table_schema", "table_name", target.is_some(), " ORDER BY ordinal_position");
    let rows = client.query(&sql, &params).await.map_err(io_error)?;
    if rows.len() > 100000 { return Err("目录过大，请使用权限限制需要浏览的表".into()); }
    let mut tables: HashMap<(String, String), Vec<Column>> = HashMap::new();
    for r in rows {
        tables
            .entry((r.get(0), r.get(1)))
            .or_default()
            .push(Column {
                name: r.get(2),
                data_type: r.get(3),
                nullable: r.get::<_, String>(4) == "YES",
                generated: r.get(5),
                has_default: r.get(6),
            });
    }
    let sql = scoped_metadata_sql("SELECT tc.table_schema,tc.table_name,kcu.column_name FROM information_schema.table_constraints tc JOIN information_schema.key_column_usage kcu ON tc.constraint_name=kcu.constraint_name AND tc.table_schema=kcu.table_schema AND tc.table_name=kcu.table_name WHERE tc.constraint_type='PRIMARY KEY'", "tc.table_schema", "tc.table_name", target.is_some(), " ORDER BY kcu.ordinal_position");
    let keys = client.query(&sql, &params).await.map_err(io_error)?;
    if keys.len() > 100000 { return Err("主键目录超过浏览上限".into()); }
    let mut keymap: HashMap<(String, String), Vec<String>> = HashMap::new();
    for r in keys {
        keymap
            .entry((r.get(0), r.get(1)))
            .or_default()
            .push(r.get(2));
    }
    let sql = scoped_metadata_sql("SELECT f_table_schema,f_table_name,f_geometry_column,srid FROM geometry_columns WHERE true", "f_table_schema", "f_table_name", target.is_some(), "");
    let geom = client
        .query(&sql, &params)
        .await
        .map_err(|_| "PostGIS geometry_columns 不可读取，请确认扩展和权限".to_string())?;
    if geom.len() > 100000 { return Err("目录过大，请使用权限限制需要浏览的表".into()); }
    let mut out = Vec::new();
    for r in geom {
        let schema: String = r.get(0);
        let table: String = r.get(1);
        out.push(Layer {
            columns: tables
                .get(&(schema.clone(), table.clone()))
                .cloned()
                .unwrap_or_default(),
            key_columns: keymap
                .get(&(schema.clone(), table.clone()))
                .cloned()
                .unwrap_or_default(),
            schema,
            table,
            geometry_column: r.get(2),
            geometry_kind: "geometry".into(),
            srid: r.get(3),
        });
    }
    for ((schema, table), columns) in tables {
        for column in &columns {
            if ["text", "character varying", "character"].contains(&column.data_type.as_str()) {
                out.push(Layer {
                    schema: schema.clone(),
                    table: table.clone(),
                    geometry_column: column.name.clone(),
                    geometry_kind: "wkt".into(),
                    srid: 4326,
                    key_columns: keymap
                        .get(&(schema.clone(), table.clone()))
                        .cloned()
                        .unwrap_or_default(),
                    columns: columns.clone(),
                });
            }
        }
    }
    Ok(out)
}
#[tauri::command]
async fn discover_layers(
    state: State<'_, Backend>,
    connection_id: String,
) -> Result<Vec<Layer>, String> {
    let mut connection = state.databases.acquire(&connection_id).await?;
    discover(connection.as_mut().ok_or("连接已失效")?).await
}
async fn validated(client: &Client, requested: &Layer) -> Result<Layer, String> {
    let mut layer = discover_scoped(client, Some((&requested.schema, &requested.table)))
        .await?
        .into_iter()
        .find(|l| {
            l.schema == requested.schema
                && l.table == requested.table
                && l.geometry_column == requested.geometry_column
                && l.geometry_kind == requested.geometry_kind
        })
        .ok_or("数据源字段已变化或不受支持")?;
    if layer.geometry_kind == "wkt" {
        layer.srid = requested.srid;
    }
    if layer.srid < 0 {
        return Err("需要明确且有效的 SRID".into());
    }
    Ok(layer)
}
fn effective_srid(layer: &Layer) -> i32 { if layer.srid == 0 { 4326 } else { layer.srid } }
fn geometry_expr(layer: &Layer) -> Result<String, String> {
    let col = ident(&layer.geometry_column)?;
    Ok(if layer.geometry_kind == "geometry" {
        if layer.srid == 0 { format!("CASE WHEN ST_SRID({col})=0 THEN ST_SetSRID({col},4326) ELSE {col} END") } else { col }
    } else {
        format!("ST_GeomFromText(NULLIF({col},''),{})", effective_srid(layer))
    })
}
fn record_expr(layer: &Layer) -> Result<String, String> {
    if layer.columns.is_empty() {
        return Ok("'{}'::jsonb".into());
    }
    let keys = layer
        .columns
        .iter()
        .map(|c| format!("'{}'", c.name.replace('\'', "''")))
        .collect::<Vec<_>>()
        .join(",");
    let values = layer
        .columns
        .iter()
        .map(|c| Ok(format!("{}::text", ident(&c.name)?)))
        .collect::<Result<Vec<_>, String>>()?
        .join(",");
    Ok(format!(
        "jsonb_object(ARRAY[{keys}]::text[],ARRAY[{values}]::text[])"
    ))
}
#[tauri::command]
// Tauri IPC 参数保持与前端一致，不能为 lint 改成嵌套请求。
#[allow(clippy::too_many_arguments)]
async fn query_layer(
    state: State<'_, Backend>,
    connection_id: String,
    schema: String,
    table: String,
    geometry_column: String,
    geometry_kind: String,
    srid: Option<i32>,
    limit: i64,
    bbox: Option<Vec<f64>>,
) -> Result<Value, String> {
    if !(1..=100000).contains(&limit) {
        return Err("加载条数必须为1至100000".into());
    }
    let mut connection = state.databases.acquire(&connection_id).await?;
    let client = connection.as_mut().ok_or("连接已失效")?;
    let result = tokio::time::timeout(Duration::from_secs(30), async {
        let layer = validated(
            client,
            &Layer {
                schema,
                table,
                geometry_column,
                geometry_kind,
                srid: srid.unwrap_or(4326),
                key_columns: vec![],
                columns: vec![],
            },
        )
        .await?;
        let count = limit;
        let geom = geometry_expr(&layer)?;
        let bbox = validate_bbox(bbox)?;
        let filter = if bbox.is_some() && layer.geometry_kind == "geometry" {
            if layer.srid == 0 {
                format!(" WHERE ST_Transform(({geom}),4326) && ST_MakeEnvelope($2,$3,$4,$5,4326)")
            } else {
                format!(" WHERE {geom} && ST_Transform(ST_MakeEnvelope($2,$3,$4,$5,4326),{})", layer.srid)
            }
        } else {
            String::new()
        };
        let ordering = order_by(&layer)?;
        let sql = format!(
            "SELECT {}, ST_AsGeoJSON(ST_Transform(({geom}),4326))::jsonb FROM {}{filter}{ordering} LIMIT $1",
            record_expr(&layer)?,
            table_sql(&layer.schema, &layer.table)?
        );
        let take = count + 1;
        let mut params: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = vec![&take];
        if layer.geometry_kind == "geometry" {
            if let Some(b) = &bbox {
                for n in b {
                    params.push(n);
                }
            }
        }
        let rows = client.query_raw(&sql, params.iter().copied()).await
            .map_err(|_| "读取失败，请检查 WKT、SRID 和几何类型")?;
        tokio::pin!(rows);
        let mut features = Vec::new();
        let mut truncated = false;
        let mut bytes = bounded_json_size(&json!({"features":[],"srid":effective_srid(&layer),"truncated":false}), 100 * 1024 * 1024)?;
        while let Some(row) = rows.try_next().await.map_err(|_| "空间数据读取失败")? {
            if features.len() >= count as usize {
                truncated = true;
                break;
            }
            let baseline: Value = row.try_get(0).map_err(|_| "属性数据读取失败")?;
            let mut properties = baseline.as_object().ok_or("属性记录必须为对象")?.clone();
            properties.remove(&layer.geometry_column);
            let key: serde_json::Map<String, Value> = layer.key_columns.iter()
                .map(|k| (k.clone(), baseline[k].clone())).collect();
            let id = if key.is_empty() { features.len().to_string() }
                else { Value::Object(key.clone()).to_string() };
            let geometry: Option<Value> = row.try_get(1).map_err(|_| "几何数据读取失败")?;
            let feature = json!({"id":id,"geometry":geometry,"properties":properties,"dbKey":key,"baseline":baseline});
            append_database_feature(&mut features, feature, &mut bytes)?;
            if features.len() % 256 == 0 { tokio::task::yield_now().await; }
        }
        let mut result = json!({"srid":effective_srid(&layer),"truncated":truncated});
        result["features"] = Value::Array(features);
        Ok(result)
    }).await;
    match result {
        Ok(result) => result,
        Err(_) => {
            connection.take();
            state.databases.remove(&connection_id).await;
            Err("空间加载超时，连接已断开".into())
        }
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Change {
    kind: String,
    #[serde(default)]
    db_key: Value,
    #[serde(default)]
    baseline: Value,
    #[serde(default)]
    geometry: Option<Value>,
    #[serde(default)]
    properties: Value,
    #[serde(default)]
    geometry_changed: Option<bool>,
}
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SchemaChange {
    pub(crate) kind: String,
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) new_name: Option<String>,
}

fn validate_field_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() || name.len() > 63 || name.chars().any(char::is_control) {
        return Err("数据库字段名必须非空、无控制字符且不超过 63 字节".into());
    }
    Ok(())
}
fn schema_change_plan(layer: &Layer, changes: &[SchemaChange], geometry_columns: &[String]) -> Result<(Layer, Vec<String>), String> {
    if changes.len() > 100 { return Err("单次最多 100 个字段操作".into()); }
    let mut result = layer.clone();
    let mut statements = Vec::new();
    let target = table_sql(&layer.schema, &layer.table)?;
    for change in changes {
        validate_field_name(&change.name)?;
        if change.kind != "rename" && change.new_name.is_some() { return Err("仅重命名字段允许 newName".into()); }
        let existing = result.columns.iter().position(|column| column.name == change.name);
        if change.kind != "add" {
            let column = existing.map(|i| &result.columns[i]).ok_or("字段不存在或操作顺序无效")?;
            if result.key_columns.contains(&change.name) || geometry_columns.contains(&change.name) || change.name == result.geometry_column || column.generated {
                return Err("不能删除或重命名主键、几何列或自动生成字段".into());
            }
        }
        let sql = match change.kind.as_str() {
            "add" => {
                if existing.is_some() { return Err("新增字段名已存在".into()); }
                result.columns.push(Column { name: change.name.clone(), data_type: "character varying".into(), nullable: true, generated: false, has_default: false });
                format!("ALTER TABLE {target} ADD COLUMN {} pg_catalog.varchar(255)", ident(&change.name)?)
            }
            "rename" => {
                let new_name = change.new_name.as_deref().ok_or("重命名字段缺少 newName")?;
                validate_field_name(new_name)?;
                if result.columns.iter().any(|column| column.name == new_name) { return Err("重命名目标字段已存在".into()); }
                result.columns[existing.ok_or("字段不存在")?].name = new_name.into();
                format!("ALTER TABLE {target} RENAME COLUMN {} TO {}", ident(&change.name)?, ident(new_name)?)
            }
            "delete" => {
                result.columns.remove(existing.ok_or("字段不存在")?);
                format!("ALTER TABLE {target} DROP COLUMN {} RESTRICT", ident(&change.name)?)
            }
            _ => return Err("未知字段操作".into()),
        };
        statements.push(sql);
    }
    Ok((result, statements))
}
fn mapped_schema_baseline(baseline: &Value, changes: &[SchemaChange]) -> Result<Value, String> {
    if changes.is_empty() { return Ok(baseline.clone()); }
    let mut properties = baseline.as_object().ok_or("记录基线必须为对象")?.clone();
    for change in changes {
        match change.kind.as_str() {
            "add" => { properties.insert(change.name.clone(), Value::Null); }
            "rename" => {
                let value = properties.remove(&change.name).ok_or("记录基线缺少重命名字段")?;
                properties.insert(change.new_name.clone().ok_or("重命名字段缺少 newName")?, value);
            }
            "delete" => { properties.remove(&change.name).ok_or("记录基线缺少删除字段")?; }
            _ => return Err("未知字段操作".into()),
        }
    }
    Ok(Value::Object(properties))
}

async fn guard_drop_dependencies(tx: &tokio_postgres::Transaction<'_>, target: &str, name: &str) -> Result<(), String> {
    let dependent = tx.query_one("SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_attribute a WHERE a.attrelid=$1::text::regclass AND a.attname=$2 AND (EXISTS (SELECT 1 FROM pg_catalog.pg_index i WHERE i.indrelid=a.attrelid AND a.attnum=ANY(i.indkey)) OR EXISTS (SELECT 1 FROM pg_catalog.pg_constraint c WHERE (c.conrelid=a.attrelid AND a.attnum=ANY(c.conkey)) OR (c.confrelid=a.attrelid AND a.attnum=ANY(c.confkey))) OR EXISTS (SELECT 1 FROM pg_catalog.pg_depend d WHERE d.refclassid='pg_catalog.pg_class'::regclass AND d.refobjid=a.attrelid AND d.refobjsubid=a.attnum AND d.deptype='n')))", &[&target, &name]).await.map_err(|_| "字段依赖检查失败，提交已回滚")?;
    if dependent.get::<_,bool>(0) { return Err(format!("字段 {name} 仍有索引、约束或其他依赖，不能删除")); }
    Ok(())
}
async fn guard_schema_triggers(tx: &tokio_postgres::Transaction<'_>, target: &str) -> Result<(), String> {
    let row = tx.query_one("SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_trigger WHERE tgrelid=$1::text::regclass AND NOT tgisinternal)", &[&target]).await.map_err(|_| "触发器依赖检查失败，提交已回滚")?;
    if row.get::<_,bool>(0) { return Err("表存在自定义触发器，不能安全删除或重命名字段".into()); }
    Ok(())
}
fn validate_bbox(bbox: Option<Vec<f64>>) -> Result<Option<Vec<f64>>, String> {
    if let Some(b) = &bbox {
        if b.len() != 4
            || !b.iter().all(|n| n.is_finite())
            || b[0] >= b[2]
            || b[1] >= b[3]
            || b[0] < -180.
            || b[2] > 180.
            || b[1] < -90.
            || b[3] > 90.
        {
            return Err("bbox 需要有效 WGS84 [west,south,east,north] 边界".into());
        }
    }
    Ok(bbox)
}
fn order_by(layer: &Layer) -> Result<String, String> {
    if layer.key_columns.is_empty() {
        Ok(String::new())
    } else {
        Ok(format!(
            " ORDER BY {}",
            layer
                .key_columns
                .iter()
                .map(|k| ident(k))
                .collect::<Result<Vec<_>, _>>()?
                .join(",")
        ))
    }
}
fn key_where(layer: &Layer) -> Result<String, String> {
    if layer.key_columns.is_empty() {
        return Err("没有稳定主键，仅支持只读".into());
    }
    Ok(layer
        .key_columns
        .iter()
        .map(|k| {
            Ok(format!(
                "{}::text IS NOT DISTINCT FROM ($1::jsonb ->> '{}')",
                ident(k)?,
                k.replace('\'', "''")
            ))
        })
        .collect::<Result<Vec<_>, String>>()?
        .join(" AND "))
}
fn baseline_matches(current: &Value, baseline: &Value) -> bool {
    current == baseline
}
fn validate_geometry(geometry: &Option<Value>) -> Result<(), String> {
    fn positions(value: &Value) -> bool {
        match value.as_array() {
            Some(a) if a.first().is_some_and(Value::is_number) => {
                [2, 3].contains(&a.len()) && a.iter().all(|n| n.as_f64().is_some_and(f64::is_finite))
            }
            Some(a) => !a.is_empty() && a.iter().all(positions),
            None => false,
        }
    }
    if let Some(g) = geometry {
        if g.is_null() {
            return Ok(());
        }
        let kind = g.get("type").and_then(Value::as_str).unwrap_or("");
        if ![
            "Point",
            "MultiPoint",
            "LineString",
            "MultiLineString",
            "Polygon",
            "MultiPolygon",
        ]
        .contains(&kind)
            || !g.get("coordinates").is_some_and(positions)
        {
            return Err(
                "仅支持有限二维或XYZ坐标的基础几何；M/ZM、空几何或 GeometryCollection 不可写入".into(),
            );
        }
    }
    Ok(())
}
#[tauri::command]
async fn commit_changes(
    state: State<'_, Backend>,
    connection_id: String,
    layer: Layer,
    changes: Vec<Change>,
    schema_changes: Option<Vec<SchemaChange>>,
) -> Result<Value, String> {
    if changes.len() > 10000 {
        return Err("单次提交最多 10000 条".into());
    }
    let mut connection = state.databases.acquire(&connection_id).await?;
    let client = connection.as_mut().ok_or("连接已失效")?;
    let original_layer = validated(client, &layer).await?;
    let schema_changes = schema_changes.unwrap_or_default();
    let geometry_columns = if schema_changes.is_empty() { vec![] } else { discover_scoped(client, Some((&original_layer.schema, &original_layer.table))).await?.into_iter().filter(|other| other.geometry_kind == "geometry").map(|other| other.geometry_column).collect() };
    let (layer, schema_statements) = schema_change_plan(&original_layer, &schema_changes, &geometry_columns)?;
    let target = table_sql(&layer.schema, &layer.table)?;
    let where_clause = key_where(&layer)?;
    let tx = client.transaction().await.map_err(io_error)?;
    tx.batch_execute("SET LOCAL statement_timeout='30s'; SET LOCAL lock_timeout='5s'")
        .await
        .map_err(io_error)?;
    if !schema_changes.is_empty() {
        tx.batch_execute(&format!("LOCK TABLE {target} IN ACCESS EXCLUSIVE MODE")).await.map_err(|_| "无法锁定字段结构，提交已回滚")?;
        for change in &changes {
            if change.kind == "insert" { continue; }
            if original_layer.key_columns.iter().any(|name| change.db_key.get(name).is_none() || change.db_key[name].is_null()) { return Err("变更缺少有效主键".into()); }
            let sql = format!("SELECT {} FROM {target} WHERE {} FOR UPDATE", record_expr(&original_layer)?, key_where(&original_layer)?);
            let rows = tx.query(&sql, &[&change.db_key]).await.map_err(io_error)?;
            if rows.len() != 1 || !baseline_matches(&rows[0].get::<_,Value>(0), &change.baseline) { return Err("记录已被其他操作修改或删除，字段和数据提交已回滚".into()); }
        }
        for (change, statement) in schema_changes.iter().zip(schema_statements) {
            if change.kind == "rename" || change.kind == "delete" { guard_schema_triggers(&tx, &target).await?; }
            if change.kind == "delete" { guard_drop_dependencies(&tx, &target, &change.name).await?; }
            tx.batch_execute(&statement).await.map_err(|_| "字段结构修改失败，请检查权限或依赖；提交已回滚")?;
        }
    }
    for change in &changes {
        let baseline = if change.kind == "insert" { Value::Null } else { mapped_schema_baseline(&change.baseline, &schema_changes)? };
        let geometry_changed = change.kind == "insert" || change.geometry_changed.unwrap_or(true);
        if change.kind != "delete" && geometry_changed {
            validate_geometry(&change.geometry)?;
            let geometry = change
                .geometry
                .as_ref()
                .filter(|v| !v.is_null())
                .map(Value::to_string);
            let row = tx
                .query_one(
                    "SELECT ST_IsValid(ST_SetSRID(ST_GeomFromGeoJSON($1::text),4326))",
                    &[&geometry],
                )
                .await
                .map_err(|_| "几何解析失败，提交已回滚")?;
            if row.get::<_, Option<bool>>(0) == Some(false) {
                return Err("几何拓扑无效，提交已回滚".into());
            }
        }
        if !["insert", "update", "delete"].contains(&change.kind.as_str()) {
            return Err("未知变更类型".into());
        }
        if change.kind != "insert" {
            if layer
                .key_columns
                .iter()
                .any(|k| change.db_key.get(k).is_none() || change.db_key[k].is_null())
            {
                return Err("变更缺少有效主键".into());
            }
            let sql = format!(
                "SELECT {} FROM {target} WHERE {where_clause} FOR UPDATE",
                record_expr(&layer)?
            );
            let rows = tx.query(&sql, &[&change.db_key]).await.map_err(io_error)?;
            if rows.len() != 1 || !baseline_matches(&rows[0].get::<_, Value>(0), &baseline) {
                return Err("记录已被其他操作修改或删除，提交已回滚".into());
            }
        }
        if change.kind == "delete" {
            tx.execute(
                &format!("DELETE FROM {target} WHERE {where_clause}"),
                &[&change.db_key],
            )
            .await
            .map_err(io_error)?;
            continue;
        }
        let props = change.properties.as_object().ok_or("属性必须为对象")?;
        let mut columns = Vec::new();
        let mut expressions = Vec::new();
        let mut normalized = serde_json::Map::new();
        for (name, value) in props {
            if name == &layer.geometry_column {
                continue;
            }
            let col = layer
                .columns
                .iter()
                .find(|c| &c.name == name)
                .ok_or("属性字段不属于发现的表")?;
            if col.generated {
                if change.kind == "update" && baseline.get(name) != Some(value) {
                    return Err("不能修改自动生成字段".into());
                }
                continue;
            }
            if change.kind == "update" && baseline.get(name) == Some(value) {
                continue;
            }
            if value.is_null() && !col.nullable {
                return Err(format!("字段 {name} 不允许 NULL"));
            }
            if change.kind == "insert" && value.is_null() && col.has_default {
                continue;
            }
            if col.data_type == "USER-DEFINED" {
                return Err("不支持编辑自定义字段类型".into());
            }
            columns.push(ident(name)?);
            expressions.push(format!(
                "(jsonb_populate_record(NULL::{target},$2::jsonb)).{}",
                ident(name)?
            ));
            let normalized_value =
                if ["json", "jsonb"].contains(&col.data_type.as_str()) && !value.is_null() {
                    match value.as_str() {
                        Some(text) => serde_json::from_str(text)
                            .map_err(|_| format!("字段 {name} 需要合法 JSON"))?,
                        None => value.clone(),
                    }
                } else {
                    value.clone()
                };
            normalized.insert(name.clone(), normalized_value);
        }
        if geometry_changed {
            columns.push(ident(&layer.geometry_column)?);
            let geo = if layer.geometry_kind == "geometry" {
                format!(
                    "ST_Transform(ST_SetSRID(ST_GeomFromGeoJSON($3::text),4326),{})",
                    effective_srid(&layer)
                )
            } else {
                format!(
                    "ST_AsText(ST_Transform(ST_SetSRID(ST_GeomFromGeoJSON($3::text),4326),{}))",
                    effective_srid(&layer)
                )
            };
            expressions.push(geo);
        }
        if columns.is_empty() {
            continue;
        }
        let geometry = change
            .geometry
            .as_ref()
            .filter(|v| !v.is_null())
            .map(Value::to_string);
        let properties = Value::Object(normalized);
        let sql = if change.kind == "insert" {
            format!(
                "WITH input AS (SELECT $1::jsonb,$2::jsonb,$3::text) INSERT INTO {target} ({}) SELECT {}",
                columns.join(","),
                expressions.join(",")
            )
        } else {
            format!(
                "WITH input AS (SELECT $1::jsonb,$2::jsonb,$3::text) UPDATE {target} SET {} WHERE {where_clause}",
                columns
                    .iter()
                    .zip(&expressions)
                    .map(|(c, e)| format!("{c}={e}"))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        };
        let affected = tx
            .execute(&sql, &[&change.db_key, &properties, &geometry])
            .await
            .map_err(io_error)?;
        if affected != 1 {
            return Err("提交行数异常，已回滚".into());
        }
    }
    tx.commit().await.map_err(|_| {
        "提交结果待核对：连接在事务完成时异常，请重新读取数据库，不要直接重复提交".to_string()
    })?;
    Ok(json!({"committed":changes.len(),"reloadRequired":true}))
}
#[tauri::command]
async fn export_database(
    state: State<'_, Backend>,
    connection_id: String,
    schema: String,
    table: String,
    features: Value,
    new_table: bool,
) -> Result<Value, String> {
    if !new_table {
        return Err("首版导入只支持创建新表，不覆盖或追加现有表".into());
    }
    let list = features
        .get("features")
        .and_then(Value::as_array)
        .or_else(|| features.as_array())
        .ok_or("需要 GeoJSON FeatureCollection")?;
    if list.len() > 100000 {
        return Err("单次导入最多 100000 条".into());
    }
    let target = table_sql(&schema, &table)?;
    let mut connection = state.databases.acquire(&connection_id).await?;
    let client = connection.as_mut().ok_or("连接已失效")?;
    let tx = client.transaction().await.map_err(io_error)?;
    tx.batch_execute("SET LOCAL statement_timeout='30s'; SET LOCAL lock_timeout='5s'")
        .await
        .map_err(io_error)?;
    fn dimensions(v: &Value, dims: &mut std::collections::BTreeSet<usize>) {
        if let Some(a) = v.as_array() {
            if a.first().is_some_and(Value::is_number) { dims.insert(a.len()); }
            else { for child in a { dimensions(child, dims); } }
        }
    }
    let mut dims = std::collections::BTreeSet::new();
    for f in list { dimensions(&f["geometry"]["coordinates"], &mut dims); }
    if dims.len() > 1 { return Err("新表不支持混合二维与XYZ几何，请分图层导出".into()); }
    let geometry_type = if dims.contains(&3) { "GeometryZ" } else { "Geometry" };
    tx.batch_execute(&format!("CREATE TABLE {target} (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, properties jsonb NOT NULL, geom geometry({geometry_type},4326))")).await.map_err(io_error)?;
    for f in list {
        let props = f.get("properties").cloned().unwrap_or(json!({}));
        let geometry = f
            .get("geometry")
            .filter(|v| !v.is_null())
            .map(Value::to_string);
        validate_geometry(&f.get("geometry").filter(|v| !v.is_null()).cloned())?;
        let row = tx
            .query_one(
                "SELECT ST_IsValid(ST_SetSRID(ST_GeomFromGeoJSON($1::text),4326))",
                &[&geometry],
            )
            .await
            .map_err(|_| "几何解析失败，导入已回滚")?;
        if row.get::<_, Option<bool>>(0) == Some(false) {
            return Err("几何拓扑无效，导入已回滚".into());
        }
        tx.execute(&format!("INSERT INTO {target}(properties,geom) VALUES ($1,ST_SetSRID(ST_GeomFromGeoJSON($2::text),4326))"),&[&props,&geometry]).await.map_err(io_error)?;
    }
    tx.commit()
        .await
        .map_err(|_| "提交结果待核对：请确认目标表是否已创建，不要直接重复导入".to_string())?;
    Ok(json!({"inserted":list.len(),"schema":schema,"table":table}))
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
            let _ = tauri::async_runtime::block_on(mcp.enable());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            locale::set_locale,
            gdb::gdb_open,
            gdb::gdb_read,
            gdb::gdb_cancel,
            processing::gis_run_analysis,
            processing::gis_cancel_analysis,
            gis_mcp::gis_mcp_status,
            gis_mcp::gis_mcp_tool_catalog,
            gis_mcp::gis_mcp_set_enabled,
            gis_mcp::gis_workspace_sync,
            gis_mcp::gis_results_drain,
            gis_mcp::gis_results_ack,
            gis_mcp::gis_mcp_audit,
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
            preferences::load_preferences,
            preferences::save_preferences,
            basemap_preview::fetch_basemap_tile,
            app_info::check_app_update,
            app_update::download_app_update,
            app_update::install_app_update,
            app_info::open_project_link,
            connect_database,
            disconnect_database,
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
            discover_layers,
            query_layer,
            commit_changes,
            export_database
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
                let _ = app.state::<codex_agent::CodexAgent>().shutdown();
                app.state::<gis_mcp::GisMcp>().shutdown();
            }
        });
}
#[cfg(test)]
mod tests {
    use super::{ConnectionRegistry, Duration, bounded_json_size, append_database_feature};
    use std::future::Future;
    #[test]
    fn selected_postgres_metadata_uses_bound_schema_table_without_changing_discovery() {
        let base = "SELECT column_name FROM information_schema.columns WHERE table_schema NOT IN ('pg_catalog','information_schema')";
        let selected = super::scoped_metadata_sql(base, "table_schema", "table_name", true, " ORDER BY ordinal_position");
        assert!(selected.contains("AND table_schema=$1 AND table_name=$2 ORDER BY ordinal_position"));
        assert!(selected.ends_with("LIMIT 100001"));
        let global = super::scoped_metadata_sql(base, "table_schema", "table_name", false, " ORDER BY ordinal_position");
        assert!(!global.contains('$'));
        assert!(global.contains("NOT IN ('pg_catalog','information_schema')"));
        assert!(global.ends_with("ORDER BY ordinal_position LIMIT 100001"));
    }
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
    fn schema_test_layer() -> super::Layer {
        super::Layer { schema: "public".into(), table: "records".into(), geometry_column: "geom".into(), geometry_kind: "geometry".into(), srid: 4326, key_columns: vec!["id".into()], columns: [
            ("id", "bigint", true), ("geom", "USER-DEFINED", false), ("name", "text", false), ("amount", "numeric", false)
        ].into_iter().map(|(name,kind,generated)| super::Column { name:name.into(),data_type:kind.into(),nullable:true,generated,has_default:false }).collect() }
    }
    fn schema_op(kind: &str, name: &str, new_name: Option<&str>) -> super::SchemaChange { super::SchemaChange {kind:kind.into(),name:name.into(),new_name:new_name.map(str::to_string)} }
    #[test]
    fn postgres_schema_changes_quote_names_preserve_type_and_default_varchar() {
        let layer=schema_test_layer();
        let changes=vec![schema_op("add","new\"field",None),schema_op("rename","amount",Some("total")),schema_op("delete","name",None)];
        let (result,sql)=super::schema_change_plan(&layer,&changes,&["geom".into()]).unwrap();
        assert!(sql[0].contains("ADD COLUMN \"new\"\"field\" pg_catalog.varchar(255)"));
        assert_eq!(result.columns.iter().find(|column| column.name=="total").unwrap().data_type,"numeric");
        assert_eq!(result.columns.iter().find(|column| column.name=="new\"field").unwrap().data_type,"character varying");
        assert!(sql[2].ends_with("DROP COLUMN \"name\" RESTRICT"));
        assert!(!sql.iter().any(|statement| statement.contains("CASCADE")));
    }
    #[test]
    fn postgres_schema_protects_keys_all_geometries_generated_and_duplicate_names() {
        let mut layer=schema_test_layer();
        layer.columns.push(super::Column{name:"other_geom".into(),data_type:"USER-DEFINED".into(),nullable:true,generated:false,has_default:false});
        layer.columns.push(super::Column{name:"computed".into(),data_type:"text".into(),nullable:true,generated:true,has_default:false});
        for name in ["id","geom","other_geom","computed"] { for kind in ["rename","delete"] {
            assert!(super::schema_change_plan(&layer,&[schema_op(kind,name,if kind=="rename"{Some("changed")}else{None})],&["geom".into(),"other_geom".into()]).is_err());
        }}
        for op in [schema_op("add","name",None),schema_op("rename","name",Some("amount")),schema_op("rename","missing",Some("new")),schema_op("add","bad\nname",None),schema_op("delete","name",Some("illegal")),schema_op("rename","name",None)] { assert!(super::schema_change_plan(&layer,&[op],&[]).is_err()); }
        assert!(super::schema_change_plan(&layer,&[schema_op("add",&"字".repeat(22),None)],&[]).is_err());
    }
    #[test]
    fn postgres_schema_baseline_maps_exactly_without_mutating_source() {
        let original=serde_json::json!({"id":"9007199254740993","geom":"original-geometry","name":"kept","amount":"123.456"});
        let changes=vec![schema_op("add","extra",None),schema_op("rename","amount",Some("total")),schema_op("delete","name",None)];
        assert_eq!(super::mapped_schema_baseline(&original,&changes).unwrap(),serde_json::json!({"id":"9007199254740993","geom":"original-geometry","extra":null,"total":"123.456"}));
        assert_eq!(original["amount"],"123.456");
        assert!(super::mapped_schema_baseline(&original,&[schema_op("delete","missing",None)]).is_err());
        assert!(super::mapped_schema_baseline(&serde_json::Value::Null,&changes).is_err());
    }
    #[test]
    fn postgres_schema_supports_staged_operation_sequences_and_rejects_unknown_payloads() {
        let changes=vec![schema_op("add","new",None),schema_op("rename","new",Some("renamed")),schema_op("delete","renamed",None)];
        let (result,_)=super::schema_change_plan(&schema_test_layer(),&changes,&[]).unwrap();
        assert_eq!(result.columns.len(),4);
        assert_eq!(super::mapped_schema_baseline(&serde_json::json!({"id":"1"}),&changes).unwrap(),serde_json::json!({"id":"1"}));
        assert!(serde_json::from_value::<super::SchemaChange>(serde_json::json!({"kind":"add","name":"field","sql":"arbitrary"})).is_err());
        assert!(super::schema_change_plan(&schema_test_layer(),&vec![schema_op("add","field",None);101],&[]).is_err());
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
    fn changes_accept_kind_specific_payloads() {
        let insert: Change = serde_json::from_value(
            json!({"kind":"insert","geometry":null,"properties":{"name":"new"}}),
        )
        .unwrap();
        assert!(insert.db_key.is_null());
        let delete: Change = serde_json::from_value(
            json!({"kind":"delete","dbKey":{"id":"1"},"baseline":{"id":"1"}}),
        )
        .unwrap();
        assert!(delete.properties.is_null());
        assert!(delete.geometry.is_none());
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
    fn bbox_validates_range_and_order() {
        assert!(validate_bbox(Some(vec![-180., -90., 180., 90.])).is_ok());
        assert!(validate_bbox(Some(vec![5., 1., 2., 4.])).is_err());
        assert!(validate_bbox(Some(vec![1., 2., f64::NAN, 4.])).is_err());
        assert!(validate_bbox(Some(vec![1., 2., 181., 4.])).is_err());
    }
    #[test]
    fn geometry_rejects_extra_dimensions() {
        assert!(validate_geometry(&Some(json!({"type":"Point","coordinates":[1,2]}))).is_ok());
        assert!(validate_geometry(&Some(json!({"type":"Point","coordinates":[1,2,3]}))).is_ok());
        assert!(validate_geometry(&Some(json!({"type":"Point","coordinates":[1,2,3,4]}))).is_err());
        assert!(
            validate_geometry(&Some(json!({"type":"GeometryCollection","geometries":[]}))).is_err()
        );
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
    fn baseline_detects_conflicts() {
        assert!(baseline_matches(&json!({"id":"1"}), &json!({"id":"1"})));
        assert!(!baseline_matches(
            &json!({"id":"1","x":"2"}),
            &json!({"id":"1","x":"3"})
        ));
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
    fn missing_key_is_readonly() {
        let layer = Layer {
            schema: "s".into(),
            table: "t".into(),
            geometry_column: "g".into(),
            geometry_kind: "geometry".into(),
            srid: 4326,
            key_columns: vec![],
            columns: vec![],
        };
        assert!(key_where(&layer).is_err());
    }
    #[test]
    fn unspecified_geometry_and_wkt_use_4326_without_relabeling_known_srid() {
        let mut layer = Layer {
            schema: "s".into(), table: "t".into(), geometry_column: "g".into(),
            geometry_kind: "geometry".into(), srid: 0, key_columns: vec![], columns: vec![],
        };
        assert_eq!(effective_srid(&layer), 4326);
        assert_eq!(geometry_expr(&layer).unwrap(), "CASE WHEN ST_SRID(\"g\")=0 THEN ST_SetSRID(\"g\",4326) ELSE \"g\" END");
        for srid in [4326, 4490, 3857] {
            layer.srid = srid;
            assert_eq!(effective_srid(&layer), srid);
            assert_eq!(geometry_expr(&layer).unwrap(), "\"g\"");
            layer.geometry_kind = "wkt".into();
            assert_eq!(geometry_expr(&layer).unwrap(), format!("ST_GeomFromText(NULLIF(\"g\",''),{srid})"));
            layer.geometry_kind = "geometry".into();
        }
    }
}
