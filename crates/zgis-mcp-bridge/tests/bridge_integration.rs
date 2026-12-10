use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;
use zgis_mcp_bridge::bridge::{BridgeClient, BridgeConfig, BridgeMode, CliOptions};
use zgis_mcp_bridge::connection::ConnectionInfo;
use zgis_mcp_bridge::credentials::SecretToken;
use zgis_mcp_bridge::error::{
    ERR_AUTH_FAILED, ERR_REGISTERED_BRIDGE_UNREACHABLE, ERR_REGISTRATION_INVALID,
    ERR_REGISTRATION_MISSING,
};
use zgis_mcp_bridge::http::{post_loopback_mcp, HttpTimeouts};
use zgis_mcp_bridge::retry::is_retry_safe;

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "zgis-mcp-bridge-test-{label}-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).expect("create temp test dir");
        Self { path: dir }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn write_connection_file(path: &Path, port: u16, pid: u32, generation: u64) {
    let payload = json!({
        "version": 1,
        "pid": pid,
        "instanceId": format!("inst-{generation}"),
        "endpoint": format!("http://127.0.0.1:{port}/mcp"),
        "port": port,
        "generation": generation,
        "protocolVersion": "2025-11-25"
    });
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec(&payload).unwrap()).expect("write tmp connection file");
    fs::rename(&tmp, path).expect("atomic rename connection file");
}

#[derive(Debug)]
struct CapturedHttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn read_mock_http_request(stream: &mut TcpStream) -> io::Result<CapturedHttpRequest> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();

    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_length: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body)?;
    }

    Ok(CapturedHttpRequest {
        method,
        path,
        headers,
        body,
    })
}

fn send_http_json(stream: &mut TcpStream, status: &str, body: &Value) {
    let bytes = serde_json::to_vec(body).unwrap();
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(&bytes);
    let _ = stream.flush();
}

fn test_config(connection_file: PathBuf, token: &str, reconnect_timeout: Duration) -> BridgeConfig {
    BridgeConfig {
        connection_file,
        mode: Some(BridgeMode::Adaptive),
        session_id: "bridge-test-session".to_string(),
        reconnect_timeout,
        initial_backoff: Duration::from_millis(40),
        max_backoff: Duration::from_millis(160),
        http_timeouts: HttpTimeouts {
            connect: Duration::from_secs(1),
            write: Duration::from_secs(2),
            read: Duration::from_secs(5),
        },
        token_override: Some(token.to_string()),
    }
}

