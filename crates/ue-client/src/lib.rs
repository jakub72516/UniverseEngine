//! Minimal HTTP client for the Universe Engine API.
//!
//! Scope: plain HTTP/1.1 to a trusted local/LAN endpoint. TLS, retries,
//! connection pooling and authentication are deliberately absent; the API in
//! this slice has none of those either. The client is dependency-free apart
//! from serde so it can be embedded in tooling without pulling a large HTTP
//! stack.
//!
//! ```
//! use ue_client::Client;
//! let client = Client::new("127.0.0.1:8080").unwrap();
//! // let worlds = client.list_worlds().unwrap();
//! ```

use std::io::{Read, Write};
use std::net::TcpStream;

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use ue_runtime::commands::{SubmitOutcome, SubmitRequest, WorldSummary};
use ue_runtime::metrics::StoreMetrics;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("invalid API base address: {0}")]
    InvalidBase(String),
    #[error("network error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid HTTP response: {0}")]
    Protocol(String),
    #[error("server returned HTTP {status}: {body}")]
    Status { status: u16, body: String },
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

pub type ClientResult<T> = std::result::Result<T, ClientError>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Endpoint {
    host: String,
    port: u16,
}

impl Endpoint {
    fn parse(base: &str) -> ClientResult<Self> {
        let base = base.trim();
        if base.is_empty() {
            return Err(ClientError::InvalidBase("empty address".into()));
        }
        let base = if let Some(rest) = base.strip_prefix("http://") {
            rest
        } else if base.starts_with("https://") {
            return Err(ClientError::InvalidBase(
                "TLS is not supported; use plain http://".into(),
            ));
        } else {
            base
        };
        let base = base.trim_end_matches('/');
        if base.contains('/') || base.contains('?') || base.contains('#') {
            return Err(ClientError::InvalidBase(
                "expected host[:port] without a path".into(),
            ));
        }
        let (host, port) = match base.rsplit_once(':') {
            Some((host, port)) => {
                let port = port
                    .parse::<u16>()
                    .map_err(|_| ClientError::InvalidBase(format!("invalid port '{port}'")))?;
                (host, port)
            }
            None => (base, 80),
        };
        let host = host.trim_start_matches('[').trim_end_matches(']');
        if host.is_empty() {
            return Err(ClientError::InvalidBase("missing host".into()));
        }
        Ok(Self {
            host: host.to_string(),
            port,
        })
    }
}

#[derive(Debug, Clone)]
pub struct Client {
    endpoint: Endpoint,
}

impl Client {
    /// `base` accepts `host:port`, `http://host:port` or a bare host (port 80).
    pub fn new(base: impl AsRef<str>) -> ClientResult<Self> {
        Ok(Self {
            endpoint: Endpoint::parse(base.as_ref())?,
        })
    }

    pub fn base_url(&self) -> String {
        format!("http://{}:{}", self.endpoint.host, self.endpoint.port)
    }

    pub fn health(&self) -> ClientResult<Value> {
        self.get_json("/health")
    }

    pub fn list_worlds(&self) -> ClientResult<Vec<String>> {
        #[derive(serde::Deserialize)]
        struct Body {
            worlds: Vec<String>,
        }
        let body: Body = self.get_json("/api/worlds")?;
        Ok(body.worlds)
    }

    pub fn world(&self, world_id: &str) -> ClientResult<WorldSummary> {
        self.get_json(&format!("/api/worlds/{}", encode_segment(world_id)?))
    }

    pub fn submit(&self, world_id: &str, request: &SubmitRequest) -> ClientResult<SubmitOutcome> {
        self.post_json(
            &format!("/api/worlds/{}/submit", encode_segment(world_id)?),
            request,
        )
    }

    pub fn submit_branch(
        &self,
        world_id: &str,
        branch_id: &str,
        request: &SubmitRequest,
    ) -> ClientResult<SubmitOutcome> {
        self.post_json(
            &format!(
                "/api/worlds/{}/submit/{}",
                encode_segment(world_id)?,
                encode_segment(branch_id)?
            ),
            request,
        )
    }

    pub fn verify(&self, world_id: &str) -> ClientResult<Value> {
        self.post_json::<Value, Value>(
            &format!("/api/worlds/{}/verify", encode_segment(world_id)?),
            &Value::Null,
        )
    }

    pub fn metrics(&self) -> ClientResult<StoreMetrics> {
        #[derive(serde::Deserialize)]
        struct Body {
            store: StoreMetrics,
        }
        let body: Body = self.get_json("/api/metrics")?;
        Ok(body.store)
    }

    pub fn metrics_prometheus(&self) -> ClientResult<String> {
        self.request("GET", "/metrics", None)
    }

    pub fn get_json<T: DeserializeOwned>(&self, path: &str) -> ClientResult<T> {
        let body = self.request("GET", path, None)?;
        Ok(serde_json::from_str(&body)?)
    }

    pub fn post_json<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> ClientResult<T> {
        let payload = serde_json::to_vec(body)?;
        let response = self.request("POST", path, Some(&payload))?;
        Ok(serde_json::from_str(&response)?)
    }

