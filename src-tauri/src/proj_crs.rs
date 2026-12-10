//! Unified bundled PROJ 9.8.1 CRS service, GeoPackage (.gpkg) read/write, and GDB read-only query facade.
//! Routes all native GDAL/PROJ operations through an isolated persistent `--gdal-service` worker process
//! with crash recovery, bounded memory/output limits, and strict timeout enforcement.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Mutex, OnceLock,
    },
    time::Duration,
};

const MAX_RESPONSE_BYTES: usize = 100 * 1024 * 1024;
const MAX_BIN1_ERR_BYTES: usize = 1024 * 1024;
const CRS_TIMEOUT: Duration = Duration::from_secs(60);
const DATASET_TIMEOUT: Duration = Duration::from_secs(120);
static NEXT_REQ_ID: AtomicU64 = AtomicU64::new(1);

fn next_req_id() -> u64 {
    NEXT_REQ_ID.fetch_add(1, Ordering::Relaxed)
}

fn attach_req_id(request: &Value, req_id: u64) -> Result<Value, String> {
    let mut tagged = request.clone();
    let Some(obj) = tagged.as_object_mut() else {
        return Err("GDAL_REQUEST_INVALID: request must be a JSON object".into());
    };
    obj.insert("reqId".into(), json!(req_id));
    Ok(tagged)
}

fn parse_service_envelope(line: &[u8], expected_req_id: u64) -> Result<Value, String> {
    let mut envelope: Value = serde_json::from_slice(line)
        .map_err(|_| "GDAL_WORKER_FAILED: invalid JSON envelope from worker")?;
    if envelope.get("reqId").and_then(Value::as_u64) != Some(expected_req_id) {
        return Err("GDAL_WORKER_FAILED: response reqId mismatch".into());
    }
    if envelope["ok"] != true {
        return Err(envelope["error"]
            .as_str()
            .unwrap_or("GDAL_WORKER_FAILED: operation failed")
            .to_string());
    }
    Ok(envelope["result"].take())
}

fn should_kill_and_respawn_worker(err: &str) -> bool {
    err.starts_with("GDAL_WORKER_IO") || err.starts_with("GDAL_WORKER_FAILED")
}

#[derive(Debug)]
enum WorkerMessage {
    Json(Vec<u8>),
    BinOk { req_id: u64, payload: Vec<u8> },
    BinErr { req_id: u64, message: String },
}

fn read_worker_message<R: BufRead>(reader: &mut R) -> Option<Result<WorkerMessage, String>> {
    let mut line = Vec::new();
    let mut overflow = false;
    loop {
        let available = match reader.fill_buf() {
            Ok(buf) => buf,
            Err(_) => {
                return Some(Err("GDAL_WORKER_IO: cannot read worker output".into()));
            }
        };
        if available.is_empty() {
            if line.is_empty() {
                return None;
            }
            if overflow {
                return Some(Err("GDB_OUTPUT_LIMIT: result exceeds 100 MiB".into()));
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if !overflow && line.len().saturating_add(pos) <= MAX_RESPONSE_BYTES {
                line.extend_from_slice(&available[..pos]);
            } else {
                overflow = true;
            }
            reader.consume(pos + 1);
            break;
        }
        let len = available.len();
        if !overflow && line.len().saturating_add(len) <= MAX_RESPONSE_BYTES {
            line.extend_from_slice(available);
        } else {
            overflow = true;
        }
        reader.consume(len);
    }
    if overflow {
        return Some(Err("GDB_OUTPUT_LIMIT: result exceeds 100 MiB".into()));
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    if line.starts_with(b"BIN1 ") || line == b"BIN1" {
        let Ok(header) = std::str::from_utf8(&line) else {
            return Some(Err("GDAL_WORKER_FAILED: BIN1 response header is not valid UTF-8".into()));
        };
        let mut parts = header.split(' ');
        let magic = parts.next().unwrap_or("");
        let req_id_str = parts.next();
        let status = parts.next();
        let size_str = parts.next();
        if magic != "BIN1" || parts.next().is_some() {
            return Some(Err("GDAL_WORKER_FAILED: malformed BIN1 response header".into()));
        }
        let (Some(req_id_str), Some(status), Some(size_str)) = (req_id_str, status, size_str) else {
            return Some(Err("GDAL_WORKER_FAILED: malformed BIN1 response header".into()));
        };
        let Ok(req_id) = req_id_str.parse::<u64>() else {
            return Some(Err("GDAL_WORKER_FAILED: invalid BIN1 response req_id".into()));
        };
        match status {
            "OK" => {
                let Ok(count) = size_str.parse::<usize>() else {
                    return Some(Err("GDAL_WORKER_FAILED: invalid BIN1 OK count".into()));
                };
                if count > crate::gdb::BIN1_MAX_COORDS {
                    return Some(Err("GDAL_WORKER_FAILED: BIN1 OK count exceeds limit".into()));
                }
                let Some(byte_len) = count.checked_mul(16) else {
                    return Some(Err("GDAL_WORKER_FAILED: BIN1 OK byte length overflow".into()));
                };
                if byte_len > MAX_RESPONSE_BYTES {
                    return Some(Err("GDB_OUTPUT_LIMIT: BIN1 payload exceeds 100 MiB".into()));
                }
                let mut payload = vec![0u8; byte_len];
                if reader.read_exact(&mut payload).is_err() {
                    return Some(Err("GDAL_WORKER_IO: truncated BIN1 OK payload".into()));
                }
                return Some(Ok(WorkerMessage::BinOk { req_id, payload }));
            }
            "ERR" => {
                let Ok(len) = size_str.parse::<usize>() else {
                    return Some(Err("GDAL_WORKER_FAILED: invalid BIN1 ERR length".into()));
                };
                if len > MAX_BIN1_ERR_BYTES {
                    return Some(Err("GDAL_WORKER_FAILED: BIN1 ERR message exceeds limit".into()));
                }
                let mut msg_bytes = vec![0u8; len];
                if reader.read_exact(&mut msg_bytes).is_err() {
                    return Some(Err("GDAL_WORKER_IO: truncated BIN1 ERR payload".into()));
                }
                let message = String::from_utf8_lossy(&msg_bytes).into_owned();
                return Some(Ok(WorkerMessage::BinErr { req_id, message }));
            }
            _ => {
                return Some(Err("GDAL_WORKER_FAILED: unknown BIN1 response status".into()));
            }
        }
    }
    Some(Ok(WorkerMessage::Json(line)))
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

fn write_bin1_request<W: Write>(
    writer: &mut W,
    req_id: u64,
    from_crs: &str,
    to_crs: &str,
    xs: &[f64],
    ys: &[f64],
) -> Result<(), String> {
    if xs.len() != ys.len() {
        return Err("CRS_COORD_INVALID: mismatched X and Y coordinate array lengths".into());
    }
    if xs.len() > crate::gdb::BIN1_MAX_COORDS {
        return Err("CRS_COORD_LIMIT: coordinate count exceeds 2000000".into());
    }
    let from_bytes = from_crs.as_bytes();
    let to_bytes = to_crs.as_bytes();
    if from_bytes.len() > crate::gdb::BIN1_MAX_CRS_BYTES || to_bytes.len() > crate::gdb::BIN1_MAX_CRS_BYTES {
        return Err("CRS_INVALID: CRS definition exceeds 64 KiB".into());
    }
    for (&x, &y) in xs.iter().zip(ys.iter()) {
        if !x.is_finite() || !y.is_finite() {
            return Err("CRS_COORD_INVALID: non-finite XY coordinate".into());
        }
    }
    writeln!(
        writer,
        "BIN1 {req_id} {} {} {}",
        from_bytes.len(),
        to_bytes.len(),
        xs.len()
    )
    .and_then(|_| writer.write_all(from_bytes))
    .and_then(|_| writer.write_all(to_bytes))
    .and_then(|_| write_f64_slice_le(writer, xs))
    .and_then(|_| write_f64_slice_le(writer, ys))
    .and_then(|_| writer.flush())
    .map_err(|_| "GDAL_WORKER_IO: cannot write BIN1 request to GDAL service worker".into())
}

fn decode_bin1_response(
    msg: WorkerMessage,
    expected_req_id: u64,
    xs: &mut [f64],
    ys: &mut [f64],
) -> Result<(), String> {
    match msg {
        WorkerMessage::BinOk { req_id, payload } => {
            if req_id != expected_req_id {
                return Err("GDAL_WORKER_FAILED: BIN1 response reqId mismatch".into());
            }
            let expected_bytes = xs
                .len()
                .checked_mul(16)
                .ok_or("CRS_COORD_LIMIT: coordinate byte length overflow")?;
            if payload.len() != expected_bytes {
                return Err("GDAL_WORKER_FAILED: BIN1 payload length mismatch".into());
            }
            let split = xs.len() * 8;
            let (xs_bytes, ys_bytes) = payload.split_at(split);
            for (xc, yc) in xs_bytes.chunks_exact(8).zip(ys_bytes.chunks_exact(8)) {
                let x = f64::from_le_bytes([xc[0], xc[1], xc[2], xc[3], xc[4], xc[5], xc[6], xc[7]]);
                let y = f64::from_le_bytes([yc[0], yc[1], yc[2], yc[3], yc[4], yc[5], yc[6], yc[7]]);
                if !x.is_finite() || !y.is_finite() {
                    return Err("GDAL_WORKER_FAILED: BIN1 response contains non-finite coordinate".into());
                }
            }
            for (dst, chunk) in xs.iter_mut().zip(xs_bytes.chunks_exact(8)) {
                *dst = f64::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7]]);
            }
            for (dst, chunk) in ys.iter_mut().zip(ys_bytes.chunks_exact(8)) {
                *dst = f64::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7]]);
            }
            Ok(())
        }
        WorkerMessage::BinErr { req_id, message } => {
            if req_id != expected_req_id {
                return Err("GDAL_WORKER_FAILED: BIN1 error response reqId mismatch".into());
            }
            Err(message)
        }
        WorkerMessage::Json(_) => {
            Err("GDAL_WORKER_FAILED: unexpected JSON response for BIN1 request".into())
        }
    }
}