#[test]
fn test_four_disconnect_reasons() {
    let dir = TempTestDir::new("four-reasons");
    let token = "11111111-2222-4333-8444-555555555555";
    let ping_req = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"});

    // 1. registration_missing
    let missing_path = dir.file("does-not-exist.json");
    let client = BridgeClient::new(test_config(
        missing_path.clone(),
        token,
        Duration::from_millis(200),
    ));
    let err = client
        .send_request(&ping_req)
        .expect_err("missing file must fail");
    assert_eq!(err.code(), ERR_REGISTRATION_MISSING);
    let rpc = err.to_jsonrpc_response(json!(1));
    assert_eq!(rpc["error"]["data"]["reason"], ERR_REGISTRATION_MISSING);

    // 2. registration_invalid (corrupted JSON)
    let invalid_path = dir.file("corrupt.json");
    fs::write(&invalid_path, "{ not valid json").unwrap();
    let client = BridgeClient::new(test_config(
        invalid_path,
        token,
        Duration::from_millis(200),
    ));
    let err = client
        .send_request(&ping_req)
        .expect_err("corrupt file must fail");
    assert_eq!(err.code(), ERR_REGISTRATION_INVALID);
    let rpc = err.to_jsonrpc_response(json!(2));
    assert_eq!(rpc["error"]["data"]["reason"], ERR_REGISTRATION_INVALID);

    // 3. registered_bridge_unreachable (closed port with pid & port diagnostics)
    let dead_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_port = dead_listener.local_addr().unwrap().port();
    drop(dead_listener);
    let dead_path = dir.file("dead.json");
    write_connection_file(&dead_path, dead_port, 42424, 3);
    let client = BridgeClient::new(test_config(
        dead_path,
        token,
        Duration::from_millis(200),
    ));
    let err = client
        .send_request(&ping_req)
        .expect_err("closed port must fail");
    assert_eq!(err.code(), ERR_REGISTERED_BRIDGE_UNREACHABLE);
    assert_eq!(err.pid(), Some(42424));
    assert_eq!(err.port(), Some(dead_port));
    let rpc = err.to_jsonrpc_response(json!(3));
    assert_eq!(
        rpc["error"]["data"]["reason"],
        ERR_REGISTERED_BRIDGE_UNREACHABLE
    );
    assert_eq!(rpc["error"]["data"]["pid"], 42424);
    assert_eq!(rpc["error"]["data"]["port"], dead_port);

    // 4. auth_failed (HTTP 401, HTTP 403, and empty credential)
    let auth_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let auth_port = auth_listener.local_addr().unwrap().port();
    let server_handle = thread::spawn(move || {
        for status in ["401 Unauthorized", "403 Forbidden"] {
            let (mut stream, _) = auth_listener.accept().unwrap();
            let _ = read_mock_http_request(&mut stream);
            let resp = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let auth_path = dir.file("auth.json");
    write_connection_file(&auth_path, auth_port, 9001, 1);
    let client = BridgeClient::new(test_config(
        auth_path.clone(),
        token,
        Duration::from_millis(200),
    ));

    let err_401 = client.send_request(&ping_req).expect_err("401 must fail");
    assert_eq!(err_401.code(), ERR_AUTH_FAILED);

    let err_403 = client.send_request(&ping_req).expect_err("403 must fail");
    assert_eq!(err_403.code(), ERR_AUTH_FAILED);
    server_handle.join().unwrap();

    // Missing/empty credential also maps to auth_failed.
    let empty_cred_client = BridgeClient::new(test_config(
        auth_path,
        "   ",
        Duration::from_millis(200),
    ));
    let err_empty = empty_cred_client
        .send_request(&ping_req)
        .expect_err("empty token must fail");
    assert_eq!(err_empty.code(), ERR_AUTH_FAILED);
}

#[test]
fn test_reconnect_after_port_change_for_readonly() {
    let dir = TempTestDir::new("port-change");
    let conn_path = dir.file("connection.json");
    let token = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

    // Server A returns HTTP 503 to simulate desktop server shutting down / generation change.
    let listener_a = TcpListener::bind("127.0.0.1:0").unwrap();
    let port_a = listener_a.local_addr().unwrap().port();
    write_connection_file(&conn_path, port_a, 1001, 1);

    // Server B will become active on a new port shortly after Server A rejects.
    let listener_b = TcpListener::bind("127.0.0.1:0").unwrap();
    let port_b = listener_b.local_addr().unwrap().port();

    let (a_hit_tx, a_hit_rx) = mpsc::channel::<()>();
    let server_a = thread::spawn(move || {
        let (mut stream, _) = listener_a.accept().unwrap();
        let _ = read_mock_http_request(&mut stream);
        let _ = stream.write_all(
            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        let _ = a_hit_tx.send(());
    });

    let conn_path_updater = conn_path.clone();
    let updater = thread::spawn(move || {
        a_hit_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        thread::sleep(Duration::from_millis(90));
        write_connection_file(&conn_path_updater, port_b, 1002, 2);
    });

    let expected_token = token.to_string();
    let server_b = thread::spawn(move || {
        let (mut stream, _) = listener_b.accept().unwrap();
        let req = read_mock_http_request(&mut stream).unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/mcp");
        assert_eq!(
            req.headers.get("host").map(String::as_str),
            Some(format!("127.0.0.1:{port_b}").as_str())
        );
        assert_eq!(
            req.headers.get("authorization").map(String::as_str),
            Some(format!("Bearer {expected_token}").as_str())
        );
        assert_eq!(
            req.headers.get("x-zgis-session-id").map(String::as_str),
            Some("bridge-test-session")
        );
        assert_eq!(
            req.headers.get("x-zgis-mcp-mode").map(String::as_str),
            Some("adaptive")
        );
        send_http_json(
            &mut stream,
            "200 OK",
            &json!({
                "jsonrpc": "2.0",
                "id": 7,
                "result": {
                    "content": [{"type": "text", "text": "{\"workspaceRevision\":5}"}],
                    "isError": false
                }
            }),
        );
    });

    let client = BridgeClient::new(test_config(conn_path, token, Duration::from_secs(2)));
    let req = json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "tools/call",
        "params": {
            "name": "zgis_context",
            "arguments": {}
        }
    });

    let (conn, resp) = client
        .send_request(&req)
        .expect("readonly call should reconnect to new port");
    assert_eq!(conn.port, port_b);
    assert_eq!(conn.generation, 2);
    assert_eq!(resp["id"], 7);
    assert_eq!(resp["result"]["isError"], false);

    server_a.join().unwrap();
    updater.join().unwrap();
    server_b.join().unwrap();
}

#[test]
fn test_idempotent_mutation_replayed_on_disconnect() {
    let dir = TempTestDir::new("idempotent-replay");
    let conn_path = dir.file("connection.json");
    let token = "12345678-1234-4123-8123-123456789abc";

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    write_connection_file(&conn_path, port, 2001, 1);

    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_srv = Arc::clone(&attempts);
    let server = thread::spawn(move || {
        // Attempt 1: accept request and abruptly drop TCP stream mid-flight.
        let (mut stream1, _) = listener.accept().unwrap();
        let req1 = read_mock_http_request(&mut stream1).unwrap();
        let parsed1: Value = serde_json::from_slice(&req1.body).unwrap();
        assert_eq!(parsed1["params"]["arguments"]["idempotencyKey"], "idem-001");
        attempts_srv.fetch_add(1, Ordering::SeqCst);
        drop(stream1);

        // Attempt 2: accept replayed request and succeed.
        let (mut stream2, _) = listener.accept().unwrap();
        let req2 = read_mock_http_request(&mut stream2).unwrap();
        let parsed2: Value = serde_json::from_slice(&req2.body).unwrap();
        assert_eq!(parsed2["params"]["arguments"]["idempotencyKey"], "idem-001");
        attempts_srv.fetch_add(1, Ordering::SeqCst);
        send_http_json(
            &mut stream2,
            "200 OK",
            &json!({
                "jsonrpc": "2.0",
                "id": 9,
                "result": {
                    "content": [{"type": "text", "text": "{\"replayed\":true}"}],
                    "isError": false
                }
            }),
        );
    });

    let client = BridgeClient::new(test_config(conn_path, token, Duration::from_secs(2)));
    let mutation_with_key = json!({
        "jsonrpc": "2.0",
        "id": 9,
        "method": "tools/call",
        "params": {
            "name": "publish_result",
            "arguments": {
                "resultId": "res-1",
                "name": "Buffered Layer",
                "idempotencyKey": "idem-001"
            }
        }
    });

    let (_, resp) = client
        .send_request(&mutation_with_key)
        .expect("idempotent mutation should replay after disconnect");
    assert_eq!(resp["id"], 9);
    assert_eq!(resp["result"]["isError"], false);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    server.join().unwrap();
}

#[test]
fn test_non_idempotent_mutation_not_replayed_on_disconnect() {
    let dir = TempTestDir::new("non-idempotent-no-replay");
    let conn_path = dir.file("connection.json");
    let token = "abcdef12-3456-4789-8abc-def123456789";

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    write_connection_file(&conn_path, port, 3001, 1);

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = Arc::clone(&hits);
    let stop_flag = Arc::new(AtomicUsize::new(0));
    let stop_srv = Arc::clone(&stop_flag);
    listener.set_nonblocking(true).unwrap();

    let server = thread::spawn(move || {
        while stop_srv.load(Ordering::SeqCst) == 0 {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = read_mock_http_request(&mut stream);
                    hits_srv.fetch_add(1, Ordering::SeqCst);
                    // Drop connection mid-flight without responding.
                    drop(stream);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let client = BridgeClient::new(test_config(conn_path, token, Duration::from_secs(2)));

    let non_idempotent_cases = [
        json!({
            "jsonrpc": "2.0",
            "id": 101,
            "method": "tools/call",
            "params": {
                "name": "publish_result",
                "arguments": {"resultId": "res-1", "name": "New Layer"}
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 102,
            "method": "tools/call",
            "params": {
                "name": "release_result",
                "arguments": {"resultId": "res-1"}
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 103,
            "method": "tools/call",
            "params": {
                "name": "zgis_call",
                "arguments": {"tool": "publish_result", "arguments": {"resultId": "res-1"}}
            }
        }),
    ];

    for (idx, req) in non_idempotent_cases.iter().enumerate() {
        let before = hits.load(Ordering::SeqCst);
        let err = client
            .send_request(req)
            .expect_err("non-idempotent mutation must not succeed on disconnect");
        assert_eq!(err.code(), ERR_REGISTERED_BRIDGE_UNREACHABLE);
        let rpc = err.to_jsonrpc_response(req["id"].clone());
        assert_eq!(rpc["error"]["data"]["nonIdempotentBlocked"], true);

        // Give a brief window to prove no background retry hits the server.
        thread::sleep(Duration::from_millis(80));
        let after = hits.load(Ordering::SeqCst);
        assert_eq!(
            after - before,
            1,
            "case {idx} must be sent exactly once and NEVER replayed"
        );
    }

    stop_flag.store(1, Ordering::SeqCst);
    server.join().unwrap();
}

/// Channel-backed `BufRead` implementation so tests can feed lines incrementally
/// while earlier requests are still in flight.
struct ChannelReader {
    rx: mpsc::Receiver<String>,
    buf: Vec<u8>,
    pos: usize,
}

impl ChannelReader {
    fn new(rx: mpsc::Receiver<String>) -> Self {
        Self {
            rx,
            buf: Vec::new(),
            pos: 0,
        }
    }
}

impl Read for ChannelReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let avail = self.fill_buf()?;
        let n = avail.len().min(out.len());
        out[..n].copy_from_slice(&avail[..n]);
        self.consume(n);
        Ok(n)
    }
}

impl BufRead for ChannelReader {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.pos >= self.buf.len() {
            match self.rx.recv() {
                Ok(line) => {
                    self.buf = line.into_bytes();
                    self.pos = 0;
                }
                Err(_) => {
                    self.buf.clear();
                    self.pos = 0;
                }
            }
        }
        Ok(&self.buf[self.pos..])
    }

    fn consume(&mut self, amt: usize) {
        self.pos = (self.pos + amt).min(self.buf.len());
    }
}

#[test]
fn test_cancelled_notification_forwarded() {
    let dir = TempTestDir::new("cancel-notification");
    let conn_path = dir.file("connection.json");
    let token = "99999999-8888-4777-8666-555555555555";

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    write_connection_file(&conn_path, port, 5555, 1);

    let (started_tx, started_rx) = mpsc::channel::<()>();
    let cancel_signal = Arc::new((Mutex::new(Option::<Value>::None), Condvar::new()));
    let cancel_signal_srv = Arc::clone(&cancel_signal);

    let server = thread::spawn(move || {
        let mut workers = Vec::new();
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let started_tx = started_tx.clone();
            let cancel_signal = Arc::clone(&cancel_signal_srv);
            workers.push(thread::spawn(move || {
                let req = read_mock_http_request(&mut stream).unwrap();
                let payload: Value = serde_json::from_slice(&req.body).unwrap();
                let method = payload["method"].as_str().unwrap_or("");
                if method == "notifications/cancelled" {
                    let req_id = payload["params"]["requestId"].clone();
                    let (lock, cvar) = &*cancel_signal;
                    let mut guard = lock.lock().unwrap();
                    *guard = Some(req_id);
                    cvar.notify_all();
                    drop(guard);
                    let _ = stream.write_all(
                        b"HTTP/1.1 202 Accepted\r\nContent-Type: application/json\r\nContent-Length: 4\r\nConnection: close\r\n\r\nnull",
                    );
                } else {
                    let _ = started_tx.send(());
                    let (lock, cvar) = &*cancel_signal;
                    let guard = lock.lock().unwrap();
                    let (guard, _) = cvar
                        .wait_timeout_while(guard, Duration::from_secs(3), |v| v.is_none())
                        .unwrap();
                    let cancelled = guard.is_some();
                    send_http_json(
                        &mut stream,
                        "200 OK",
                        &json!({
                            "jsonrpc": "2.0",
                            "id": payload["id"],
                            "result": {
                                "content": [{"type": "text", "text": if cancelled { "ANALYSIS_CANCELLED: cancelled" } else { "completed" }}],
                                "isError": cancelled
                            }
                        }),
                    );
                }
            }));
        }
        for handle in workers {
            handle.join().unwrap();
        }
    });

    let (stdin_tx, stdin_rx) = mpsc::channel::<String>();
    let client = BridgeClient::new(test_config(conn_path, token, Duration::from_secs(1)));

    let feeder = thread::spawn(move || {
        // Send long-running tools/call first.
        stdin_tx
            .send(
                "{\"jsonrpc\":\"2.0\",\"id\":42,\"method\":\"tools/call\",\"params\":{\"name\":\"buffer\",\"arguments\":{}}}\n"
                    .to_string(),
            )
            .unwrap();
        // Wait until the server actually receives the in-flight request.
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("server should receive in-flight tools/call");
        // Send notifications/cancelled while id=42 is still blocked!
        stdin_tx
            .send(
                "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{\"requestId\":42}}\n"
                    .to_string(),
            )
            .unwrap();
        // Close stdin after feeding both lines.
    });

    let mut output = Vec::new();
    client
        .run_stdio(ChannelReader::new(stdin_rx), &mut output)
        .expect("run_stdio should complete cleanly");

    feeder.join().unwrap();
    server.join().unwrap();

    // Verify server received the exact cancelled requestId.
    let cancelled_id = cancel_signal.0.lock().unwrap().clone();
    assert_eq!(cancelled_id, Some(json!(42)));

    // Verify stdout contains exactly 1 JSON-RPC response line (none for the notification).
    let out_str = String::from_utf8(output).unwrap();
    let lines: Vec<&str> = out_str.lines().collect();
    assert_eq!(lines.len(), 1, "expected 1 response line, got: {out_str}");
    let resp: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(resp["id"], 42);
    assert_eq!(resp["result"]["isError"], true);
    assert!(resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("ANALYSIS_CANCELLED"));
}

#[test]
fn test_rejects_non_loopback_endpoint() {
    let dummy_path = PathBuf::from("connection.json");
    let cases = [
        ("LAN IP", "http://192.168.1.10:9420/mcp", 9420u16, 1u32),
        ("wildcard 0.0.0.0", "http://0.0.0.0:9420/mcp", 9420, 1),
        ("hostname localhost", "http://localhost:9420/mcp", 9420, 1),
        ("public domain", "http://evil.example:9420/mcp", 9420, 1),
        ("HTTPS scheme", "https://127.0.0.1:9420/mcp", 9420, 1),
        ("userinfo SSRF", "http://127.0.0.1:9420@evil.example/mcp", 9420, 1),
        ("wrong path", "http://127.0.0.1:9420/admin", 9420, 1),
        ("query injection", "http://127.0.0.1:9420/mcp?foo=bar", 9420, 1),
        ("port mismatch", "http://127.0.0.1:9421/mcp", 9420, 1),
        ("zero port", "http://127.0.0.1:0/mcp", 0, 1),
        ("unsupported version", "http://127.0.0.1:9420/mcp", 9420, 2),
    ];

    for (label, endpoint, port, version) in cases {
        let raw = json!({
            "version": version,
            "pid": 1234,
            "instanceId": "inst-1",
            "endpoint": endpoint,
            "port": port,
            "generation": 1,
            "protocolVersion": "2025-11-25"
        })
        .to_string();
        let err = ConnectionInfo::parse_and_validate(&raw, &dummy_path)
            .expect_err(&format!("case '{label}' must be rejected"));
        assert_eq!(
            err.code(),
            ERR_REGISTRATION_INVALID,
            "case '{label}' should yield registration_invalid"
        );
    }

    // Valid loopback endpoint passes.
    let valid_raw = json!({
        "version": 1,
        "pid": 1234,
        "instanceId": "inst-1",
        "endpoint": "http://127.0.0.1:9420/mcp",
        "port": 9420,
        "generation": 1,
        "protocolVersion": "2025-11-25"
    })
    .to_string();
    let valid = ConnectionInfo::parse_and_validate(&valid_raw, &dummy_path)
        .expect("valid loopback endpoint must pass");
    assert_eq!(valid.port, 9420);
}

#[test]
fn test_chunked_http_response_decoding() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let payload = r#"{"jsonrpc":"2.0","id":1,"result":{"ok":true,"chunks":"yes"}}"#;
    let part1 = &payload[..20];
    let part2 = &payload[20..];

    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = read_mock_http_request(&mut stream).unwrap();
        let response = format!(
            "HTTP/1.1 200 OK\r\n\
             Content-Type: application/json\r\n\
             Transfer-Encoding: chunked\r\n\
             Connection: close\r\n\
             \r\n\
             {:x};ext=val\r\n{}\r\n\
             {:x}\r\n{}\r\n\
             0\r\n\
             X-Trailer: done\r\n\
             \r\n",
            part1.len(),
            part1,
            part2.len(),
            part2
        );
        stream.write_all(response.as_bytes()).unwrap();
        stream.flush().unwrap();
    });

    let token = SecretToken::new("aaaaaaaa-1111-4222-8333-bbbbbbbbbbbb".into());
    let resp = post_loopback_mcp(
        port,
        br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
        &token,
        "bridge-chunked",
        Some("full"),
        HttpTimeouts::default(),
    )
    .expect("chunked response should decode");

    assert_eq!(resp.status, 200);
    assert_eq!(String::from_utf8(resp.body).unwrap(), payload);
    server.join().unwrap();
}

