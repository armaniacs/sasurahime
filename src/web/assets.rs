//! Embedded frontend bundle: route table, MIME types and dev-dir override.
//!
//! Frontend contract: the browser fetches exactly these paths, no others.
//! GET / -> index page (same body as /index.html)
//! GET /index.html
//! GET /styles.css
//! GET /api.js
//! GET /app.js
//! GET /views.js
//! GET /charts.js
//! GET /i18n.js
//! All are public (no bearer), GET and HEAD only.

use crate::web::http::{self, WebError};

const MIME_HTML: &str = "text/html; charset=utf-8";
const MIME_CSS: &str = "text/css; charset=utf-8";
const MIME_JS: &str = "application/javascript; charset=utf-8";

pub static ASSET_TABLE: &[(&str, &str, &str)] = &[
    ("/", MIME_HTML, "index.html"),
    ("/index.html", MIME_HTML, "index.html"),
    ("/styles.css", MIME_CSS, "styles.css"),
    ("/api.js", MIME_JS, "api.js"),
    ("/app.js", MIME_JS, "app.js"),
    ("/views.js", MIME_JS, "views.js"),
    ("/charts.js", MIME_JS, "charts.js"),
    ("/i18n.js", MIME_JS, "i18n.js"),
];

fn embedded_body(url_path: &str) -> Option<&'static str> {
    match url_path {
        "/" | "/index.html" => Some(include_str!("assets/index.html")),
        "/styles.css" => Some(include_str!("assets/styles.css")),
        "/api.js" => Some(include_str!("assets/api.js")),
        "/app.js" => Some(include_str!("assets/app.js")),
        "/views.js" => Some(include_str!("assets/views.js")),
        "/charts.js" => Some(include_str!("assets/charts.js")),
        "/i18n.js" => Some(include_str!("assets/i18n.js")),
        _ => None,
    }
}

fn lookup(url_path: &str) -> Option<(&'static str, &'static str)> {
    let (_, mime, _) = ASSET_TABLE.iter().find(|(p, _, _)| *p == url_path)?;
    let body = embedded_body(url_path)?;
    Some((mime, body))
}

pub fn asset_bodies() -> Vec<(&'static str, &'static str)> {
    ASSET_TABLE
        .iter()
        .map(|(p, _, _)| (*p, embedded_body(p).unwrap_or("")))
        .collect()
}

fn mime_for(url_path: &str) -> &'static str {
    match url_path {
        "/" | "/index.html" => MIME_HTML,
        "/styles.css" => MIME_CSS,
        _ => MIME_JS,
    }
}

pub fn serve_asset(
    path: &str,
    dev_dir: Option<&std::path::Path>,
) -> Result<http::RawResponse, WebError> {
    if path.contains('\\') || path.contains('\0') {
        return Err(WebError::NotFound);
    }
    for seg in path.split('/') {
        if seg == ".." {
            return Err(WebError::NotFound);
        }
    }
    let entry = ASSET_TABLE.iter().find(|(p, _, _)| *p == path);
    let (_, _, file) = entry.ok_or(WebError::NotFound)?;
    if let Some(dir) = dev_dir {
        let candidate = dir.join(file);
        // WHY canonicalize: a joined path can still escape via symlinks.
        let base = dir.to_path_buf();
        let canonical_base = base.canonicalize().unwrap_or(base);
        let canonical = candidate.canonicalize().map_err(|_| WebError::NotFound)?;
        if !canonical.starts_with(&canonical_base) {
            return Err(WebError::NotFound);
        }
        let bytes = std::fs::read(&canonical).map_err(|_| WebError::NotFound)?;
        let text = String::from_utf8(bytes).map_err(|_| WebError::NotFound)?;
        return Ok(http::text(200, text, mime_for(path)));
    }
    match lookup(path) {
        Some((mime, body)) => Ok(http::text(200, body.to_string(), mime)),
        None => Err(WebError::NotFound),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_allowlisted_paths_resolve() {
        for (path, _, _) in ASSET_TABLE {
            let resp = serve_asset(path, None).unwrap();
            assert_eq!(resp.status, 200, "path {path}");
        }
    }

    #[test]
    fn mime_types_match_suffix() {
        let html = serve_asset("/", None).unwrap();
        assert!(html.headers.iter().any(|(_, v)| v.contains("text/html")));
        let css = serve_asset("/styles.css", None).unwrap();
        assert!(css.headers.iter().any(|(_, v)| v.contains("text/css")));
        let js = serve_asset("/app.js", None).unwrap();
        assert!(js.headers.iter().any(|(_, v)| v.contains("javascript")));
    }

    #[test]
    fn traversal_rejected() {
        assert!(serve_asset("/../etc/passwd", None).is_err());
        assert!(serve_asset("/..", None).is_err());
        assert!(serve_asset("..", None).is_err());
    }

    #[test]
    fn backslash_rejected() {
        assert!(serve_asset("/\\index.html", None).is_err());
        assert!(serve_asset("\\", None).is_err());
    }

    #[test]
    fn unknown_path_is_not_found() {
        assert!(serve_asset("/nope.js", None).is_err());
        assert!(serve_asset("/api.js.map", None).is_err());
    }

    #[test]
    fn dev_dir_serves_file_override() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("app.js"), "console.log(1);").unwrap();
        let resp = serve_asset("/app.js", Some(tmp.path())).unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, b"console.log(1);");
    }

    #[test]
    fn dev_dir_escape_rejected() {
        let tmp = tempfile::TempDir::new().unwrap();
        let outside = tmp.path().join("outside.txt");
        std::fs::write(&outside, "secret").unwrap();
        assert!(serve_asset("/../../outside.txt", Some(tmp.path())).is_err());
    }

    #[test]
    fn dev_dir_non_utf8_is_not_found() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("app.js"), [0xffu8, 0xfeu8]).unwrap();
        assert!(serve_asset("/app.js", Some(tmp.path())).is_err());
    }

    #[test]
    fn dev_dir_missing_file_is_not_found() {
        let tmp = tempfile::TempDir::new().unwrap();
        assert!(serve_asset("/app.js", Some(tmp.path())).is_err());
    }
}
