//! Minimal synchronous HTTP/1.1 loopback-only client built directly on `std::net::TcpStream`.
//! Strictly restricted to `127.0.0.1:<port>` with Content-Length and chunked transfer decoding.

use crate::credentials::SecretToken;
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

const MAX_HEADER_COUNT: usize = 128;
const MAX_HEADER_LINE_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub struct HttpTimeouts {
    pub connect: Duration,
    pub write: Duration,
    pub read: Duration,
}

impl Default for HttpTimeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(2),
            write: Duration::from_secs(10),
            read: Duration::from_secs(300),
        }
    }
}

#[derive(Debug)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

#[derive(Debug)]
pub enum HttpTransportError {
    ConnectFailed(io::Error),
    IoAfterConnect(io::Error),
    MalformedResponse(String),
    BodyTooLarge(usize),
}

impl std::fmt::Display for HttpTransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConnectFailed(err) => write!(f, "连接 127.0.0.1 失败：{err}"),
            Self::IoAfterConnect(err) => write!(f, "HTTP 读写中断：{err}"),
            Self::MalformedResponse(msg) => write!(f, "HTTP 响应格式无效：{msg}"),
            Self::BodyTooLarge(limit) => write!(f, "HTTP 响应体超过上限（{limit} 字节）"),
        }
    }
}

/// Send an HTTP/1.1 `POST /mcp` request strictly to `127.0.0.1:<port>`.
pub fn post_loopback_mcp(
    port: u16,
    body: &[u8],
    token: &SecretToken,
    session_id: &str,
    mode: Option<&str>,
    timeouts: HttpTimeouts,
) -> Result<HttpResponse, HttpTransportError> {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let mut stream =
        TcpStream::connect_timeout(&addr, timeouts.connect).map_err(HttpTransportError::ConnectFailed)?;
    let _ = stream.set_nodelay(true);
    stream
        .set_write_timeout(Some(timeouts.write))
        .map_err(HttpTransportError::IoAfterConnect)?;
    stream
        .set_read_timeout(Some(timeouts.read))
        .map_err(HttpTransportError::IoAfterConnect)?;

    let sanitized_session = sanitize_header_value(session_id);
    let mut head = String::with_capacity(256 + token.expose().len());
    head.push_str("POST /mcp HTTP/1.1\r\n");
    head.push_str(&format!("Host: 127.0.0.1:{port}\r\n"));
    head.push_str("Content-Type: application/json\r\n");
    head.push_str("Accept: application/json\r\n");
    head.push_str("Authorization: Bearer ");
    head.push_str(&sanitize_header_value(token.expose()));
    head.push_str("\r\n");
    head.push_str("X-Zgis-Session-Id: ");
    head.push_str(&sanitized_session);
    head.push_str("\r\n");
    if let Some(mode_val) = mode {
        head.push_str("X-Zgis-Mcp-Mode: ");
        head.push_str(&sanitize_header_value(mode_val));
        head.push_str("\r\n");
    }
    head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    head.push_str("Connection: close\r\n\r\n");

    let write_res = stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(body))
        .and_then(|()| stream.flush());
    // Scrub serialized Authorization header from memory right after writing.
    // SAFETY: Replacing UTF-8 bytes with ASCII NUL preserves valid UTF-8.
    unsafe {
        head.as_bytes_mut().fill(0);
    }
    write_res.map_err(HttpTransportError::IoAfterConnect)?;

    let mut reader = BufReader::new(stream);
    read_http_response(&mut reader)
}

pub fn read_http_response<R: BufRead>(reader: &mut R) -> Result<HttpResponse, HttpTransportError> {
    let (status, headers) = loop {
        let status_line = read_header_line(reader)?;
        if status_line.is_empty() {
            return Err(HttpTransportError::IoAfterConnect(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "服务端在返回响应前关闭了连接",
            )));
        }
        let status = parse_status_line(&status_line)?;
        let headers = read_headers(reader)?;
        // Skip interim 1xx responses (e.g. 100 Continue).
        if (100..200).contains(&status) {
            continue;
        }
        break (status, headers);
    };

    let body = if matches!(status, 204 | 304) {
        Vec::new()
    } else if is_chunked(&headers) {
        read_chunked_body(reader)?
    } else if let Some(len_str) = headers.get("content-length") {
        let len: usize = len_str.trim().parse().map_err(|_| {
            HttpTransportError::MalformedResponse(format!("无效的 Content-Length：{len_str}"))
        })?;
        if len > MAX_BODY_BYTES {
            return Err(HttpTransportError::BodyTooLarge(MAX_BODY_BYTES));
        }
        let mut buf = vec![0u8; len];
        reader
            .read_exact(&mut buf)
            .map_err(HttpTransportError::IoAfterConnect)?;
        buf
    } else {
        read_to_eof_bounded(reader)?
    };

    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}

fn sanitize_header_value(raw: &str) -> String {
    raw.chars()
        .filter(|&c| c != '\r' && c != '\n' && c != '\0')
        .collect()
}