#[test]
fn test_self_test_context_and_ping_fallback_and_no_token_leak() {
    let dir = TempTestDir::new("self-test");
    let conn_path = dir.file("connection.json");
    let secret_token = "deadbeef-1234-4567-89ab-cdef01234567";

    // Case 1: zgis_context succeeds.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    write_connection_file(&conn_path, port, 7001, 1);

    let server = thread::spawn(move || {
        for _ in 0..3 {
            let (mut stream, _) = listener.accept().unwrap();
            let req = read_mock_http_request(&mut stream).unwrap();
            let body: Value = serde_json::from_slice(&req.body).unwrap();
            match body["method"].as_str().unwrap_or("") {
                "initialize" => send_http_json(
                    &mut stream,
                    "200 OK",
                    &json!({"jsonrpc":"2.0","id":body["id"],"result":{"protocolVersion":"2025-11-25"}}),
                ),
                "notifications/initialized" => {
                    let _ = stream.write_all(
                        b"HTTP/1.1 202 Accepted\r\nContent-Length: 4\r\nConnection: close\r\n\r\nnull",
                    );
                }
                "tools/call" => send_http_json(
                    &mut stream,
                    "200 OK",
                    &json!({"jsonrpc":"2.0","id":body["id"],"result":{"content":[{"type":"text","text":"{}"}],"isError":false}}),
                ),
                other => panic!("unexpected method {other}"),
            }
        }
    });

    let client = BridgeClient::new(test_config(conn_path.clone(), secret_token, Duration::from_secs(1)));
    let report = client.self_test();
    assert!(report.ok);
    assert_eq!(report.probe.as_deref(), Some("zgis_context"));
    assert_eq!(report.protocol_version.as_deref(), Some("2025-11-25"));
    let report_json = serde_json::to_string(&report).unwrap();
    assert!(
        !report_json.contains(secret_token),
        "self-test output must never leak plaintext token"
    );
    server.join().unwrap();

    // Case 2: zgis_context unavailable -> falls back to ping.
    let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
    let port2 = listener2.local_addr().unwrap().port();
    write_connection_file(&conn_path, port2, 7002, 2);

    let server2 = thread::spawn(move || {
        for _ in 0..4 {
            let (mut stream, _) = listener2.accept().unwrap();
            let req = read_mock_http_request(&mut stream).unwrap();
            let body: Value = serde_json::from_slice(&req.body).unwrap();
            match body["method"].as_str().unwrap_or("") {
                "initialize" => send_http_json(
                    &mut stream,
                    "200 OK",
                    &json!({"jsonrpc":"2.0","id":body["id"],"result":{"protocolVersion":"2025-11-25"}}),
                ),
                "notifications/initialized" => {
                    let _ = stream.write_all(
                        b"HTTP/1.1 202 Accepted\r\nContent-Length: 4\r\nConnection: close\r\n\r\nnull",
                    );
                }
                "tools/call" => send_http_json(
                    &mut stream,
                    "200 OK",
                    &json!({"jsonrpc":"2.0","id":body["id"],"result":{"content":[{"type":"text","text":"unknown tool"}],"isError":true}}),
                ),
                "ping" => send_http_json(
                    &mut stream,
                    "200 OK",
                    &json!({"jsonrpc":"2.0","id":body["id"],"result":{}}),
                ),
                other => panic!("unexpected method {other}"),
            }
        }
    });

    let report2 = client.self_test();
    assert!(report2.ok);
    assert_eq!(report2.probe.as_deref(), Some("ping"));
    server2.join().unwrap();
}