/// Normalized CRS metadata returned by bundled PROJ 9.8.1 via GDAL OSR.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrsInfo {
    pub authority: Option<String>,
    pub wkt: String,
    pub is_geographic: bool,
    pub is_projected: bool,
    pub is_compound: bool,
}

fn is_valid_runtime_root(dir: &Path) -> bool {
    dir.join("native").is_dir() && dir.join("proj/proj.db").is_file()
}

/// Resolve the bundled GDAL/PROJ runtime root directory.
/// Checks:
/// 1. Tauri packaged `resource_dir/gdal` (when `app` is provided)
/// 2. `ZGIS_GDAL_ROOT` environment variable
/// 3. Development/test `CARGO_MANIFEST_DIR/resources/gdal`
pub fn resolve_runtime_root(app: Option<&tauri::AppHandle>) -> Result<PathBuf, String> {
    if let Some(handle) = app {
        if let Ok(path) = crate::gdb::runtime_root(handle) {
            return Ok(path);
        }
    }
    if let Ok(env_root) = std::env::var("ZGIS_GDAL_ROOT") {
        let candidate = PathBuf::from(env_root);
        if is_valid_runtime_root(&candidate) {
            return Ok(candidate);
        }
    }
    #[cfg(any(debug_assertions, test))]
    {
        let development = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/gdal");
        if is_valid_runtime_root(&development) {
            return Ok(development);
        }
    }
    Err("GDAL_RUNTIME_MISSING: bundled GDAL/PROJ runtime is unavailable".into())
}

/// Resolve the runtime root without a `tauri::AppHandle` (for CLI/MCP/tests).
pub fn default_runtime_root() -> Result<PathBuf, String> {
    resolve_runtime_root(None)
}

#[cfg_attr(test, allow(dead_code))]
struct PersistentWorker {
    runtime_root: PathBuf,
    child: Child,
    stdin: BufWriter<ChildStdin>,
    responses: mpsc::Receiver<Result<WorkerMessage, String>>,
}

