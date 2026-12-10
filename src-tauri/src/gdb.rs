//! GDB sources are registered read-only. GDAL runs in a bounded, cancellable child process.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{atomic::{AtomicBool, Ordering}, Arc, Mutex},
    time::{Duration, Instant, UNIX_EPOCH},
};
use tauri::{Manager, State};
pub(crate) use crate::gdb_contract::{source_path, validate_read};

const MAX_OUTPUT: usize = 100 * 1024 * 1024;
const MAX_FILES: usize = 10_000;
const MAX_SOURCES: usize = 64;
pub(crate) const BIN1_MAX_CRS_BYTES: usize = 64 * 1024;
pub(crate) const BIN1_MAX_COORDS: usize = 2_000_000;

#[derive(Clone)]
struct Source { path: PathBuf, fingerprint: String }
#[derive(Clone)]
struct Job {
    id: String,
    cancelled: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
}
#[derive(Clone, Default)]
pub struct GdbState {
    sources: Arc<Mutex<HashMap<String, Source>>>,
    active: Arc<Mutex<Option<Job>>>,
}
impl GdbState {
    fn begin(&self, id: &str) -> Result<Job, String> {
        if id.is_empty() || id.len() > 128 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return Err("GDB_REQUEST_INVALID: invalid request identifier".into());
        }
        let mut active = self.active.lock().map_err(|_| "GDB_STATE_UNAVAILABLE")?;
        if active.is_some() { return Err("GDB_BUSY: another GDB operation is running".into()); }
        let job = Job { id: id.into(), cancelled: Arc::new(AtomicBool::new(false)), child: Arc::new(Mutex::new(None)) };
        *active = Some(job.clone());
        Ok(job)
    }
    fn finish(&self, id: &str) {
        if let Ok(mut active) = self.active.lock() {
            if active.as_ref().is_some_and(|j| j.id == id) { *active = None; }
        }
    }
    pub fn shutdown(&self) {
        if let Ok(active) = self.active.lock() {
            if let Some(job) = active.as_ref() { stop_job(job); }
        }
    }
}
fn stop_job(job: &Job) {
    job.cancelled.store(true, Ordering::SeqCst);
    if let Ok(mut child) = job.child.lock() {
        if let Some(child) = child.as_mut() { let _ = child.kill(); let _ = child.wait(); }
    }
}
fn cancelled(job: &Job) -> Result<(), String> {
    if job.cancelled.load(Ordering::SeqCst) { Err("GDB_CANCELLED: operation cancelled".into()) } else { Ok(()) }
}

/// Metadata fingerprint: detects normal external edits, not same-size/time deliberate tampering.
#[cfg(test)]
fn fingerprint(path: &Path) -> Result<String, String> {
    fingerprint_checked(path, None)
}
fn fingerprint_checked(path: &Path, cancellation: Option<&AtomicBool>) -> Result<String, String> {
    fn walk(root: &Path, path: &Path, entries: &mut Vec<(String, u64, u128)>, visited: &mut usize, depth: usize, cancellation: Option<&AtomicBool>) -> Result<(), String> {
        if cancellation.is_some_and(|c| c.load(Ordering::SeqCst)) { return Err("GDB_CANCELLED: operation cancelled".into()); }
        *visited += 1;
        if *visited > MAX_FILES { return Err("GDB_SOURCE_LIMIT: too many source files or directories".into()); }
        if depth > 16 { return Err("GDB_SOURCE_LIMIT: source directory is too deep".into()); }
        let metadata = fs::symlink_metadata(path).map_err(|_| "GDB_SOURCE_MISSING: cannot inspect source")?;
        if metadata.file_type().is_symlink() { return Err("GDB_SOURCE_INVALID: source contains a symbolic link".into()); }
        if metadata.is_dir() {
            for entry in fs::read_dir(path).map_err(|_| "GDB_SOURCE_MISSING: cannot inspect source directory")? {
                let entry = entry.map_err(|_| "GDB_SOURCE_MISSING: cannot inspect source directory")?;
                if entry.file_name().to_string_lossy().to_lowercase().ends_with(".lock") {
                    *visited += 1;
                    if *visited > MAX_FILES { return Err("GDB_SOURCE_LIMIT: too many source files or directories".into()); }
                    continue;
                }
                if entries.len() >= MAX_FILES { return Err("GDB_SOURCE_LIMIT: too many source files".into()); }
                walk(root, &entry.path(), entries, visited, depth + 1, cancellation)?;
            }
        } else if metadata.is_file() {
            let name = path.strip_prefix(root).unwrap_or(path).to_string_lossy().replace('\\', "/");
            let stamp = metadata.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|t| t.as_nanos()).unwrap_or(0);
            entries.push((name, metadata.len(), stamp));
        } else { return Err("GDB_SOURCE_INVALID: unsupported source file type".into()); }
        Ok(())
    }
    let mut entries = Vec::new();
    walk(path, path, &mut entries, &mut 0, 0, cancellation)?;
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hash = Sha256::new();
    for (name, len, stamp) in entries {
        hash.update(name.as_bytes()); hash.update([0]); hash.update(len.to_le_bytes()); hash.update(stamp.to_le_bytes());
    }
    Ok(format!("{:x}", hash.finalize()))
}