#[test]
fn test_secret_token_redacted_and_cli_and_retry_classification() {
    let raw = "f0e1d2c3-b4a5-4678-9abc-def012345678";
    let tok = SecretToken::new(raw.to_string());
    assert_eq!(format!("{tok:?}"), "[REDACTED]");
    assert_eq!(format!("{tok}"), "[REDACTED]");
    assert!(!format!("{tok:?}").contains(raw));

    let opts = CliOptions::parse_from([
        "zgis-mcp",
        "--mode",
        "full",
        "--connection-file=/tmp/custom.json",
        "--self-test",
    ])
    .unwrap();
    assert_eq!(opts.mode, Some(BridgeMode::Full));
    assert_eq!(opts.connection_file, Some(PathBuf::from("/tmp/custom.json")));
    assert!(opts.self_test);

    assert!(CliOptions::parse_from(["zgis-mcp", "--mode", "invalid"]).is_err());

    // Retry classification matrix
    assert!(is_retry_safe(&json!({"method": "initialize"})));
    assert!(is_retry_safe(&json!({"method": "ping"})));
    assert!(is_retry_safe(&json!({"method": "tools/list"})));
    assert!(is_retry_safe(&json!({"method": "tools/call", "params": {"name": "zgis_context", "arguments": {}}})));
    assert!(is_retry_safe(&json!({"method": "tools/call", "params": {"name": "list_layers", "arguments": {}}})));
    assert!(is_retry_safe(&json!({"method": "tools/call", "params": {"name": "audit_workspace", "arguments": {}}})));
    assert!(is_retry_safe(&json!({"method": "tools/call", "params": {"name": "zgis_call", "arguments": {"tool": "publish_result", "idempotencyKey": "k1"}}})));
    assert!(is_retry_safe(&json!({"method": "tools/call", "params": {"name": "zgis_call", "arguments": {"tool": "publish_result", "arguments": {"idempotencyKey": "k2"}}}})));
    assert!(is_retry_safe(&json!({"method": "tools/call", "params": {"name": "publish_result", "arguments": {"idempotencyKey": "k3"}}})));

    // Mutations without idempotencyKey MUST NOT be retry-safe
    assert!(!is_retry_safe(&json!({"method": "tools/call", "params": {"name": "publish_result", "arguments": {}}})));
    assert!(!is_retry_safe(&json!({"method": "tools/call", "params": {"name": "release_result", "arguments": {"resultId": "r1"}}})));
    assert!(!is_retry_safe(&json!({"method": "tools/call", "params": {"name": "zgis_call", "arguments": {"tool": "publish_result"}}})));
    assert!(!is_retry_safe(&json!({"method": "tools/call", "params": {"name": "publish_result", "arguments": {"idempotencyKey": "   "}}})));
}
