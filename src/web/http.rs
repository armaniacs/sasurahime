//! HTTP primitives: method/path/body parsing, JSON/text responses, bearer/host checks.

use std::fmt::Write as _;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
    Put,
    Head,
    Other,
}

pub fn parse_method(s: &str) -> HttpMethod {
    match s {
        "GET" => HttpMethod::Get,
        "POST" => HttpMethod::Post,
        "PUT" => HttpMethod::Put,
        "HEAD" => HttpMethod::Head,
        _ => HttpMethod::Other,
    }
}

#[derive(Debug)]
pub struct RawRequest {
    pub method: HttpMethod,
    pub path: String,
    pub query: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub bound_port: u16,
}

#[derive(Debug)]
pub struct RawResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

fn base_headers(content_type: Option<&'static str>, body_len: usize) -> Vec<(String, String)> {
    let mut headers = security_headers();
    if let Some(ct) = content_type {
        headers.push(("Content-Type".to_string(), ct.to_string()));
    }
    let mut len = String::new();
    let _ = write!(len, "{body_len}");
    headers.push(("Content-Length".to_string(), len));
    headers
}

pub fn json(status: u16, value: &serde_json::Value) -> RawResponse {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    let headers = base_headers(Some("application/json; charset=utf-8"), body.len());
    RawResponse {
        status,
        headers,
        body,
    }
}

pub fn html(status: u16, body: String) -> RawResponse {
    text(status, body, "text/html; charset=utf-8")
}