pub(crate) fn runtime_root(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let packaged = app.path().resource_dir().map_err(|_| "GDB_RUNTIME_MISSING: cannot locate application resources")?.join("gdal");
    if packaged.join("native").is_dir() && packaged.join("proj/proj.db").is_file() { return Ok(packaged); }
    if let Ok(env_root) = std::env::var("ZGIS_GDAL_ROOT") {
        let candidate = PathBuf::from(env_root);
        if candidate.join("native").is_dir() && candidate.join("proj/proj.db").is_file() { return Ok(candidate); }
    }
    #[cfg(any(debug_assertions, test))]
    {
        let development = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/gdal");
        if development.join("native").is_dir() && development.join("proj/proj.db").is_file() { return Ok(development); }
    }
    Err("GDB_RUNTIME_MISSING: bundled GDAL runtime is unavailable; repair the application installation".into())
}

fn run_worker(root: &Path, request: &Value, job: &Job, timeout: Duration) -> Result<Value, String> {
    cancelled(job)?;
    let executable = std::env::current_exe().map_err(|_| "GDB_WORKER_FAILED: cannot locate application executable")?;
    let mut command = Command::new(executable);
    command.args(["--gdb-worker"]).arg(root).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Ok(existing) = std::env::var("PATH") {
        let mut paths = vec![root.join("native")]; paths.extend(std::env::split_paths(&existing));
        if let Ok(value) = std::env::join_paths(paths) { command.env("PATH", value); }
    }
    command.env("PROJ_NETWORK", "OFF").env("GDAL_DRIVER_PATH", "disable");
    #[cfg(windows)]
    { use std::os::windows::process::CommandExt; command.creation_flags(0x08000000); }
    let mut child = command.spawn().map_err(|_| "GDB_WORKER_FAILED: cannot start read-only GDAL worker")?;
    let mut input = child.stdin.take().ok_or("GDB_WORKER_FAILED: missing input pipe")?;
    let stdout = child.stdout.take().ok_or("GDB_WORKER_FAILED: missing output pipe")?;
    let stderr = child.stderr.take().ok_or("GDB_WORKER_FAILED: missing error pipe")?;
    *job.child.lock().map_err(|_| "GDB_STATE_UNAVAILABLE")? = Some(child);
    let write_result = serde_json::to_writer(&mut input, request).and_then(|_| input.flush().map_err(serde_json::Error::io));
    drop(input);
    if write_result.is_err() { stop_job(job); return Err("GDB_WORKER_FAILED: cannot send read request".into()); }
    let overflow = Arc::new(AtomicBool::new(false));
    let output_overflow = overflow.clone();
    let output_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut source = stdout;
        let mut chunk = [0_u8; 65536];
        loop {
            let count = source.read(&mut chunk).map_err(|_| "GDB_WORKER_FAILED: cannot read worker output")?;
            if count == 0 { break; }
            if bytes.len() + count > MAX_OUTPUT { output_overflow.store(true, Ordering::SeqCst); return Err("GDB_OUTPUT_LIMIT: result exceeds 100 MiB"); }
            bytes.extend_from_slice(&chunk[..count]);
        }
        Ok::<_, &str>(bytes)
    });
    let error_reader = std::thread::spawn(move || {
        let mut source = stderr; let mut chunk = [0_u8; 4096]; let mut total = 0usize;
        loop {
            match source.read(&mut chunk) { Ok(0) | Err(_) => break, Ok(n) => { total += n; if total > 65536 { break; } } }
        }
    });
    let started = Instant::now();
    let status = loop {
        if job.cancelled.load(Ordering::SeqCst) { stop_job(job); break Err("GDB_CANCELLED: operation cancelled".to_string()); }
        if overflow.load(Ordering::SeqCst) { stop_job(job); break Err("GDB_OUTPUT_LIMIT: result exceeds 100 MiB".to_string()); }
        if started.elapsed() >= timeout { stop_job(job); break Err("GDB_TIMEOUT: operation exceeded its time budget; reduce the selected range or fields".to_string()); }
        let result = job.child.lock().map_err(|_| "GDB_STATE_UNAVAILABLE")?.as_mut().ok_or("GDB_WORKER_FAILED: worker process unavailable")?.try_wait();
        match result { Ok(Some(exit)) => break Ok(exit), Ok(None) => std::thread::sleep(Duration::from_millis(20)), Err(_) => { stop_job(job); break Err("GDB_WORKER_FAILED: cannot inspect worker process".into()); } }
    };
    let output = output_reader.join().map_err(|_| "GDB_WORKER_FAILED: output reader failed")?;
    let _ = error_reader.join();
    if let Ok(mut child) = job.child.lock() { if let Some(mut child) = child.take() { let _ = child.wait(); } }
    let exit = status?;
    let bytes = output?;
    let mut envelope: Value = serde_json::from_slice(&bytes).map_err(|_| "GDB_WORKER_FAILED: invalid worker response")?;
    if envelope["ok"] != true {
        return Err(envelope["error"].as_str().unwrap_or("GDB_WORKER_FAILED: GDAL could not read source").to_string());
    }
    if !exit.success() { return Err("GDB_WORKER_FAILED: read-only GDAL worker exited unsuccessfully".into()); }
    cancelled(job)?;
    Ok(envelope["result"].take())
}

