//! Query-string and export-format parsing for GET export routes.

use crate::web::http::hex_val;
use crate::web::http::WebError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Csv,
    Json,
    Html,
}

fn decode_component(s: &str) -> String {
    let mut out: Vec<u8> = Vec::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => match (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push((h << 4) | l);
                    i += 3;
                }
                _ => {
                    out.push(b'%');
                    i += 1;
                }
            },
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_query(q: &str) -> Vec<(String, String)> {
    if q.is_empty() {
        return Vec::new();
    }
    let mut pairs = Vec::new();
    for segment in q.split('&') {
        if segment.is_empty() {
            continue;
        }
        match segment.find('=') {
            Some(idx) => {
                let (k, v) = segment.split_at(idx);
                pairs.push((decode_component(k), decode_component(&v[1..])));
            }
            None => {
                pairs.push((decode_component(segment), String::new()));
            }
        }
    }
    pairs
}

pub fn lookup<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

pub fn parse_format(q: &str) -> Result<ExportFormat, WebError> {
    let pairs = parse_query(q);
    match lookup(&pairs, "format") {
        Some("csv") => Ok(ExportFormat::Csv),
        Some("json") => Ok(ExportFormat::Json),
        Some("html") => Ok(ExportFormat::Html),
        _ => Err(WebError::BadRequest {
            code: "invalid_format",
            message: "invalid format".to_string(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_query_yields_no_pairs() {
        assert!(parse_query("").is_empty());
    }

    #[test]
    fn splits_on_first_equals() {
        let pairs = parse_query("a=b=c");
        assert_eq!(pairs, vec![("a".to_string(), "b=c".to_string())]);
    }

    #[test]
    fn missing_value_is_empty_string() {
        let pairs = parse_query("flag");
        assert_eq!(pairs, vec![("flag".to_string(), String::new())]);
    }

    #[test]
    fn percent_and_plus_decoding() {
        let pairs = parse_query("name=hello+world&path=%2Ftmp%2Fa%20b");
        assert_eq!(lookup(&pairs, "name"), Some("hello world"));
        assert_eq!(lookup(&pairs, "path"), Some("/tmp/a b"));
    }

    #[test]
    fn invalid_percent_kept_literal() {
        let pairs = parse_query("v=%zz&q=%2");
        assert_eq!(lookup(&pairs, "v"), Some("%zz"));
        assert_eq!(lookup(&pairs, "q"), Some("%2"));
    }

    #[test]
    fn lookup_missing_returns_none() {
        let pairs = parse_query("a=1");
        assert_eq!(lookup(&pairs, "b"), None);
    }

    #[test]
    fn format_valid_values() {
        assert!(matches!(parse_format("format=csv"), Ok(ExportFormat::Csv)));
        assert!(matches!(
            parse_format("format=json"),
            Ok(ExportFormat::Json)
        ));
        assert!(matches!(
            parse_format("format=html"),
            Ok(ExportFormat::Html)
        ));
    }

    #[test]
    fn format_missing_or_unknown_rejected() {
        let err = parse_format("").unwrap_err();
        assert!(matches!(
            err,
            WebError::BadRequest {
                code: "invalid_format",
                ..
            }
        ));
        let err = parse_format("format=xml").unwrap_err();
        assert!(matches!(
            err,
            WebError::BadRequest {
                code: "invalid_format",
                ..
            }
        ));
        let err = parse_format("other=1").unwrap_err();
        assert!(matches!(
            err,
            WebError::BadRequest {
                code: "invalid_format",
                ..
            }
        ));
    }

    #[test]
    fn format_with_extra_params() {
        assert!(matches!(
            parse_format("a=1&format=json&b=2"),
            Ok(ExportFormat::Json)
        ));
    }
}