#[cfg_attr(test, allow(dead_code))]
impl PersistentWorker {
    fn spawn(runtime_root: &Path) -> Result<Self, String> {
        if !is_valid_runtime_root(runtime_root) {
            return Err("GDAL_RUNTIME_MISSING: invalid GDAL/PROJ runtime directory".into());
        }
        let executable = std::env::current_exe()
            .map_err(|_| "GDAL_WORKER_FAILED: cannot locate application executable")?;
        let mut command = Command::new(executable);
        command
            .args(["--gdal-service"])
            .arg(runtime_root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("PROJ_NETWORK", "OFF")
            .env("GDAL_DRIVER_PATH", "disable");
        if let Ok(existing) = std::env::var("PATH") {
            let mut paths = vec![runtime_root.join("native")];
            paths.extend(std::env::split_paths(&existing));
            if let Ok(value) = std::env::join_paths(paths) {
                command.env("PATH", value);
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        let mut child = command
            .spawn()
            .map_err(|e| format!("GDAL_WORKER_FAILED: cannot start GDAL service worker ({e})"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or("GDAL_WORKER_FAILED: missing worker stdin pipe")?;
        let stdout = child
            .stdout
            .take()
            .ok_or("GDAL_WORKER_FAILED: missing worker stdout pipe")?;
        let stderr = child
            .stderr
            .take()
            .ok_or("GDAL_WORKER_FAILED: missing worker stderr pipe")?;

        std::thread::spawn(move || {
            let mut source = stderr;
            let mut chunk = [0_u8; 4096];
            while matches!(source.read(&mut chunk), Ok(n) if n > 0) {}
        });

        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            while let Some(item) = read_worker_message(&mut reader) {
                let fatal = matches!(&item, Err(err) if should_kill_and_respawn_worker(err));
                if tx.send(item).is_err() || fatal {
                    return;
                }
            }
        });

        Ok(Self {
            runtime_root: runtime_root.to_path_buf(),
            child,
            stdin: BufWriter::new(stdin),
            responses: rx,
        })
    }

    fn is_alive_for(&mut self, runtime_root: &Path) -> bool {
        self.runtime_root == runtime_root && matches!(self.child.try_wait(), Ok(None))
    }

    fn call(&mut self, request: &Value, timeout: Duration) -> Result<Value, String> {
        let expected_req_id = next_req_id();
        let tagged = attach_req_id(request, expected_req_id)?;
        let mut payload = serde_json::to_vec(&tagged)
            .map_err(|e| format!("GDAL_REQUEST_INVALID: cannot serialize request ({e})"))?;
        payload.push(b'\n');
        self.stdin
            .write_all(&payload)
            .and_then(|_| self.stdin.flush())
            .map_err(|_| "GDAL_WORKER_IO: cannot write request to GDAL service worker")?;
        let msg = match self.responses.recv_timeout(timeout) {
            Ok(Ok(msg)) => msg,
            Ok(Err(err)) => return Err(err),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                return Err("GDAL_TIMEOUT: operation exceeded its time budget".into());
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("GDAL_WORKER_IO: GDAL service worker exited unexpectedly".into());
            }
        };
        match msg {
            WorkerMessage::Json(line) => parse_service_envelope(&line, expected_req_id),
            WorkerMessage::BinOk { .. } | WorkerMessage::BinErr { .. } => {
                Err("GDAL_WORKER_FAILED: unexpected binary frame for JSON request".into())
            }
        }
    }

    fn call_bin1_transform(
        &mut self,
        from_crs: &str,
        to_crs: &str,
        xs: &mut [f64],
        ys: &mut [f64],
        timeout: Duration,
    ) -> Result<(), String> {
        let expected_req_id = next_req_id();
        write_bin1_request(&mut self.stdin, expected_req_id, from_crs, to_crs, xs, ys)?;
        let msg = match self.responses.recv_timeout(timeout) {
            Ok(Ok(msg)) => msg,
            Ok(Err(err)) => return Err(err),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                return Err("CRS_TIMEOUT: coordinate transformation exceeded its time budget".into());
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("GDAL_WORKER_IO: GDAL service worker exited unexpectedly".into());
            }
        };
        decode_bin1_response(msg, expected_req_id, xs, ys)
    }

    fn kill(mut self) {
        drop(self.stdin);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

static WORKER: OnceLock<Mutex<Option<PersistentWorker>>> = OnceLock::new();

fn worker_slot() -> &'static Mutex<Option<PersistentWorker>> {
    WORKER.get_or_init(|| Mutex::new(None))
}

/// Gracefully terminate the persistent GDAL/PROJ worker process, if running.
pub fn shutdown_worker() {
    if let Ok(mut guard) = worker_slot().lock() {
        if let Some(worker) = guard.take() {
            worker.kill();
        }
    }
}

#[cfg_attr(test, allow(dead_code))]
fn dispatch_via_worker(
    runtime_root: &Path,
    request: &Value,
    timeout: Duration,
    retry_on_io: bool,
) -> Result<Value, String> {
    let mut guard = worker_slot()
        .lock()
        .map_err(|_| "GDAL_STATE_UNAVAILABLE: worker lock poisoned")?;
    let max_attempts = if retry_on_io { 2 } else { 1 };
    for attempt in 0..max_attempts {
        let needs_spawn = match guard.as_mut() {
            Some(worker) => !worker.is_alive_for(runtime_root),
            None => true,
        };
        if needs_spawn {
            if let Some(stale) = guard.take() {
                stale.kill();
            }
            *guard = Some(PersistentWorker::spawn(runtime_root)?);
        }
        let result = guard
            .as_mut()
            .expect("worker spawned")
            .call(request, timeout);
        match result {
            Ok(value) => return Ok(value),
            Err(err) if err.starts_with("GDAL_TIMEOUT") => {
                if let Some(hung) = guard.take() {
                    hung.kill();
                }
                return Err(err);
            }
            Err(err) if should_kill_and_respawn_worker(&err) => {
                if let Some(dead) = guard.take() {
                    dead.kill();
                }
                if attempt + 1 < max_attempts {
                    continue;
                }
                return Err(err);
            }
            Err(err) => return Err(err),
        }
    }
    Err("GDAL_WORKER_FAILED: worker retry exhausted".into())
}

fn dispatch(
    runtime_root: &Path,
    request: &Value,
    timeout: Duration,
    retry_on_io: bool,
) -> Result<Value, String> {
    #[cfg(not(test))]
    {
        dispatch_via_worker(runtime_root, request, timeout, retry_on_io)
    }
    #[cfg(test)]
    {
        let _ = (timeout, retry_on_io);
        // Exercise full JSON serialization/deserialization boundary against the real bundled GDAL DLL.
        let encoded = serde_json::to_vec(request)
            .map_err(|e| format!("GDAL_REQUEST_INVALID: cannot serialize request ({e})"))?;
        let decoded: Value = serde_json::from_slice(&encoded)
            .map_err(|e| format!("GDAL_REQUEST_INVALID: cannot decode request ({e})"))?;
        let result = crate::gdb_native::handle_request(runtime_root, &decoded)?;
        let out = serde_json::to_vec(&result)
            .map_err(|e| format!("GDAL_WORKER_FAILED: cannot encode response ({e})"))?;
        serde_json::from_slice(&out)
            .map_err(|e| format!("GDAL_WORKER_FAILED: cannot decode response ({e})"))
    }
}

/// Identify a CRS definition (EPSG code, WKT1/WKT2, PROJ string, or PROJJSON) using bundled PROJ 9.8.1.
#[allow(dead_code)]
pub fn identify_crs(runtime_root: &Path, input: &str) -> Result<CrsInfo, String> {
    let request = json!({
        "op": "crs_identify",
        "crs": input,
    });
    let value = dispatch(runtime_root, &request, CRS_TIMEOUT, true)?;
    serde_json::from_value(value)
        .map_err(|e| format!("CRS_RESPONSE_INVALID: malformed CRS metadata ({e})"))
}

#[cfg_attr(test, allow(dead_code))]
fn dispatch_bin1_via_worker(
    runtime_root: &Path,
    from_crs: &str,
    to_crs: &str,
    xs: &mut [f64],
    ys: &mut [f64],
    timeout: Duration,
) -> Result<(), String> {
    let mut guard = worker_slot()
        .lock()
        .map_err(|_| "GDAL_STATE_UNAVAILABLE: worker lock poisoned")?;
    for attempt in 0..2 {
        let needs_spawn = match guard.as_mut() {
            Some(worker) => !worker.is_alive_for(runtime_root),
            None => true,
        };
        if needs_spawn {
            if let Some(stale) = guard.take() {
                stale.kill();
            }
            *guard = Some(PersistentWorker::spawn(runtime_root)?);
        }
        let result = guard
            .as_mut()
            .expect("worker spawned")
            .call_bin1_transform(from_crs, to_crs, xs, ys, timeout);
        match result {
            Ok(()) => return Ok(()),
            Err(err) if err.starts_with("GDAL_TIMEOUT") || err.starts_with("CRS_TIMEOUT") => {
                if let Some(hung) = guard.take() {
                    hung.kill();
                }
                return Err(err);
            }
            Err(err) if should_kill_and_respawn_worker(&err) => {
                if let Some(dead) = guard.take() {
                    dead.kill();
                }
                if attempt == 0 {
                    continue;
                }
                return Err(err);
            }
            Err(err) => return Err(err),
        }
    }
    Err("GDAL_WORKER_FAILED: worker retry exhausted".into())
}

/// Reproject flat XY coordinate slices in-place using the high-speed `BIN1` binary framing protocol.
/// Enforces finite coordinates, `<= 2_000_000` positions, `BallparkAllowed=0`, `OnlyBest=true`,
/// and traditional GIS XY axis order.
pub fn reproject_xy_in_place(
    runtime_root: &Path,
    from_crs: &str,
    to_crs: &str,
    xs: &mut [f64],
    ys: &mut [f64],
) -> Result<(), String> {
    #[cfg(not(test))]
    {
        dispatch_bin1_via_worker(runtime_root, from_crs, to_crs, xs, ys, CRS_TIMEOUT)
    }
    #[cfg(test)]
    {
        let req_id = next_req_id();
        let mut wire_req = Vec::new();
        write_bin1_request(&mut wire_req, req_id, from_crs, to_crs, xs, ys)?;
        let mut wire_resp = Vec::new();
        let exit = crate::gdb::serve_gdal_stream(
            runtime_root,
            &mut BufReader::new(&wire_req[..]),
            &mut wire_resp,
        );
        let mut resp_reader = BufReader::new(&wire_resp[..]);
        let msg = match read_worker_message(&mut resp_reader) {
            Some(Ok(msg)) => msg,
            Some(Err(err)) => return Err(err),
            None => {
                return Err(format!(
                    "GDAL_WORKER_IO: empty BIN1 worker response (exit {exit})"
                ));
            }
        };
        decode_bin1_response(msg, req_id, xs, ys)
    }
}

/// Reproject GeoJSON features between arbitrary PROJ-supported horizontal CRS definitions.
/// Preserves Z elevations untouched, rejects non-finite coordinates and 4D M/ZM positions,
/// and enforces `BallparkAllowed=0`, `OnlyBest=true`, and traditional GIS XY axis order.
pub fn reproject_features(
    runtime_root: &Path,
    features: &[Value],
    from_crs: &str,
    to_crs: &str,
) -> Result<Vec<Value>, String> {
    let mut extracted = crate::gdb_native::extract_features_xy(features)?;
    reproject_xy_in_place(runtime_root, from_crs, to_crs, &mut extracted.xs, &mut extracted.ys)?;
    crate::gdb_native::apply_features_xy(&mut extracted.features, &extracted.xs, &extracted.ys)?;
    Ok(extracted.features)
}

/// Inspect layers and schema of a read-only `.gdb`, `.gdb.zip`, or `.gpkg` dataset.
pub fn inspect_dataset(runtime_root: &Path, path: &Path) -> Result<Value, String> {
    let is_gpkg = path
        .extension()
        .is_some_and(|ext| ext.to_string_lossy().eq_ignore_ascii_case("gpkg"));
    let request = json!({
        "op": if is_gpkg { "gpkg_open" } else { "open" },
        "path": path.to_string_lossy(),
    });
    dispatch(runtime_root, &request, DATASET_TIMEOUT, true)
}

/// Read a vector layer from a `.gdb`, `.gdb.zip`, or `.gpkg` dataset into WGS84 GeoJSON features.
#[allow(dead_code)]
pub fn read_dataset_layer(
    runtime_root: &Path,
    path: &Path,
    layer: &str,
    limit: Option<usize>,
    fields: Option<&[String]>,
    bounds: Option<[f64; 4]>,
) -> Result<Value, String> {
    read_dataset_layer_with_options(runtime_root, path, layer, limit, fields, bounds, false)
}

/// Read a vector layer from a `.gdb`, `.gdb.zip`, or `.gpkg` dataset with optional approximate datum approval.
pub fn read_dataset_layer_with_options(
    runtime_root: &Path,
    path: &Path,
    layer: &str,
    limit: Option<usize>,
    fields: Option<&[String]>,
    bounds: Option<[f64; 4]>,
    allow_approximate_datum: bool,
) -> Result<Value, String> {
    let resolved_limit = limit.unwrap_or(100_000);
    let resolved_limit = u32::try_from(resolved_limit)
        .map_err(|_| "GDB_LIMIT_INVALID: read limit must be between 1 and 100000")?;
    crate::gdb_contract::validate_read(resolved_limit, fields, bounds)?;
    let is_gpkg = path
        .extension()
        .is_some_and(|ext| ext.to_string_lossy().eq_ignore_ascii_case("gpkg"));
    let request = json!({
        "op": if is_gpkg { "gpkg_read" } else { "read" },
        "path": path.to_string_lossy(),
        "layerName": layer,
        "limit": resolved_limit,
        "fields": fields,
        "bounds": bounds,
        "allowApproximateDatum": allow_approximate_datum,
    });
    dispatch(runtime_root, &request, DATASET_TIMEOUT, true)
}

/// Write GeoJSON features to a new GeoPackage (`.gpkg`) file atomically.
/// Writes to a same-directory temporary file, explicitly closes GDAL to release Windows SQLite locks,
/// verifies the target does not already exist (never silently overwrites), and atomically publishes it.
#[allow(dead_code)]
pub fn write_gpkg_layer(
    runtime_root: &Path,
    path: &Path,
    layer_name: &str,
    crs: &str,
    features: &[Value],
) -> Result<Value, String> {
    let request = json!({
        "op": "gpkg_write",
        "path": path.to_string_lossy(),
        "layerName": layer_name,
        "crs": crs,
        "features": features,
    });
    // Never auto-retry write operations on I/O error
    dispatch(runtime_root, &request, DATASET_TIMEOUT, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn test_runtime_root() -> PathBuf {
        default_runtime_root().expect("bundled GDAL/PROJ runtime must be present under src-tauri/resources/gdal")
    }

    #[test]
    fn identify_crs_supports_epsg_wkt_and_proj_strings() {
        let root = test_runtime_root();

        let epsg_4525 = identify_crs(&root, "EPSG:4525").expect("identify EPSG:4525");
        assert_eq!(epsg_4525.authority.as_deref(), Some("EPSG:4525"));
        assert!(epsg_4525.is_projected);
        assert!(!epsg_4525.is_geographic);
        assert!(!epsg_4525.is_compound);
        assert!(epsg_4525.wkt.contains("CGCS2000"));

        let epsg_4326 = identify_crs(&root, "EPSG:4326").expect("identify EPSG:4326");
        assert_eq!(epsg_4326.authority.as_deref(), Some("EPSG:4326"));
        assert!(epsg_4326.is_geographic);
        assert!(!epsg_4326.is_projected);

        // Identify back from WKT
        let from_wkt = identify_crs(&root, &epsg_4525.wkt).expect("identify from WKT");
        assert_eq!(from_wkt.authority.as_deref(), Some("EPSG:4525"));
        assert!(from_wkt.is_projected);

        // Identify PROJ string
        let proj_str = "+proj=tmerc +lat_0=0 +lon_0=117 +k=1 +x_0=39500000 +y_0=0 +ellps=GRS80 +units=m +no_defs";
        let from_proj = identify_crs(&root, proj_str).expect("identify PROJ string");
        assert!(from_proj.is_projected);
        assert!(!from_proj.wkt.is_empty());

        // Reject invalid CRS and filesystem/URL injection
        assert!(identify_crs(&root, "NOT_A_REAL_CRS_XYZ").is_err());
        assert!(identify_crs(&root, "https://example.com/test.prj").is_err());
        assert!(identify_crs(&root, "C:\\Windows\\win.ini").is_err());
    }

    #[test]
    fn reproject_cgcs2000_epsg4525_roundtrip_accuracy_and_z_preservation() {
        let root = test_runtime_root();
        // Yichang / Hubei area inside CGCS2000 3-degree Gauss-Kruger zone 37 (EPSG:4525, central meridian 111E)
        let original = vec![
            json!({
                "type": "Feature",
                "id": "pt-1",
                "geometry": { "type": "Point", "coordinates": [111.28647, 30.69196, 52.375] },
                "properties": { "name": "宜昌点位" }
            }),
            json!({
                "type": "Feature",
                "id": "line-1",
                "geometry": {
                    "type": "LineString",
                    "coordinates": [
                        [110.8, 30.5, 100.25],
                        [111.6, 31.1, -15.5]
                    ]
                },
                "properties": { "kind": "route" }
            }),
            json!({
                "type": "Feature",
                "id": "poly-1",
                "geometry": {
                    "type": "Polygon",
                    "coordinates": [[
                        [110.5, 30.2, 10.0],
                        [111.5, 30.2, 20.0],
                        [111.5, 31.2, 30.0],
                        [110.5, 31.2, 40.0],
                        [110.5, 30.2, 10.0]
                    ]]
                },
                "properties": { "area": 1 }
            }),
        ];

        // Forward: EPSG:4326 -> EPSG:4525 (CGCS2000 3-degree zone 37, central meridian 111E, false easting 37,500,000 m)
        let projected = reproject_features(&root, &original, "EPSG:4326", "EPSG:4525")
            .expect("reproject EPSG:4326 -> EPSG:4525");
        assert_eq!(projected.len(), 3);
        let p0 = projected[0]["geometry"]["coordinates"].as_array().unwrap();
        let easting = p0[0].as_f64().unwrap();
        let northing = p0[1].as_f64().unwrap();
        let z0 = p0[2].as_f64().unwrap();
        assert!((37_500_000.0..37_600_000.0).contains(&easting), "unexpected easting: {easting}");
        assert!((3_350_000.0..3_450_000.0).contains(&northing), "unexpected northing: {northing}");
        assert_eq!(z0, 52.375, "Z elevation must be preserved verbatim");

        // Inverse: EPSG:4525 -> EPSG:4326
        let roundtrip = reproject_features(&root, &projected, "EPSG:4525", "EPSG:4326")
            .expect("reproject EPSG:4525 -> EPSG:4326");
        assert_eq!(roundtrip.len(), 3);

        // Verify point accuracy < 1e-6 degrees and exact Z preservation
        let rt_p0 = roundtrip[0]["geometry"]["coordinates"].as_array().unwrap();
        assert!((rt_p0[0].as_f64().unwrap() - 111.28647).abs() < 1e-6);
        assert!((rt_p0[1].as_f64().unwrap() - 30.69196).abs() < 1e-6);
        assert_eq!(rt_p0[2].as_f64().unwrap(), 52.375);

        // Verify line vertices accuracy < 1e-6 degrees and exact Z preservation
        let rt_line = roundtrip[1]["geometry"]["coordinates"].as_array().unwrap();
        assert!((rt_line[0][0].as_f64().unwrap() - 110.8).abs() < 1e-6);
        assert!((rt_line[0][1].as_f64().unwrap() - 30.5).abs() < 1e-6);
        assert_eq!(rt_line[0][2].as_f64().unwrap(), 100.25);
        assert!((rt_line[1][0].as_f64().unwrap() - 111.6).abs() < 1e-6);
        assert!((rt_line[1][1].as_f64().unwrap() - 31.1).abs() < 1e-6);
        assert_eq!(rt_line[1][2].as_f64().unwrap(), -15.5);

        // Verify polygon ring closure & Z preservation
        let rt_ring = roundtrip[2]["geometry"]["coordinates"][0].as_array().unwrap();
        assert_eq!(rt_ring.len(), 5);
        assert!((rt_ring[2][0].as_f64().unwrap() - 111.5).abs() < 1e-6);
        assert!((rt_ring[2][1].as_f64().unwrap() - 31.2).abs() < 1e-6);
        assert_eq!(rt_ring[2][2].as_f64().unwrap(), 30.0);

        // Direct exact EPSG:4525 <-> EPSG:4490 and EPSG:4326 <-> EPSG:3857
        let to_4490 = reproject_features(&root, &projected, "EPSG:4525", "EPSG:4490")
            .expect("reproject EPSG:4525 -> EPSG:4490");
        assert!((to_4490[0]["geometry"]["coordinates"][0].as_f64().unwrap() - 111.28647).abs() < 1e-6);
        let to_3857 = reproject_features(&root, &original, "EPSG:4326", "EPSG:3857")
            .expect("reproject EPSG:4326 -> EPSG:3857");
        let back_4326 = reproject_features(&root, &to_3857, "EPSG:3857", "EPSG:4326")
            .expect("reproject EPSG:3857 -> EPSG:4326");
        assert!((back_4326[0]["geometry"]["coordinates"][0].as_f64().unwrap() - 111.28647).abs() < 1e-6);
        assert_eq!(back_4326[0]["geometry"]["coordinates"][2].as_f64().unwrap(), 52.375);

        // Verify M/ZM 4D coordinates are explicitly rejected
        let zm_feature = vec![json!({
            "type": "Feature",
            "geometry": { "type": "Point", "coordinates": [111.2, 30.6, 10.0, 99.0] },
            "properties": {}
        })];
        let err = reproject_features(&root, &zm_feature, "EPSG:4326", "EPSG:4525").unwrap_err();
        assert!(err.contains("M/ZM"), "expected M/ZM rejection, got: {err}");
    }

    #[test]
    fn gpkg_write_unlock_delete_and_roundtrip_utf8_long_text() {
        let root = test_runtime_root();
        let temp_dir = tempfile::tempdir().expect("create temp dir");
        let gpkg_path = temp_dir.path().join("测试数据_roundtrip.gpkg");

        // Build UTF-8 long text (> 300 bytes)
        let long_text = format!(
            "武汉市东湖新技术开发区测绘成果说明：{}",
            "高精度地理信息空间数据测试段落，包含中文UTF-8多字节字符与数字1234567890。".repeat(8)
        );
        assert!(long_text.len() > 300, "test text must exceed 300 bytes");

        let features = vec![
            json!({
                "type": "Feature",
                "geometry": { "type": "Point", "coordinates": [114.3055, 30.5928, 28.5] },
                "properties": {
                    "名称": "武汉光谷点位",
                    "详细说明": long_text,
                    "面积_平方米": 12345.678,
                    "是否有效": true,
                    "编号": 9001
                }
            }),
            json!({
                "type": "Feature",
                "geometry": { "type": "Point", "coordinates": [121.4737, 31.2304, 12.25] },
                "properties": {
                    "名称": "上海外滩点位",
                    "详细说明": Value::Null,
                    "面积_平方米": 987.5,
                    "是否有效": false,
                    "编号": 9002
                }
            }),
        ];

        // 1. Write GPKG
        let write_meta = write_gpkg_layer(&root, &gpkg_path, "空间点位", "EPSG:4326", &features)
            .expect("write GPKG first time");
        assert_eq!(write_meta["featureCount"], 2);
        assert!(write_meta["bytes"].as_u64().unwrap_or(0) > 0);
        assert!(gpkg_path.is_file());

        // 2. Verify no silent overwrite when target exists
        let overwrite_err = write_gpkg_layer(&root, &gpkg_path, "空间点位", "EPSG:4326", &features)
            .unwrap_err();
        assert!(
            overwrite_err.contains("GPKG_TARGET_EXISTS"),
            "must refuse to overwrite existing GPKG, got: {overwrite_err}"
        );

        // 3. Immediately delete file to prove GDALClose released Windows SQLite file locks!
        fs::remove_file(&gpkg_path).expect("GPKG file must be immediately deletable without Windows file lock");
        assert!(!gpkg_path.exists());

        // 4. Write again and verify inspect_dataset + read_dataset_layer roundtrip
        write_gpkg_layer(&root, &gpkg_path, "空间点位", "EPSG:4326", &features)
            .expect("write GPKG second time");

        let catalog = inspect_dataset(&root, &gpkg_path).expect("inspect GPKG dataset");
        let layers = catalog["layers"].as_array().expect("layers array");
        assert_eq!(layers.len(), 1);
        assert_eq!(layers[0]["name"], "空间点位");
        assert_eq!(layers[0]["featureCount"], 2);
        assert_eq!(layers[0]["sourceCrs"], "EPSG:4326");
        assert_eq!(layers[0]["supported"], true);

        // Full read
        let read_all = read_dataset_layer(&root, &gpkg_path, "空间点位", None, None, None)
            .expect("read all GPKG features");
        assert_eq!(read_all["loadedCount"], 2);
        let loaded = read_all["features"].as_array().unwrap();
        let f0 = &loaded[0];
        assert!((f0["geometry"]["coordinates"][0].as_f64().unwrap() - 114.3055).abs() < 1e-7);
        assert!((f0["geometry"]["coordinates"][1].as_f64().unwrap() - 30.5928).abs() < 1e-7);
        assert_eq!(f0["geometry"]["coordinates"][2].as_f64().unwrap(), 28.5);
        assert_eq!(f0["properties"]["名称"], "武汉光谷点位");
        assert_eq!(f0["properties"]["详细说明"], long_text);
        assert!((f0["properties"]["面积_平方米"].as_f64().unwrap() - 12345.678).abs() < 1e-6);
        assert_eq!(f0["properties"]["是否有效"], true);
        assert_eq!(f0["properties"]["编号"], 9001);

        let f1 = &loaded[1];
        assert_eq!(f1["properties"]["名称"], "上海外滩点位");
        assert!(f1["properties"]["详细说明"].is_null());
        assert_eq!(f1["properties"]["是否有效"], false);

        // Spatial bounds filter (RTree): only Wuhan point [114.3055, 30.5928]
        let selected_fields = vec!["名称".to_string(), "编号".to_string()];
        let filtered = read_dataset_layer(
            &root,
            &gpkg_path,
            "空间点位",
            Some(10),
            Some(&selected_fields),
            Some([113.0, 29.0, 116.0, 32.0]),
        )
        .expect("read bounds-filtered GPKG");
        assert_eq!(filtered["loadedCount"], 1);
        assert_eq!(filtered["features"][0]["properties"]["名称"], "武汉光谷点位");
        assert_eq!(filtered["features"][0]["properties"]["编号"], 9001);
        assert!(filtered["features"][0]["properties"].get("详细说明").is_none());

        // Delete again after reading to confirm read handle was also fully closed
        fs::remove_file(&gpkg_path).expect("GPKG file must remain unlocked after read");
    }

    #[test]
    fn gpkg_projected_cgcs2000_write_and_wgs84_read_roundtrip() {
        let root = test_runtime_root();
        let temp_dir = tempfile::tempdir().expect("create temp dir");
        let gpkg_path = temp_dir.path().join("cgcs2000_zone37.gpkg");

        // Project WGS84 point into EPSG:4525 first, then write GPKG in EPSG:4525
        let wgs84_features = vec![json!({
            "type": "Feature",
            "geometry": { "type": "Point", "coordinates": [111.28647, 30.69196, 88.125] },
            "properties": { "站点": "三峡测试点" }
        })];
        let projected = reproject_features(&root, &wgs84_features, "EPSG:4326", "EPSG:4525")
            .expect("project to EPSG:4525");

        write_gpkg_layer(&root, &gpkg_path, "cgcs_points", "EPSG:4525", &projected)
            .expect("write EPSG:4525 GPKG");

        let catalog = inspect_dataset(&root, &gpkg_path).expect("inspect EPSG:4525 GPKG");
        assert_eq!(catalog["layers"][0]["sourceCrs"], "EPSG:4525");

        // Strict default requires explicit approximate datum approval for CGCS2000 -> WGS84
        assert!(read_dataset_layer(&root, &gpkg_path, "cgcs_points", None, None, None).is_err());

        // With allow_approximate_datum = true, reads cleanly back to WGS84 with Z preserved
        let loaded = read_dataset_layer_with_options(
            &root,
            &gpkg_path,
            "cgcs_points",
            None,
            None,
            None,
            true,
        )
        .expect("read EPSG:4525 GPKG with approximate datum");
        assert_eq!(loaded["loadedCount"], 1);
        let coords = loaded["features"][0]["geometry"]["coordinates"].as_array().unwrap();
        assert!((coords[0].as_f64().unwrap() - 111.28647).abs() < 1e-6);
        assert!((coords[1].as_f64().unwrap() - 30.69196).abs() < 1e-6);
        assert_eq!(coords[2].as_f64().unwrap(), 88.125);
        assert_eq!(loaded["features"][0]["properties"]["站点"], "三峡测试点");

        fs::remove_file(&gpkg_path).expect("projected GPKG unlocked after read");
    }

    #[test]
    fn gdal_service_req_id_envelope_validation_and_fatal_respawn_policy() {
        let id1 = next_req_id();
        let id2 = next_req_id();
        assert!(id2 > id1, "reqId must be strictly monotonic");

        let tagged = attach_req_id(&json!({"op": "crs_identify", "crs": "EPSG:4326"}), id2).unwrap();
        assert_eq!(tagged["reqId"].as_u64(), Some(id2));
        assert!(attach_req_id(&json!("not-an-object"), id2).is_err());

        // Matching reqId succeeds
        let ok_line = serde_json::to_vec(&json!({
            "ok": true,
            "reqId": id2,
            "result": {"authority": "EPSG:4326"}
        }))
        .unwrap();
        let val = parse_service_envelope(&ok_line, id2).unwrap();
        assert_eq!(val["authority"], "EPSG:4326");

        // Mismatched reqId returns fatal GDAL_WORKER_FAILED and triggers kill+respawn
        let stale_line = serde_json::to_vec(&json!({
            "ok": true,
            "reqId": id1,
            "result": {"authority": "EPSG:3857"}
        }))
        .unwrap();
        let err = parse_service_envelope(&stale_line, id2).unwrap_err();
        assert!(err.starts_with("GDAL_WORKER_FAILED:"));
        assert!(should_kill_and_respawn_worker(&err));

        // Missing reqId also triggers fatal GDAL_WORKER_FAILED
        let missing_id = serde_json::to_vec(&json!({"ok": true, "result": {}})).unwrap();
        let missing_err = parse_service_envelope(&missing_id, id2).unwrap_err();
        assert!(missing_err.starts_with("GDAL_WORKER_FAILED:"));
        assert!(should_kill_and_respawn_worker(&missing_err));

        // Normal domain errors do NOT kill the worker, whereas IO/FAILED errors DO
        assert!(should_kill_and_respawn_worker("GDAL_WORKER_IO: broken pipe"));
        assert!(should_kill_and_respawn_worker("GDAL_WORKER_FAILED: invalid JSON"));
        assert!(!should_kill_and_respawn_worker("CRS_INVALID: unknown authority"));
    }

    #[test]
    fn bin1_reproject_100k_vertices_cgcs2000_roundtrip_accuracy_and_speed() {
        let root = test_runtime_root();
        const N: usize = 100_000;

        // Warm up GDAL/PROJ cache once so benchmark measures steady-state BIN1 framing + PROJ speed
        let mut warm_x = [111.28647_f64];
        let mut warm_y = [30.69196_f64];
        reproject_xy_in_place(&root, "EPSG:4326", "EPSG:4525", &mut warm_x, &mut warm_y)
            .expect("warmup forward");
        reproject_xy_in_place(&root, "EPSG:4525", "EPSG:4326", &mut warm_x, &mut warm_y)
            .expect("warmup inverse");

        // Build 100,000 coordinates inside CGCS2000 zone 37 (Yichang/Hubei: 110.5..111.5E, 30.2..31.2N)
        let orig_xs: Vec<f64> = (0..N).map(|i| 110.5 + (i % 1000) as f64 * 0.001).collect();
        let orig_ys: Vec<f64> = (0..N).map(|i| 30.2 + (i / 1000) as f64 * 0.01).collect();
        let mut xs = orig_xs.clone();
        let mut ys = orig_ys.clone();

        let started = std::time::Instant::now();
        reproject_xy_in_place(&root, "EPSG:4326", "EPSG:4525", &mut xs, &mut ys)
            .expect("BIN1 forward 100k EPSG:4326 -> EPSG:4525");
        let projected_xs = xs.clone();
        let projected_ys = ys.clone();
        reproject_xy_in_place(&root, "EPSG:4525", "EPSG:4326", &mut xs, &mut ys)
            .expect("BIN1 inverse 100k EPSG:4525 -> EPSG:4326");
        let elapsed = started.elapsed();

        assert!(
            elapsed < Duration::from_secs(1),
            "100k-vertex BIN1 roundtrip must complete sub-second, took {:?}",
            elapsed
        );

        // Verify < 1 mm geographic roundtrip accuracy (~9e-9 deg at 30.7N) and < 1 mm projected accuracy
        let mut max_deg_err = 0.0_f64;
        for i in 0..N {
            max_deg_err = max_deg_err
                .max((xs[i] - orig_xs[i]).abs())
                .max((ys[i] - orig_ys[i]).abs());
        }
        assert!(
            max_deg_err < 1e-8,
            "100k-vertex geographic roundtrip error exceeded 1 mm tolerance: {max_deg_err}"
        );

        // Project back once more to verify projected-meter error < 1 mm (0.001 m)
        reproject_xy_in_place(&root, "EPSG:4326", "EPSG:4525", &mut xs, &mut ys)
            .expect("BIN1 re-forward 100k");
        let mut max_meter_err = 0.0_f64;
        for i in 0..N {
            max_meter_err = max_meter_err
                .max((xs[i] - projected_xs[i]).abs())
                .max((ys[i] - projected_ys[i]).abs());
        }
        assert!(
            max_meter_err < 0.001,
            "100k-vertex projected roundtrip error exceeded 1 mm: {max_meter_err} m"
        );

        // Also verify reproject_features on a 100,000-vertex 3D LineString preserves Z and properties
        let coords: Vec<Value> = (0..N)
            .map(|i| json!([orig_xs[i], orig_ys[i], (i % 500) as f64 * 0.25]))
            .collect();
        let features = vec![json!({
            "type": "Feature",
            "id": "mega-line",
            "geometry": { "type": "LineString", "coordinates": coords },
            "properties": { "name": "100k-vertices", "count": N }
        })];
        let feat_started = std::time::Instant::now();
        let feat_proj = reproject_features(&root, &features, "EPSG:4326", "EPSG:4525")
            .expect("reproject_features 100k forward");
        let feat_rt = reproject_features(&root, &feat_proj, "EPSG:4525", "EPSG:4326")
            .expect("reproject_features 100k inverse");
        assert!(
            feat_started.elapsed() < Duration::from_secs(2),
            "100k-vertex reproject_features roundtrip took {:?}",
            feat_started.elapsed()
        );
        assert_eq!(feat_rt[0]["id"], "mega-line");
        assert_eq!(feat_rt[0]["properties"]["name"], "100k-vertices");
        let rt_coords = feat_rt[0]["geometry"]["coordinates"].as_array().unwrap();
        assert_eq!(rt_coords.len(), N);
        assert!((rt_coords[54321][0].as_f64().unwrap() - orig_xs[54321]).abs() < 1e-8);
        assert!((rt_coords[54321][1].as_f64().unwrap() - orig_ys[54321]).abs() < 1e-8);
        assert_eq!(rt_coords[54321][2].as_f64().unwrap(), (54321 % 500) as f64 * 0.25);
    }

    #[test]
    fn bin1_framing_mixed_stream_errors_and_req_id_mismatch() {
        let root = test_runtime_root();

        // 1. Mixed stream: NDJSON -> BIN1 OK -> BIN1 ERR (invalid CRS) -> BIN1 OK -> NDJSON
        let mut wire_in = Vec::new();
        let id1 = 101u64;
        let id2 = 102u64;
        let id3 = 103u64;
        let id4 = 104u64;
        let id5 = 105u64;

        writeln!(
            wire_in,
            "{}",
            json!({"reqId": id1, "op": "crs_identify", "crs": "EPSG:4525"})
        )
        .unwrap();
        write_bin1_request(&mut wire_in, id2, "EPSG:4326", "EPSG:4525", &[111.28647], &[30.69196])
            .unwrap();
        write_bin1_request(&mut wire_in, id3, "NOT_A_REAL_CRS", "EPSG:4525", &[111.0], &[30.0])
            .unwrap();
        write_bin1_request(&mut wire_in, id4, "EPSG:4326", "EPSG:3857", &[114.3055, 121.4737], &[30.5928, 31.2304])
            .unwrap();
        writeln!(
            wire_in,
            "{}",
            json!({"reqId": id5, "op": "crs_identify", "crs": "EPSG:4326"})
        )
        .unwrap();

        let mut wire_out = Vec::new();
        let exit = crate::gdb::serve_gdal_stream(
            &root,
            &mut BufReader::new(&wire_in[..]),
            &mut wire_out,
        );
        assert_eq!(exit, 0, "mixed NDJSON + BIN1 stream should exit cleanly");

        let mut resp_reader = BufReader::new(&wire_out[..]);

        // Frame 1: NDJSON response
        let m1 = read_worker_message(&mut resp_reader).unwrap().unwrap();
        match m1 {
            WorkerMessage::Json(line) => {
                let v = parse_service_envelope(&line, id1).unwrap();
                assert_eq!(v["authority"], "EPSG:4525");
            }
            other => panic!("expected Json frame, got {other:?}"),
        }

        // Frame 2: BIN1 OK response
        let m2 = read_worker_message(&mut resp_reader).unwrap().unwrap();
        let mut xs2 = [0.0_f64];
        let mut ys2 = [0.0_f64];
        decode_bin1_response(m2, id2, &mut xs2, &mut ys2).unwrap();
        assert!((37_500_000.0..37_600_000.0).contains(&xs2[0]));
        assert!((3_350_000.0..3_450_000.0).contains(&ys2[0]));

        // Frame 3: BIN1 ERR response (invalid CRS does NOT break stream framing)
        let m3 = read_worker_message(&mut resp_reader).unwrap().unwrap();
        let err3 = decode_bin1_response(m3, id3, &mut [0.0], &mut [0.0]).unwrap_err();
        assert!(err3.starts_with("CRS_INVALID:"), "got: {err3}");
        assert!(!should_kill_and_respawn_worker(&err3));

        // Frame 4: BIN1 OK response after ERR proves stream stayed synchronized
        let m4 = read_worker_message(&mut resp_reader).unwrap().unwrap();
        let mut xs4 = [0.0_f64; 2];
        let mut ys4 = [0.0_f64; 2];
        decode_bin1_response(m4, id4, &mut xs4, &mut ys4).unwrap();
        assert!(xs4[0] > 12_000_000.0 && xs4[1] > 13_000_000.0);

        // Frame 5: NDJSON response after BIN1 OK
        let m5 = read_worker_message(&mut resp_reader).unwrap().unwrap();
        match m5 {
            WorkerMessage::Json(line) => {
                let v = parse_service_envelope(&line, id5).unwrap();
                assert_eq!(v["authority"], "EPSG:4326");
            }
            other => panic!("expected Json frame, got {other:?}"),
        }
        assert!(read_worker_message(&mut resp_reader).is_none());

        // 2. Verify req_id mismatch detection on both BinOk and BinErr triggers fatal kill+respawn
        let mut dummy_x = [1.0];
        let mut dummy_y = [2.0];
        let ok_mismatch = decode_bin1_response(
            WorkerMessage::BinOk { req_id: 999, payload: vec![0u8; 16] },
            1000,
            &mut dummy_x,
            &mut dummy_y,
        )
        .unwrap_err();
        assert!(ok_mismatch.starts_with("GDAL_WORKER_FAILED:"));
        assert!(should_kill_and_respawn_worker(&ok_mismatch));
        assert_eq!(dummy_x, [1.0], "input slices must remain untouched on mismatch");
        assert_eq!(dummy_y, [2.0], "input slices must remain untouched on mismatch");

        let err_mismatch = decode_bin1_response(
            WorkerMessage::BinErr { req_id: 999, message: "CRS_INVALID: bad".into() },
            1000,
            &mut dummy_x,
            &mut dummy_y,
        )
        .unwrap_err();
        assert!(err_mismatch.starts_with("GDAL_WORKER_FAILED:"));
        assert!(should_kill_and_respawn_worker(&err_mismatch));

        let json_for_bin = decode_bin1_response(
            WorkerMessage::Json(b"{\"ok\":true}".to_vec()),
            1000,
            &mut dummy_x,
            &mut dummy_y,
        )
        .unwrap_err();
        assert!(json_for_bin.starts_with("GDAL_WORKER_FAILED:"));
        assert!(should_kill_and_respawn_worker(&json_for_bin));

        // 3. Verify invalid inputs (NaN, mismatched slice len, invalid CRS, empty features w/ invalid CRS)
        let mut nan_x = [f64::NAN];
        let mut ok_y = [30.0];
        let nan_err = reproject_xy_in_place(&root, "EPSG:4326", "EPSG:4525", &mut nan_x, &mut ok_y)
            .unwrap_err();
        assert!(nan_err.starts_with("CRS_COORD_INVALID:"), "got: {nan_err}");

        let mut short_x = [111.0];
        let mut long_y = [30.0, 31.0];
        let len_err = reproject_xy_in_place(&root, "EPSG:4326", "EPSG:4525", &mut short_x, &mut long_y)
            .unwrap_err();
        assert!(len_err.starts_with("CRS_COORD_INVALID:"), "got: {len_err}");

        let bad_crs_err = reproject_features(&root, &[], "NOT_A_CRS", "EPSG:4326").unwrap_err();
        assert!(bad_crs_err.starts_with("CRS_INVALID:"), "got: {bad_crs_err}");
    }
}