#[tauri::command]
pub async fn gdb_open(app: tauri::AppHandle, state: State<'_, GdbState>, request_id: String, zipped: bool) -> Result<Option<Value>, String> {
    let state = state.inner().clone();
    let job = state.begin(&request_id)?;
    let copy = state.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let result = (|| {
            let selected = if zipped {
                rfd::FileDialog::new().set_title(crate::locale::text("打开 GDB ZIP", "Open GDB ZIP")).add_filter("GDB ZIP", &["zip"]).pick_file()
            } else {
                rfd::FileDialog::new().set_title(crate::locale::text("打开 GDB 文件夹", "Open GDB folder")).pick_folder()
            };
            cancelled(&job)?;
            let Some(selected) = selected else { return Ok(None); };
            let path = source_path(&selected)?;
            let before = fingerprint_checked(&path, Some(&job.cancelled))?;
            let mut catalog = run_worker(&runtime_root(&app)?, &json!({"operation":"catalog", "path":path}), &job, Duration::from_secs(45))?;
            if fingerprint_checked(&path, Some(&job.cancelled))? != before { return Err("GDB_SOURCE_CHANGED: source changed during discovery; reopen it".into()); }
            cancelled(&job)?;
            let id = uuid::Uuid::new_v4().to_string();
            let mut sources = copy.sources.lock().map_err(|_| "GDB_STATE_UNAVAILABLE")?;
            if sources.len() >= MAX_SOURCES { return Err("GDB_SOURCE_LIMIT: too many registered GDB sources; restart the application".into()); }
            sources.insert(id.clone(), Source { path: path.clone(), fingerprint: before.clone() });
            catalog["sourceId"] = json!(id);
            catalog["path"] = json!(path);
            catalog["fingerprint"] = json!(before);
            Ok(Some(catalog))
        })();
        copy.finish(&job.id);
        result
    }).await;
    state.finish(&request_id);
    result.map_err(|_| "GDB_WORKER_FAILED: read task failed".to_string())?
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn gdb_read(app: tauri::AppHandle, state: State<'_, GdbState>, request_id: String, source_id: String, layer_name: String, limit: u32, fields: Option<Vec<String>>, bounds: Option<[f64; 4]>, allow_approximate_datum: Option<bool>) -> Result<Value, String> {
    validate_read(limit, fields.as_deref(), bounds)?;
    let state = state.inner().clone();
    let source = state.sources.lock().map_err(|_| "GDB_STATE_UNAVAILABLE")?.get(&source_id).cloned().ok_or("GDB_SOURCE_EXPIRED: reopen the GDB source")?;
    let job = state.begin(&request_id)?;
    let copy = state.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let result = (|| {
            if fingerprint_checked(&source.path, Some(&job.cancelled))? != source.fingerprint { return Err("GDB_SOURCE_CHANGED: source changed since discovery; reopen it".into()); }
            let request = json!({"operation":"read", "path":source.path, "layerName":layer_name, "limit":limit, "fields":fields, "bounds":bounds, "allowApproximateDatum":allow_approximate_datum.unwrap_or(false)});
            let mut result = run_worker(&runtime_root(&app)?, &request, &job, Duration::from_secs(120))?;
            if fingerprint_checked(&source.path, Some(&job.cancelled))? != source.fingerprint { return Err("GDB_SOURCE_CHANGED: source changed during reading; reopen it".into()); }
            cancelled(&job)?;
            result["sourceFingerprint"] = json!(source.fingerprint);
            Ok(result)
        })();
        copy.finish(&job.id);
        result
    }).await;
    state.finish(&request_id);
    result.map_err(|_| "GDB_WORKER_FAILED: read task failed".to_string())?
}