fn read_header_line<R: BufRead>(reader: &mut R) -> Result<String, HttpTransportError> {
    let mut bytes = Vec::new();
    loop {
        let available = reader
            .fill_buf()
            .map_err(HttpTransportError::IoAfterConnect)?;
        if available.is_empty() {
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if bytes.len() + pos + 1 > MAX_HEADER_LINE_BYTES {
                return Err(HttpTransportError::MalformedResponse(
                    "HTTP 响应头单行过长".into(),
                ));
            }
            bytes.extend_from_slice(&available[..=pos]);
            reader.consume(pos + 1);
            break;
        }
        if bytes.len() + available.len() > MAX_HEADER_LINE_BYTES {
            return Err(HttpTransportError::MalformedResponse(
                "HTTP 响应头单行过长".into(),
            ));
        }
        let n = available.len();
        bytes.extend_from_slice(available);
        reader.consume(n);
    }
    let line = String::from_utf8(bytes)
        .map_err(|_| HttpTransportError::MalformedResponse("HTTP 响应头包含非 UTF-8 字节".into()))?;
    Ok(line
        .trim_end_matches('\n')
        .trim_end_matches('\r')
        .to_string())
}

fn parse_status_line(line: &str) -> Result<u16, HttpTransportError> {
    let mut parts = line.split_whitespace();
    let version = parts
        .next()
        .ok_or_else(|| HttpTransportError::MalformedResponse("缺少 HTTP 版本".into()))?;
    if !version.starts_with("HTTP/1.") {
        return Err(HttpTransportError::MalformedResponse(format!(
            "不支持的 HTTP 版本：{version}"
        )));
    }
    let code_str = parts
        .next()
        .ok_or_else(|| HttpTransportError::MalformedResponse("缺少 HTTP 状态码".into()))?;
    let status: u16 = code_str.parse().map_err(|_| {
        HttpTransportError::MalformedResponse(format!("无效 HTTP 状态码：{code_str}"))
    })?;
    if !(100..600).contains(&status) {
        return Err(HttpTransportError::MalformedResponse(format!(
            "HTTP 状态码超出范围：{status}"
        )));
    }
    Ok(status)
}

fn read_headers<R: BufRead>(reader: &mut R) -> Result<HashMap<String, String>, HttpTransportError> {
    let mut headers = HashMap::new();
    for _ in 0..=MAX_HEADER_COUNT {
        let line = read_header_line(reader)?;
        if line.is_empty() {
            return Ok(headers);
        }
        let (name, value) = line.split_once(':').ok_or_else(|| {
            HttpTransportError::MalformedResponse(format!("无效 HTTP 头：{line}"))
        })?;
        let key = name.trim().to_ascii_lowercase();
        let val = value.trim().to_string();
        headers
            .entry(key)
            .and_modify(|existing: &mut String| {
                existing.push_str(", ");
                existing.push_str(&val);
            })
            .or_insert(val);
    }
    Err(HttpTransportError::MalformedResponse(
        "HTTP 响应头数量过多".into(),
    ))
}

fn is_chunked(headers: &HashMap<String, String>) -> bool {
    headers.get("transfer-encoding").is_some_and(|val| {
        val.split(',')
            .any(|part| part.trim().eq_ignore_ascii_case("chunked"))
    })
}

fn read_chunked_body<R: BufRead>(reader: &mut R) -> Result<Vec<u8>, HttpTransportError> {
    let mut body = Vec::new();
    loop {
        let size_line = read_header_line(reader)?;
        if size_line.is_empty() {
            return Err(HttpTransportError::MalformedResponse(
                "chunked 响应意外结束（缺少块大小行）".into(),
            ));
        }
        let hex = size_line.split(';').next().unwrap_or("").trim();
        let chunk_size = usize::from_str_radix(hex, 16).map_err(|_| {
            HttpTransportError::MalformedResponse(format!("无效的 chunk 大小：{hex}"))
        })?;

        if chunk_size == 0 {
            // Drain optional trailer headers until empty line.
            for _ in 0..=MAX_HEADER_COUNT {
                let trailer = read_header_line(reader)?;
                if trailer.is_empty() {
                    return Ok(body);
                }
            }
            return Err(HttpTransportError::MalformedResponse(
                "chunked trailer 头过多".into(),
            ));
        }

        if body.len().saturating_add(chunk_size) > MAX_BODY_BYTES {
            return Err(HttpTransportError::BodyTooLarge(MAX_BODY_BYTES));
        }

        let start = body.len();
        body.resize(start + chunk_size, 0);
        reader
            .read_exact(&mut body[start..])
            .map_err(HttpTransportError::IoAfterConnect)?;

        // Consume trailing CRLF (or LF) after chunk data.
        let mut crlf = [0u8; 1];
        reader
            .read_exact(&mut crlf)
            .map_err(HttpTransportError::IoAfterConnect)?;
        if crlf[0] == b'\r' {
            let mut lf = [0u8; 1];
            reader
                .read_exact(&mut lf)
                .map_err(HttpTransportError::IoAfterConnect)?;
            if lf[0] != b'\n' {
                return Err(HttpTransportError::MalformedResponse(
                    "chunk 数据后缺少 LF".into(),
                ));
            }
        } else if crlf[0] != b'\n' {
            return Err(HttpTransportError::MalformedResponse(
                "chunk 数据后缺少 CRLF".into(),
            ));
        }
    }
}

fn read_to_eof_bounded<R: Read>(reader: &mut R) -> Result<Vec<u8>, HttpTransportError> {
    let mut body = Vec::new();
    let mut limited = reader.take((MAX_BODY_BYTES as u64) + 1);
    limited
        .read_to_end(&mut body)
        .map_err(HttpTransportError::IoAfterConnect)?;
    if body.len() > MAX_BODY_BYTES {
        return Err(HttpTransportError::BodyTooLarge(MAX_BODY_BYTES));
    }
    Ok(body)
}
