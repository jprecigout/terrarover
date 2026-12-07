//! Minimal HTTP/1.1 for the browser client: request head parsing, routing,
//! WebSocket upgrade checks and responses (ADR 0015 § 1, § 9).
//!
//! Pure functions over byte buffers: no socket here, everything is tested
//! without network. Only `GET` exists; bodies are never read.

use std::collections::HashMap;

use tungstenite::handshake::derive_accept_key;

use super::site::{StaticFile, StaticSite};
use terrarover_trp::wire::Channel;

/// Largest number of headers accepted in one request.
const MAX_HEADERS: usize = 32;

/// Parsed request head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RequestHead {
    /// Method, e.g. `GET`.
    pub method: String,
    /// Path without the query string.
    pub path: String,
    /// Headers, names in lower case; `Host` and `Origin` may not repeat
    /// (refused at parsing), other repeated headers keep their last value.
    pub headers: HashMap<String, String>,
}

impl RequestHead {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }

    /// Whether a comma-separated header contains `token` (case-insensitive).
    fn header_has_token(&self, name: &str, token: &str) -> bool {
        self.header(name).is_some_and(|value| {
            value
                .split(',')
                .any(|part| part.trim().eq_ignore_ascii_case(token))
        })
    }
}

/// Why a request head is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeadError {
    /// Not valid HTTP/1.1, too large, or with a repeated `Host`/`Origin`.
    Malformed,
    /// Bytes follow the head (a `GET` has no body; a WebSocket client waits
    /// for the `101` before sending frames).
    TrailingBytes,
}

/// Parses `buffer`: `Ok(None)` while the head is incomplete.
pub(crate) fn parse_head(buffer: &[u8]) -> Result<Option<RequestHead>, HeadError> {
    let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut request = httparse::Request::new(&mut headers);
    let length = match request.parse(buffer) {
        Ok(httparse::Status::Complete(length)) => length,
        Ok(httparse::Status::Partial) => return Ok(None),
        Err(_) => return Err(HeadError::Malformed),
    };
    if length != buffer.len() {
        return Err(HeadError::TrailingBytes);
    }
    // HTTP/1.1 only: the WebSocket upgrade requires it (RFC 6455 § 4.1).
    let (Some(method), Some(target), Some(1)) = (request.method, request.path, request.version)
    else {
        return Err(HeadError::Malformed);
    };
    let path = target.split('?').next().unwrap_or(target).to_owned();
    let mut headers = HashMap::new();
    for header in request.headers.iter() {
        let name = header.name.to_ascii_lowercase();
        let value = String::from_utf8_lossy(header.value).trim().to_owned();
        // Two `Host` or `Origin` headers would make the origin check
        // ambiguous.
        let unique = name == "host" || name == "origin";
        if headers.insert(name, value).is_some() && unique {
            return Err(HeadError::Malformed);
        }
    }
    Ok(Some(RequestHead {
        method: method.to_owned(),
        path,
        headers,
    }))
}

/// What to do with a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Route<'a> {
    /// Serve this static file.
    File(&'a StaticFile),
    /// Switch to WebSocket for a TRP session; the `101` answer is given.
    Upgrade {
        /// Session kind of the path.
        channel: Channel,
        /// Complete `101 Switching Protocols` response.
        response: Vec<u8>,
    },
    /// Refuse with this complete response.
    Reject(Vec<u8>),
}

/// Routes a request: static file, WebSocket upgrade, or refusal.
pub(crate) fn route<'a>(head: &RequestHead, site: &'a StaticSite) -> Route<'a> {
    if head.method != "GET" {
        return Route::Reject(error_response(405, "Method Not Allowed"));
    }
    let channel = match head.path.as_str() {
        "/trp/control" => Some(Channel::Control),
        "/trp/video" => Some(Channel::Video),
        _ => None,
    };
    if let Some(channel) = channel {
        return upgrade(head, channel);
    }
    let path = if head.path == "/" {
        "/index.html"
    } else {
        head.path.as_str()
    };
    match site.get(path) {
        Some(file) => Route::File(file),
        None => Route::Reject(error_response(404, "Not Found")),
    }
}