#[tauri::command]
pub fn gdb_cancel(state: State<'_, GdbState>, request_id: String) -> Result<(), String> {
    let active = state.active.lock().map_err(|_| "GDB_STATE_UNAVAILABLE")?;
    if let Some(job) = active.as_ref().filter(|job| job.id == request_id) { stop_job(job); }
    Ok(())
}

fn read_bounded_line<R: BufRead>(reader: &mut R, max_bytes: usize) -> Result<Option<Vec<u8>>, String> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf().map_err(|_| "GDB_REQUEST_INVALID: cannot read worker stdin")?;
        if available.is_empty() {
            return Ok(if buf.is_empty() { None } else { Some(buf) });
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if buf.len().saturating_add(pos) > max_bytes {
                reader.consume(pos + 1);
                return Err("GDB_REQUEST_INVALID: request exceeds 100 MiB".into());
            }
            buf.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            if buf.last() == Some(&b'\r') { buf.pop(); }
            return Ok(Some(buf));
        }
        let len = available.len();
        if buf.len().saturating_add(len) > max_bytes {
            // Drain until newline or EOF before returning error
            reader.consume(len);
            loop {
                let rem = reader.fill_buf().map_err(|_| "GDB_REQUEST_INVALID: cannot read worker stdin")?;
                if rem.is_empty() { break; }
                if let Some(pos) = rem.iter().position(|&b| b == b'\n') {
                    reader.consume(pos + 1);
                    break;
                }
                let n = rem.len();
                reader.consume(n);
            }
            return Err("GDB_REQUEST_INVALID: request exceeds 100 MiB".into());
        }
        buf.extend_from_slice(available);
        reader.consume(len);
    }
}

fn build_gdal_service_envelope(req_id: Option<u64>, result: Result<Value, String>) -> Value {
    let mut envelope = match result {
        Ok(value) => json!({"ok": true, "result": value}),
        Err(error) => json!({"ok": false, "error": error}),
    };
    if let Some(id) = req_id {
        envelope["reqId"] = json!(id);
    }
    envelope
}