    fn request(&self, method: &str, path: &str, body: Option<&[u8]>) -> ClientResult<String> {
        if !path.starts_with('/') {
            return Err(ClientError::InvalidBase(
                "request path must start with '/'".into(),
            ));
        }
        let mut stream = TcpStream::connect((self.endpoint.host.as_str(), self.endpoint.port))?;
        stream.set_read_timeout(Some(std::time::Duration::from_secs(30)))?;
        stream.set_write_timeout(Some(std::time::Duration::from_secs(30)))?;
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}:{}\r\nAccept: application/json, text/plain\r\nConnection: close\r\n",
            self.endpoint.host, self.endpoint.port
        );
        if let Some(body) = body {
            request.push_str("Content-Type: application/json\r\n");
            request.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        request.push_str("\r\n");
        stream.write_all(request.as_bytes())?;
        if let Some(body) = body {
            stream.write_all(body)?;
        }
        stream.flush()?;
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes)?;
        let (status, response_body) = parse_response(&bytes)?;
        let text = String::from_utf8_lossy(&response_body).into_owned();
        if !(200..300).contains(&status) {
            return Err(ClientError::Status {
                status,
                body: text.chars().take(4096).collect(),
            });
        }
        Ok(text)
    }
}

fn encode_segment(value: &str) -> ClientResult<String> {
    if value.is_empty()
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
    {
        return Err(ClientError::InvalidBase(format!(
            "invalid identifier '{value}'"
        )));
    }
    Ok(value.to_string())
}

fn parse_response(bytes: &[u8]) -> ClientResult<(u16, Vec<u8>)> {
    let split = bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| ClientError::Protocol("missing header terminator".into()))?;
    let head = std::str::from_utf8(&bytes[..split])
        .map_err(|_| ClientError::Protocol("headers are not UTF-8".into()))?;
    let mut lines = head.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| ClientError::Protocol("missing status line".into()))?;
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or_default();
    if !version.starts_with("HTTP/") {
        return Err(ClientError::Protocol(format!(
            "unsupported status line '{status_line}'"
        )));
    }
    let status = parts
        .next()
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| ClientError::Protocol("invalid status code".into()))?;
    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        match name.trim().to_ascii_lowercase().as_str() {
            "content-length" => {
                content_length = value.trim().parse::<usize>().ok();
            }
            "transfer-encoding" => {
                chunked = value
                    .split(',')
                    .any(|part| part.trim().eq_ignore_ascii_case("chunked"));
            }
            _ => {}
        }
    }
    let rest = &bytes[split + 4..];
    let body = if chunked {
        decode_chunked(rest)?
    } else if let Some(length) = content_length {
        if rest.len() < length {
            return Err(ClientError::Protocol(format!(
                "body truncated: expected {length}, got {}",
                rest.len()
            )));
        }
        rest[..length].to_vec()
    } else {
        rest.to_vec()
    };
    Ok((status, body))
}

fn decode_chunked(mut bytes: &[u8]) -> ClientResult<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = bytes
            .windows(2)
            .position(|window| window == b"\r\n")
            .ok_or_else(|| ClientError::Protocol("chunk size line is truncated".into()))?;
        let size_text = std::str::from_utf8(&bytes[..line_end])
            .map_err(|_| ClientError::Protocol("chunk size is not ASCII".into()))?;
        let size_text = size_text.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| ClientError::Protocol(format!("invalid chunk size '{size_text}'")))?;
        bytes = &bytes[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if bytes.len() < size + 2 {
            return Err(ClientError::Protocol("chunk body is truncated".into()));
        }
        out.extend_from_slice(&bytes[..size]);
        bytes = &bytes[size + 2..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    fn serve_once(response: &'static str) -> (String, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 4096];
            let read = stream.read(&mut request).unwrap();
            let text = String::from_utf8_lossy(&request[..read]).into_owned();
            stream.write_all(response.as_bytes()).unwrap();
            text
        });
        (address, handle)
    }

    #[test]
    fn parses_endpoints() {
        assert_eq!(
            Endpoint::parse("http://127.0.0.1:8080/").unwrap(),
            Endpoint {
                host: "127.0.0.1".into(),
                port: 8080
            }
        );
        assert_eq!(
            Endpoint::parse("localhost").unwrap(),
            Endpoint {
                host: "localhost".into(),
                port: 80
            }
        );
        assert!(Endpoint::parse("https://example.com").is_err());
        assert!(Endpoint::parse("http://example.com/path").is_err());
    }

    #[test]
    fn get_json_and_error_status() {
        let (address, handle) = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 15\r\n\r\n{\"status\":\"ok\"}",
        );
        let client = Client::new(address).unwrap();
        let body: Value = client.get_json("/health").unwrap();
        assert_eq!(body["status"], "ok");
        let request = handle.join().unwrap();
        assert!(request.starts_with("GET /health HTTP/1.1"));
        assert!(request.contains("Connection: close"));

        let (address, handle) = serve_once(
            "HTTP/1.1 404 Not Found\r\nContent-Length: 13\r\n\r\n{\"error\":404}",
        );
        let client = Client::new(address).unwrap();
        match client.get_json::<Value>("/missing") {
            Err(ClientError::Status { status, body }) => {
                assert_eq!(status, 404);
                assert!(body.contains("error"));
            }
            other => panic!("expected status error, got {other:?}"),
        }
        handle.join().unwrap();
    }

    #[test]
    fn decodes_chunked_bodies() {
        let bytes = b"4\r\n{\"a\"\r\n3\r\n:1}\r\n0\r\n\r\n";
        assert_eq!(decode_chunked(bytes).unwrap(), b"{\"a\":1}");
        assert!(decode_chunked(b"5\r\nshort").is_err());
    }
}
