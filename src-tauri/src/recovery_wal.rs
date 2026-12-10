//! 追加式增量恢复日志（NDJSON WAL），位于与 `recovery.json` 相同的应用本地数据目录。
//!
//! 每次小幅编辑仅追加约百字节的 NDJSON 记录，避免频繁重序列化几十 MB 的全量快照；
//! 当单条超过 512 KiB 或日志累计超过 8 MiB 时返回 `Ok(false)` 通知前端触发全量压缩，
//! 并在 `recovery.json` 原子发布后由宿主自动清空过期 WAL。

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};
use tauri::Manager;

pub const MAX_WAL_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_WAL_ENTRY_BYTES: usize = 512 * 1024;
const WAL_FILENAME: &str = "recovery.wal";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WalEntry {
    pub rev: u64,
    pub ts: u64,
    pub op: Value,
}

fn wal_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub(crate) fn append_at_dir(dir: &Path, rev: u64, op: Value) -> Result<bool, String> {
    let entry = WalEntry {
        rev,
        ts: now_epoch_ms(),
        op,
    };
    let mut line = serde_json::to_vec(&entry).map_err(crate::io_error)?;
    line.push(b'\n');
    if line.len() > MAX_WAL_ENTRY_BYTES {
        return Ok(false);
    }

    let _guard = wal_lock();
    fs::create_dir_all(dir).map_err(crate::io_error)?;
    let path = dir.join(WAL_FILENAME);
    let existing_len = match fs::metadata(&path) {
        Ok(meta) => meta.len(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => 0,
        Err(err) => return Err(crate::io_error(err)),
    };
    if existing_len.saturating_add(line.len() as u64) > MAX_WAL_BYTES {
        return Ok(false);
    }

    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(crate::io_error)?;
    file.write_all(&line).map_err(crate::io_error)?;
    file.flush().map_err(crate::io_error)?;
    Ok(true)
}

pub(crate) fn read_at_dir(dir: &Path) -> Result<Vec<WalEntry>, String> {
    let _guard = wal_lock();
    let path = dir.join(WAL_FILENAME);
    let file = match fs::File::open(&path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(crate::io_error(err)),
    };
    let max_read = MAX_WAL_BYTES.saturating_add(MAX_WAL_ENTRY_BYTES as u64);
    let mut reader = BufReader::new(file.take(max_read));
    let mut entries = Vec::new();
    let mut raw = Vec::new();
    loop {
        raw.clear();
        let bytes_read = reader.read_until(b'\n', &mut raw).map_err(crate::io_error)?;
        if bytes_read == 0 {
            break;
        }
        let Ok(text) = std::str::from_utf8(&raw) else {
            continue;
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(entry) = serde_json::from_str::<WalEntry>(trimmed) {
            entries.push(entry);
        }
    }
    Ok(entries)
}

pub(crate) fn clear_at_dir(dir: &Path) -> Result<(), String> {
    let _guard = wal_lock();
    let path = dir.join(WAL_FILENAME);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(crate::io_error(err)),
    }
}

#[tauri::command]
pub async fn recovery_wal_append(
    app: tauri::AppHandle,
    rev: u64,
    op: Value,
) -> Result<bool, String> {
    let dir = app
        .path()
        .app_local_data_dir()
        .map_err(crate::io_error)?;
    tauri::async_runtime::spawn_blocking(move || append_at_dir(&dir, rev, op))
        .await
        .map_err(|_| "恢复数据保存失败".to_string())?
}

#[tauri::command]
pub async fn recovery_wal_read(app: tauri::AppHandle) -> Result<Vec<WalEntry>, String> {
    let dir = app
        .path()
        .app_local_data_dir()
        .map_err(crate::io_error)?;
    tauri::async_runtime::spawn_blocking(move || read_at_dir(&dir))
        .await
        .map_err(|_| "恢复数据读取失败".to_string())?
}

#[tauri::command]
pub async fn recovery_wal_clear(app: tauri::AppHandle) -> Result<(), String> {
    let dir = app
        .path()
        .app_local_data_dir()
        .map_err(crate::io_error)?;
    tauri::async_runtime::spawn_blocking(move || clear_at_dir(&dir))
        .await
        .map_err(|_| "恢复数据保存失败".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn wal_append_read_and_clear_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_at_dir(dir.path()).unwrap().is_empty());

        assert!(append_at_dir(
            dir.path(),
            1,
            json!({"kind": "rename", "layerId": "l1", "displayName": "新名称"})
        )
        .unwrap());
        assert!(append_at_dir(
            dir.path(),
            2,
            json!({"kind": "deleteFeatures", "layerId": "l1", "featureIds": ["f1"]})
        )
        .unwrap());

        let entries = read_at_dir(dir.path()).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].rev, 1);
        assert!(entries[0].ts > 0);
        assert_eq!(entries[0].op["displayName"], "新名称");
        assert_eq!(entries[1].rev, 2);
        assert_eq!(entries[1].op["featureIds"], json!(["f1"]));

        clear_at_dir(dir.path()).unwrap();
        assert!(read_at_dir(dir.path()).unwrap().is_empty());
        // Clearing an already-absent WAL is idempotent.
        clear_at_dir(dir.path()).unwrap();
    }

    #[test]
    fn wal_read_ignores_torn_trailing_line_and_invalid_utf8() {
        let dir = tempfile::tempdir().unwrap();
        assert!(append_at_dir(dir.path(), 10, json!({"kind": "rename", "layerId": "a", "displayName": "A"})).unwrap());
        assert!(append_at_dir(dir.path(), 11, json!({"kind": "rename", "layerId": "a", "displayName": "B"})).unwrap());

        // Simulate crash mid-write leaving truncated JSON + broken UTF-8 bytes at tail.
        let mut file = OpenOptions::new()
            .append(true)
            .open(dir.path().join(WAL_FILENAME))
            .unwrap();
        file.write_all(b"{\"rev\":12,\"ts\":123,\"op\":{\"kind\":\"ren").unwrap();
        file.write_all(&[0xFF, 0xFE]).unwrap();
        file.flush().unwrap();

        let entries = read_at_dir(dir.path()).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].rev, 10);
        assert_eq!(entries[1].rev, 11);
    }

    #[test]
    fn wal_signals_compaction_when_entry_or_total_exceeds_limits() {
        let dir = tempfile::tempdir().unwrap();

        // Single entry > 512 KiB triggers compaction signal without writing.
        let oversized_op = json!({"payload": "x".repeat(MAX_WAL_ENTRY_BYTES)});
        assert!(!append_at_dir(dir.path(), 1, oversized_op).unwrap());
        assert!(read_at_dir(dir.path()).unwrap().is_empty());

        // Pre-fill file close to 8 MiB limit; next append must return Ok(false) without mutating file.
        let path = dir.path().join(WAL_FILENAME);
        let padding_len = MAX_WAL_BYTES - 16;
        fs::File::create(&path).unwrap().set_len(padding_len).unwrap();
        assert!(!append_at_dir(dir.path(), 2, json!({"kind": "rename", "layerId": "a", "displayName": "Overflow"})).unwrap());
        assert_eq!(fs::metadata(&path).unwrap().len(), padding_len);
    }
}