fn parse_bin1_header(line: &[u8]) -> Result<(u64, usize, usize, usize), (u64, String)> {
    let header = std::str::from_utf8(line)
        .map_err(|_| (0u64, "GDAL_PROTOCOL_INVALID: BIN1 header must be valid UTF-8".to_string()))?;
    let mut parts = header.split(' ');
    let magic = parts.next().unwrap_or("");
    let req_id_str = parts.next().ok_or_else(|| {
        (0u64, "GDAL_PROTOCOL_INVALID: malformed BIN1 header".to_string())
    })?;
    let req_id = req_id_str.parse::<u64>().map_err(|_| {
        (0u64, "GDAL_PROTOCOL_INVALID: invalid BIN1 req_id".to_string())
    })?;
    let from_len_str = parts.next().ok_or_else(|| {
        (req_id, "GDAL_PROTOCOL_INVALID: malformed BIN1 header".to_string())
    })?;
    let to_len_str = parts.next().ok_or_else(|| {
        (req_id, "GDAL_PROTOCOL_INVALID: malformed BIN1 header".to_string())
    })?;
    let count_str = parts.next().ok_or_else(|| {
        (req_id, "GDAL_PROTOCOL_INVALID: malformed BIN1 header".to_string())
    })?;
    if magic != "BIN1" || parts.next().is_some() {
        return Err((req_id, "GDAL_PROTOCOL_INVALID: malformed BIN1 header".to_string()));
    }
    let from_len = from_len_str.parse::<usize>().map_err(|_| {
        (req_id, "GDAL_PROTOCOL_INVALID: invalid BIN1 from_len".to_string())
    })?;
    let to_len = to_len_str.parse::<usize>().map_err(|_| {
        (req_id, "GDAL_PROTOCOL_INVALID: invalid BIN1 to_len".to_string())
    })?;
    let count = count_str.parse::<usize>().map_err(|_| {
        (req_id, "GDAL_PROTOCOL_INVALID: invalid BIN1 count".to_string())
    })?;
    if from_len > BIN1_MAX_CRS_BYTES || to_len > BIN1_MAX_CRS_BYTES {
        return Err((req_id, "CRS_INVALID: CRS definition exceeds 64 KiB".to_string()));
    }
    if count > BIN1_MAX_COORDS {
        return Err((req_id, "CRS_COORD_LIMIT: coordinate count exceeds 2000000".to_string()));
    }
    Ok((req_id, from_len, to_len, count))
}

fn read_f64_vec_le<R: Read>(reader: &mut R, count: usize) -> std::io::Result<Vec<f64>> {
    let mut values = Vec::with_capacity(count);
    let mut buf = [0u8; 8192];
    let mut remaining = count;
    while remaining > 0 {
        let batch = remaining.min(1024);
        let byte_len = batch * 8;
        reader.read_exact(&mut buf[..byte_len])?;
        for chunk in buf[..byte_len].chunks_exact(8) {
            values.push(f64::from_le_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3],
                chunk[4], chunk[5], chunk[6], chunk[7],
            ]));
        }
        remaining -= batch;
    }
    Ok(values)
}

fn write_f64_slice_le<W: Write>(writer: &mut W, values: &[f64]) -> std::io::Result<()> {
    let mut buf = [0u8; 8192];
    for chunk in values.chunks(1024) {
        for (i, &v) in chunk.iter().enumerate() {
            buf[i * 8..(i + 1) * 8].copy_from_slice(&v.to_le_bytes());
        }
        writer.write_all(&buf[..chunk.len() * 8])?;
    }
    Ok(())
}

fn write_bin1_ok<W: Write>(writer: &mut W, req_id: u64, xs: &[f64], ys: &[f64]) -> std::io::Result<()> {
    writeln!(writer, "BIN1 {req_id} OK {}", xs.len())?;
    write_f64_slice_le(writer, xs)?;
    write_f64_slice_le(writer, ys)?;
    writer.flush()
}

fn write_bin1_err<W: Write>(writer: &mut W, req_id: u64, message: &str) -> std::io::Result<()> {
    let msg_bytes = message.as_bytes();
    writeln!(writer, "BIN1 {req_id} ERR {}", msg_bytes.len())?;
    writer.write_all(msg_bytes)?;
    writer.flush()
}