/// Whether `key` is a valid `Sec-WebSocket-Key`: 16 bytes in base64, i.e.
/// 22 base64 characters and `==` (RFC 6455 § 4.2.1).
fn valid_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    bytes.len() == 24
        && bytes.ends_with(b"==")
        && bytes[..22]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'+' || *byte == b'/')
}

/// Checks a WebSocket upgrade (RFC 6455 § 4.2.1) and its origin.
fn upgrade(head: &RequestHead, channel: Channel) -> Route<'static> {
    let valid = head.header_has_token("upgrade", "websocket")
        && head.header_has_token("connection", "upgrade");
    let Some(key) = head
        .header("sec-websocket-key")
        .filter(|key| valid && valid_key(key))
    else {
        return Route::Reject(error_response(400, "Bad Request"));
    };
    if head.header("sec-websocket-version") != Some("13") {
        // RFC 6455 § 4.4: tell the client which version is supported.
        return Route::Reject(response_with(
            426,
            "Upgrade Required",
            "Sec-WebSocket-Version: 13\r\n",
        ));
    }
    // Browsers always send `Origin` with a WebSocket. Only the page served by
    // the rover itself may open a session: another site visited by the user
    // cannot make the browser connect (cross-site WebSocket hijacking). The
    // PSK is still required; this only removes an avenue.
    let same_origin = match (head.header("origin"), head.header("host")) {
        (Some(origin), Some(host)) => origin.eq_ignore_ascii_case(&format!("https://{host}")),
        _ => false,
    };
    if !same_origin {
        return Route::Reject(error_response(403, "Forbidden"));
    }
    let accept = derive_accept_key(key.as_bytes());
    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {accept}\r\n\r\n"
    )
    .into_bytes();
    Route::Upgrade { channel, response }
}

/// Security headers of every page: the page may only load its own scripts
/// and WebAssembly, and only talk to the rover.
const SECURITY_HEADERS: &str = "Content-Security-Policy: default-src 'self'; \
     script-src 'self' 'wasm-unsafe-eval'; connect-src 'self'; \
     img-src 'self' blob:; frame-ancestors 'none'; base-uri 'none'; \
     form-action 'none'\r\n\
     X-Content-Type-Options: nosniff\r\n\
     Referrer-Policy: no-referrer\r\n\
     Cache-Control: no-store\r\n";

/// Complete `200` response for a static file.
pub(crate) fn file_response(content_type: &str, body: &[u8]) -> Vec<u8> {
    full_response(200, "OK", content_type, "", body)
}

/// Complete error response with a short text body.
pub(crate) fn error_response(status: u16, reason: &str) -> Vec<u8> {
    response_with(status, reason, "")
}

/// Error response with extra header lines (each ending with CRLF).
fn response_with(status: u16, reason: &str, extra_headers: &str) -> Vec<u8> {
    full_response(
        status,
        reason,
        "text/plain; charset=utf-8",
        extra_headers,
        reason.as_bytes(),
    )
}