pub(crate) fn hex_val(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

pub fn text(status: u16, body: String, content_type: &'static str) -> RawResponse {
    let bytes = body.into_bytes();
    let headers = base_headers(Some(content_type), bytes.len());
    RawResponse {
        status,
        headers,
        body: bytes,
    }
}

pub fn empty(status: u16) -> RawResponse {
    let headers = base_headers(None, 0);
    RawResponse {
        status,
        headers,
        body: Vec::new(),
    }
}

#[derive(Debug)]
pub enum WebError {
    Unauthorized { code: &'static str },
    ForbiddenHost,
    ForbiddenOrigin,
    BadRequest { code: &'static str, message: String },
    NotFound,
    Conflict { code: &'static str },
    Frozen,
    TooManyStreams,
    PayloadTooLarge,
    Internal,
}

fn status_and_body(err: &WebError) -> (u16, &'static str, String) {
    match err {
        WebError::Unauthorized { code } => (401, code, (*code).to_string()),
        WebError::ForbiddenHost => (403, "forbidden_host", "forbidden host".to_string()),
        WebError::ForbiddenOrigin => (403, "forbidden_origin", "forbidden origin".to_string()),
        WebError::BadRequest { code, message } => (400, code, message.clone()),
        WebError::NotFound => (404, "not_found", "not found".to_string()),
        WebError::Conflict { code } => (409, code, (*code).to_string()),
        WebError::Frozen => (409, "frozen", "frozen".to_string()),
        WebError::TooManyStreams => (429, "too_many_streams", "too many streams".to_string()),
        WebError::PayloadTooLarge => (413, "payload_too_large", "payload too large".to_string()),
        WebError::Internal => (500, "internal", "internal server error".to_string()),
    }
}

pub fn error_response(err: WebError, head_only: bool) -> RawResponse {
    let (status, code, message) = status_and_body(&err);
    if head_only {
        return empty(status);
    }
    let value = serde_json::json!({"error": {"code": code, "message": message}});
    json(status, &value)
}

fn matching_values<'a>(headers: &'a [(String, String)], name: &str) -> Vec<&'a str> {
    headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
        .collect()
}

pub fn check_host(headers: &[(String, String)], bound_port: u16) -> Result<(), WebError> {
    let values = matching_values(headers, "host");
    if values.len() != 1 {
        return Err(WebError::ForbiddenHost);
    }
    let expected = format!("127.0.0.1:{bound_port}");
    if values[0] != expected {
        return Err(WebError::ForbiddenHost);
    }
    Ok(())
}

pub fn check_origin(
    method: &HttpMethod,
    headers: &[(String, String)],
    bound_port: u16,
) -> Result<(), WebError> {
    match method {
        HttpMethod::Post | HttpMethod::Put => {
            let values = matching_values(headers, "origin");
            if values.len() != 1 {
                return Err(WebError::ForbiddenOrigin);
            }
            let expected = format!("http://127.0.0.1:{bound_port}");
            if values[0] != expected {
                return Err(WebError::ForbiddenOrigin);
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

pub fn check_body_len(len: usize) -> Result<(), WebError> {
    const LIMIT: usize = 65536;
    if len > LIMIT {
        return Err(WebError::PayloadTooLarge);
    }
    Ok(())
}

pub fn security_headers() -> Vec<(String, String)> {
    vec![
        (
            "Content-Security-Policy".to_string(),
            "default-src 'none'; style-src 'self'; img-src 'self' data:; script-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'".to_string(),
        ),
        ("X-Content-Type-Options".to_string(), "nosniff".to_string()),
        ("Cache-Control".to_string(), "no-store".to_string()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    #[test]
    fn host_exact_match_ok() {
        assert!(check_host(&h(&[("Host", "127.0.0.1:8471")]), 8471).is_ok());
    }

    #[test]
    fn host_case_insensitive_name() {
        assert!(check_host(&h(&[("hOsT", "127.0.0.1:8471")]), 8471).is_ok());
    }

    #[test]
    fn host_port_mismatch_denied() {
        assert!(check_host(&h(&[("Host", "127.0.0.1:9999")]), 8471).is_err());
    }

    #[test]
    fn host_missing_denied() {
        assert!(check_host(&h(&[]), 8471).is_err());
    }

    #[test]
    fn host_duplicate_denied() {
        let headers = h(&[("Host", "127.0.0.1:8471"), ("host", "127.0.0.1:8471")]);
        assert!(check_host(&headers, 8471).is_err());
    }

    #[test]
    fn host_non_loopback_denied() {
        assert!(check_host(&h(&[("Host", "localhost:8471")]), 8471).is_err());
    }

    #[test]
    fn origin_post_requires_exact_origin() {
        let ok = h(&[("Origin", "http://127.0.0.1:8471")]);
        assert!(check_origin(&HttpMethod::Post, &ok, 8471).is_ok());
        let bad = h(&[("Origin", "http://127.0.0.1:9999")]);
        assert!(check_origin(&HttpMethod::Post, &bad, 8471).is_err());
    }

    #[test]
    fn origin_get_is_free() {
        assert!(check_origin(&HttpMethod::Get, &h(&[]), 8471).is_ok());
        assert!(check_origin(&HttpMethod::Head, &h(&[]), 8471).is_ok());
    }

    #[test]
    fn origin_post_missing_or_duplicate_denied() {
        assert!(check_origin(&HttpMethod::Post, &h(&[]), 8471).is_err());
        let dup = h(&[
            ("Origin", "http://127.0.0.1:8471"),
            ("origin", "http://127.0.0.1:8471"),
        ]);
        assert!(check_origin(&HttpMethod::Post, &dup, 8471).is_err());
        assert!(check_origin(&HttpMethod::Put, &h(&[]), 8471).is_err());
    }

    #[test]
    fn body_limit_boundary() {
        assert!(check_body_len(65536).is_ok());
        assert!(check_body_len(65537).is_err());
        assert!(check_body_len(0).is_ok());
    }

    #[test]
    fn envelope_shape_and_statuses() {
        let resp = error_response(WebError::NotFound, false);
        assert_eq!(resp.status, 404);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["error"]["code"], "not_found");
        assert!(v["error"]["message"].is_string());

        let resp = error_response(
            WebError::Unauthorized {
                code: "unauthorized",
            },
            false,
        );
        assert_eq!(resp.status, 401);
        let resp = error_response(WebError::ForbiddenHost, false);
        assert_eq!(resp.status, 403);
        let resp = error_response(WebError::ForbiddenOrigin, false);
        assert_eq!(resp.status, 403);
        let resp = error_response(
            WebError::BadRequest {
                code: "invalid_format",
                message: "invalid format".to_string(),
            },
            false,
        );
        assert_eq!(resp.status, 400);
        let resp = error_response(WebError::Conflict { code: "busy" }, false);
        assert_eq!(resp.status, 409);
        let resp = error_response(WebError::Frozen, false);
        assert_eq!(resp.status, 409);
        let resp = error_response(WebError::TooManyStreams, false);
        assert_eq!(resp.status, 429);
        let resp = error_response(WebError::PayloadTooLarge, false);
        assert_eq!(resp.status, 413);
        let resp = error_response(WebError::Internal, false);
        assert_eq!(resp.status, 500);
    }

    #[test]
    fn internal_message_redacted() {
        let resp = error_response(WebError::Internal, false);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["error"]["message"], "internal server error");
        assert_eq!(v["error"]["code"], "internal");
    }

    #[test]
    fn head_error_has_empty_body() {
        let resp = error_response(WebError::NotFound, true);
        assert_eq!(resp.status, 404);
        assert!(resp.body.is_empty());
    }

    #[test]
    fn parse_method_names() {
        assert_eq!(parse_method("GET"), HttpMethod::Get);
        assert_eq!(parse_method("POST"), HttpMethod::Post);
        assert_eq!(parse_method("PUT"), HttpMethod::Put);
        assert_eq!(parse_method("HEAD"), HttpMethod::Head);
        assert_eq!(parse_method("DELETE"), HttpMethod::Other);
        assert_eq!(parse_method("get"), HttpMethod::Other);
    }

    #[test]
    fn security_headers_present() {
        let headers = security_headers();
        let names: Vec<String> = headers.iter().map(|(k, _)| k.to_lowercase()).collect();
        assert!(names.contains(&"content-security-policy".to_string()));
        assert!(names.contains(&"x-content-type-options".to_string()));
        assert!(names.contains(&"cache-control".to_string()));
    }
}