pub(crate) fn serve_gdal_stream<R: BufRead, W: Write>(root: &Path, reader: &mut R, writer: &mut W) -> i32 {
    loop {
        let line = match read_bounded_line(reader, MAX_OUTPUT) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return 0,
            Err(error) => {
                let envelope = build_gdal_service_envelope(None, Err(error));
                if serde_json::to_writer(&mut *writer, &envelope).is_err()
                    || writer.write_all(b"\n").is_err()
                    || writer.flush().is_err()
                {
                    return 1;
                }
                continue;
            }
        };
        if line.iter().all(|b| b.is_ascii_whitespace()) {
            continue;
        }
        if line.starts_with(b"BIN1 ") || line == b"BIN1" {
            let (req_id, from_len, to_len, count) = match parse_bin1_header(&line) {
                Ok(parsed) => parsed,
                Err((req_id, msg)) => {
                    let _ = write_bin1_err(writer, req_id, &msg);
                    return 1;
                }
            };
            let mut from_bytes = vec![0u8; from_len];
            let mut to_bytes = vec![0u8; to_len];
            if reader.read_exact(&mut from_bytes).is_err() || reader.read_exact(&mut to_bytes).is_err() {
                return 1;
            }
            let (mut xs, mut ys) = match (read_f64_vec_le(reader, count), read_f64_vec_le(reader, count)) {
                (Ok(xs), Ok(ys)) => (xs, ys),
                _ => return 1,
            };
            let result = match (String::from_utf8(from_bytes), String::from_utf8(to_bytes)) {
                (Ok(from_crs), Ok(to_crs)) => {
                    crate::gdb_native::crs_transform_xy_slice(root, &from_crs, &to_crs, &mut xs, &mut ys)
                }
                _ => Err("CRS_INVALID: CRS definition must be valid UTF-8".into()),
            };
            let write_res = match result {
                Ok(()) => write_bin1_ok(writer, req_id, &xs, &ys),
                Err(msg) => write_bin1_err(writer, req_id, &msg),
            };
            if write_res.is_err() {
                return 1;
            }
            continue;
        }
        let (req_id, result) = match serde_json::from_slice::<Value>(&line) {
            Ok(request) => {
                let req_id = request.get("reqId").and_then(Value::as_u64);
                let res = crate::gdb_native::handle_request(root, &request);
                (req_id, res)
            }
            Err(_) => (None, Err("GDB_REQUEST_INVALID: invalid input JSON".into())),
        };
        let envelope = build_gdal_service_envelope(req_id, result);
        if serde_json::to_writer(&mut *writer, &envelope).is_err()
            || writer.write_all(b"\n").is_err()
            || writer.flush().is_err()
        {
            return 1;
        }
    }
}