/// Complete response; the connection is closed after it.
fn full_response(
    status: u16,
    reason: &str,
    content_type: &str,
    extra_headers: &str,
    body: &[u8],
) -> Vec<u8> {
    let mut bytes = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         {extra_headers}\
         {SECURITY_HEADERS}\
         Connection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(text: &str) -> RequestHead {
        parse_head(text.as_bytes()).unwrap().unwrap()
    }

    fn upgrade_request(path: &str, origin: &str) -> RequestHead {
        head(&format!(
            "GET {path} HTTP/1.1\r\nHost: rover.local:8443\r\nUpgrade: websocket\r\n\
             Connection: keep-alive, Upgrade\r\nSec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nOrigin: {origin}\r\n\r\n"
        ))
    }

    #[test]
    fn incomplete_head_waits_and_trailing_bytes_are_refused() {
        assert_eq!(parse_head(b"GET / HTTP/1.1\r\nHost: a"), Ok(None));
        assert_eq!(
            parse_head(b"GET / HTTP/1.1\r\n\r\nextra"),
            Err(HeadError::TrailingBytes)
        );
        assert_eq!(
            parse_head(b"\x00\x01garbage\r\n\r\n"),
            Err(HeadError::Malformed)
        );
    }

    #[test]
    fn version_duplicates_and_header_count_are_checked() {
        assert_eq!(
            parse_head(b"GET / HTTP/1.0\r\n\r\n"),
            Err(HeadError::Malformed)
        );
        assert_eq!(
            parse_head(b"GET / HTTP/1.1\r\nHost: a\r\nHost: b\r\n\r\n"),
            Err(HeadError::Malformed)
        );
        let many: String = (0..40).map(|index| format!("X-{index}: y\r\n")).collect();
        assert_eq!(
            parse_head(format!("GET / HTTP/1.1\r\n{many}\r\n").as_bytes()),
            Err(HeadError::Malformed)
        );
    }

    #[test]
    fn websocket_key_and_version_are_checked() {
        let site = StaticSite::placeholder();
        let mut bad_key = upgrade_request("/trp/control", "https://rover.local:8443");
        bad_key
            .headers
            .insert("sec-websocket-key".to_owned(), "short".to_owned());
        assert!(matches!(
            route(&bad_key, &site),
            Route::Reject(response) if response.starts_with(b"HTTP/1.1 400")
        ));
        let mut old = upgrade_request("/trp/control", "https://rover.local:8443");
        old.headers
            .insert("sec-websocket-version".to_owned(), "8".to_owned());
        let Route::Reject(response) = route(&old, &site) else {
            panic!("old version accepted");
        };
        let text = String::from_utf8(response).unwrap();
        assert!(text.starts_with("HTTP/1.1 426"));
        assert!(text.contains("Sec-WebSocket-Version: 13\r\n"));
    }

    #[test]
    fn static_files_and_unknown_paths() {
        let site = StaticSite::placeholder();
        assert_eq!(
            route(&head("GET /?x=1 HTTP/1.1\r\n\r\n"), &site),
            Route::File(site.get("/index.html").unwrap())
        );
        assert!(matches!(
            route(&head("GET /nope HTTP/1.1\r\n\r\n"), &site),
            Route::Reject(response) if response.starts_with(b"HTTP/1.1 404")
        ));
        assert!(matches!(
            route(&head("POST / HTTP/1.1\r\n\r\n"), &site),
            Route::Reject(response) if response.starts_with(b"HTTP/1.1 405")
        ));
    }

    #[test]
    fn valid_upgrade_gets_the_rfc_accept_key() {
        let site = StaticSite::placeholder();
        let Route::Upgrade { channel, response } = route(
            &upgrade_request("/trp/video", "https://rover.local:8443"),
            &site,
        ) else {
            panic!("upgrade refused");
        };
        assert_eq!(channel, Channel::Video);
        let text = String::from_utf8(response).unwrap();
        assert!(text.starts_with("HTTP/1.1 101"));
        // Example of RFC 6455 § 1.3.
        assert!(text.contains("Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n"));
    }

    #[test]
    fn foreign_origin_or_bad_upgrade_is_refused() {
        let site = StaticSite::placeholder();
        assert!(matches!(
            route(&upgrade_request("/trp/control", "https://evil.example"), &site),
            Route::Reject(response) if response.starts_with(b"HTTP/1.1 403")
        ));
        let mut no_key = upgrade_request("/trp/control", "https://rover.local:8443");
        no_key.headers.remove("sec-websocket-key");
        assert!(matches!(
            route(&no_key, &site),
            Route::Reject(response) if response.starts_with(b"HTTP/1.1 400")
        ));
    }

    #[test]
    fn responses_carry_length_and_security_headers() {
        let text = String::from_utf8(file_response("text/html", b"hello")).unwrap();
        assert!(text.contains("Content-Length: 5\r\n"));
        assert!(text.contains("Content-Security-Policy: default-src 'self'"));
        assert!(text.contains("Cache-Control: no-store\r\n"));
        assert!(text.ends_with("\r\n\r\nhello"));
    }
}