/// Called before Tauri initialization; worker mode never opens a desktop window or database.
pub fn worker_entry() -> Option<i32> {
    let args: Vec<_> = std::env::args_os().collect();
    let mode = args.get(1)?.to_str()?;
    if mode == "--gdal-service" {
        if args.len() != 3 { return Some(1); }
        let root = Path::new(&args[2]);
        let stdin = std::io::stdin();
        let mut reader = BufReader::new(stdin.lock());
        let stdout = std::io::stdout();
        let mut writer = BufWriter::new(stdout.lock());
        return Some(serve_gdal_stream(root, &mut reader, &mut writer));
    }
    if mode != "--gdb-worker" { return None; }
    let result = (|| {
        if args.len() != 3 { return Err("GDB_REQUEST_INVALID: missing bundled runtime path".into()); }
        let mut bytes = Vec::new();
        std::io::stdin().take((MAX_OUTPUT as u64) + 1).read_to_end(&mut bytes).map_err(|_| "GDB_REQUEST_INVALID: cannot read input")?;
        if bytes.len() > MAX_OUTPUT { return Err("GDB_REQUEST_INVALID: request exceeds 100 MiB".into()); }
        let request: Value = serde_json::from_slice(&bytes).map_err(|_| "GDB_REQUEST_INVALID: invalid input JSON")?;
        crate::gdb_native::execute(Path::new(&args[2]), &request)
    })();
    let (envelope, code) = match result {
        Ok(value) => (json!({"ok":true,"result":value}), 0),
        Err(error) => (json!({"ok":false,"error":error}), 1),
    };
    let mut stdout = std::io::stdout().lock();
    if serde_json::to_writer(&mut stdout, &envelope).is_err() || stdout.flush().is_err() { return Some(1); }
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_selection_rejects_invalid_limits_fields_and_date_line() {
        assert!(validate_read(0, None, None).is_err());
        assert!(validate_read(100_001, None, None).is_err());
        assert!(validate_read(10, Some(&["name".into(), "name".into()]), None).is_err());
        assert!(validate_read(10, None, Some([179.0, -10.0, -179.0, 10.0])).is_err());
        assert!(validate_read(10, None, Some([0.0, f64::NAN, 1.0, 2.0])).is_err());
        assert!(validate_read(10, Some(&[]), Some([110.0, 20.0, 120.0, 30.0])).is_ok());
    }
    #[test]
    fn jobs_are_exclusive_and_cancel_is_scoped() {
        let state = GdbState::default();
        let job = state.begin("first").unwrap();
        assert!(state.begin("second").is_err());
        state.finish("other");
        assert!(state.begin("second").is_err());
        stop_job(&job);
        assert!(cancelled(&job).is_err());
        state.finish("first");
        assert!(state.begin("second").is_ok());
    }
    #[test]
    fn fingerprints_detect_changes_but_ignore_lock_files() {
        let temp = tempfile::tempdir().unwrap(); let path = temp.path().join("data.gdb"); fs::create_dir(&path).unwrap();
        fs::write(path.join("a00000001.gdbtable"), b"first").unwrap();
        let initial = fingerprint(&path).unwrap();
        fs::write(path.join("runtime.lock"), b"lock").unwrap();
        assert_eq!(initial, fingerprint(&path).unwrap());
        fs::write(path.join("a00000001.gdbtable"), b"longer value").unwrap();
        assert_ne!(initial, fingerprint(&path).unwrap());
        assert!(source_path(&path).is_ok());
        assert!(source_path(temp.path()).is_err());
    }
    #[test]
    fn bounded_line_reader_handles_ndjson_crlf_and_oversized_lines() {
        let input = b"{\"op\":\"crs_identify\"}\r\n{\"op\":\"open\"}\n12345678901\n{\"ok\":true}";
        let mut reader = BufReader::new(&input[..]);
        assert_eq!(read_bounded_line(&mut reader, 64).unwrap().unwrap(), b"{\"op\":\"crs_identify\"}");
        assert_eq!(read_bounded_line(&mut reader, 64).unwrap().unwrap(), b"{\"op\":\"open\"}");
        assert!(read_bounded_line(&mut reader, 10).is_err());
        assert_eq!(read_bounded_line(&mut reader, 64).unwrap().unwrap(), b"{\"ok\":true}");
        assert!(read_bounded_line(&mut reader, 64).unwrap().is_none());
    }
    #[test]
    fn gdal_service_envelope_echoes_req_id_and_gdb_source_rejects_credentials() {
        let ok_env = build_gdal_service_envelope(Some(42), Ok(json!({"layers": []})));
        assert_eq!(ok_env["ok"], true);
        assert_eq!(ok_env["reqId"], 42);
        let err_env = build_gdal_service_envelope(Some(43), Err("GDB_FAILED".into()));
        assert_eq!(err_env["ok"], false);
        assert_eq!(err_env["reqId"], 43);
        let no_id = build_gdal_service_envelope(None, Err("GDB_REQUEST_INVALID".into()));
        assert!(no_id.get("reqId").is_none());

        let temp = tempfile::tempdir().unwrap();
        let cred_gdb = temp.path().join("_credentials").join("secret.gdb");
        fs::create_dir_all(&cred_gdb).unwrap();
        assert!(source_path(&cred_gdb).is_err());
        assert!(source_path(Path::new(r"\\attacker\share\data.gdb")).is_err());
        assert!(source_path(Path::new(r"C:\tmp\data.gdb:stream")).is_err());
        assert!(source_path(&temp.path().join("_CREDE~1").join("data.gdb")).is_err());
    }
    #[test]
    fn bin1_header_parser_validates_format_and_bounds() {
        assert_eq!(parse_bin1_header(b"BIN1 7 9 9 128").unwrap(), (7, 9, 9, 128));
        assert_eq!(parse_bin1_header(b"BIN1 99 0 65536 2000000").unwrap(), (99, 0, 65536, 2_000_000));
        let (id, err) = parse_bin1_header(b"BIN1 11 65537 9 1").unwrap_err();
        assert_eq!(id, 11);
        assert!(err.starts_with("CRS_INVALID:"));
        let (id, err) = parse_bin1_header(b"BIN1 12 9 65537 1").unwrap_err();
        assert_eq!(id, 12);
        assert!(err.starts_with("CRS_INVALID:"));
        let (id, err) = parse_bin1_header(b"BIN1 13 9 9 2000001").unwrap_err();
        assert_eq!(id, 13);
        assert!(err.starts_with("CRS_COORD_LIMIT:"));
        assert!(parse_bin1_header(b"BIN1 bad 9 9 1").is_err());
        assert!(parse_bin1_header(b"BIN1 1 2 3").is_err());
        assert!(parse_bin1_header(b"BIN1 1 2 3 4 5").is_err());
    }
}
