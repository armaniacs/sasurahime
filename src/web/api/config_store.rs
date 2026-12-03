//! Config store: the hand-written TOML line editor, GET /api/views/config
//! and PUT /api/config (validate step + atomic rename).

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use super::{
    bad_request, conflict, json_body, lock_or_500, opt_bool_field, opt_u32_field,
    opt_u32_or_null_opt, opt_u64_or_null,
};
use crate::web::http::{self, RawRequest, RawResponse, WebError};
use crate::web::AppState;

// Accepted PUT /api/config fields and their ranges:
// logs_keep_days 1..=3650, policy_older_than_days 1..=3650,
// policy_larger_than_mb 1..=1_000_000,
// exclude at most 100 items, each 1..=1024 chars, non-empty.
const CONFIG_FIELDS: &[&str] = &[
    "policy_older_than_days",
    "policy_larger_than_mb",
    "policy_include_manual",
    "trash_mode",
    "logs_keep_days",
    "exclude",
];

pub fn config_version(path: &Path) -> u64 {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(_) => return 0,
    };
    let nanos: u128 = match std::fs::metadata(path).and_then(|m| m.modified()) {
        Ok(t) => t
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        Err(_) => return 0,
    };
    const OFFSET: u64 = 14695981039346656037;
    const PRIME: u64 = 1099511628211;
    let mut hash = OFFSET;
    for b in &bytes {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(PRIME);
    }
    for b in nanos.to_le_bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

pub(super) fn fresh_config(state: &AppState) -> crate::config::Config {
    // WHY re-read here: PUT /api/config writes the file but AppState keeps
    // the startup copy; views and later cleans must see the saved values
    // without a server restart. Falls back to the startup copy when the
    // file is missing or unparsable, never 500s a read view.
    crate::config::Config::load_from_path(&state.deps.config_path)
        .unwrap_or_else(|_| state.deps.config.clone())
}

pub(super) fn handle_views_config(state: &AppState) -> RawResponse {
    let fresh = fresh_config(state);
    let trash_mode = fresh.trash_mode;
    let policy = &fresh.policy;
    http::json(
        200,
        &serde_json::json!({
            "trash_mode": trash_mode,
            "logs_keep_days": fresh.logs_keep_days,
            "policy": {
                "present": policy.present,
                "older_than_days": policy.older_than_days,
                "larger_than_mb": policy.larger_than_mb,
                "include_manual": policy.include_manual,
            },
            "exclude_count": fresh.exclude.len(),
            "config_version": config_version(&state.deps.config_path),
        }),
    )
}

fn toml_string(value: &str) -> Option<String> {
    if value.chars().any(|c| c.is_control()) {
        return None;
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c => out.push(c),
        }
    }
    out.push('"');
    Some(out)
}

fn key_line_matches(line: &str, key: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.starts_with('#') {
        return false;
    }
    let Some((lhs, _)) = trimmed.split_once('=') else {
        return false;
    };
    lhs.trim() == key
}

fn find_key(lines: &[String], section: &str, key: &str) -> Option<usize> {
    let mut current = "";
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            current = trimmed;
        } else if current == section && key_line_matches(line, key) {
            return Some(idx);
        }
    }
    None
}

fn find_section_header(lines: &[String], section: &str) -> Option<usize> {
    lines.iter().position(|l| l.trim() == section)
}

fn first_section_idx(lines: &[String]) -> Option<usize> {
    lines.iter().position(|l| {
        let t = l.trim();
        t.starts_with('[') && t.ends_with(']')
    })
}

fn ensure_top_level(lines: &mut Vec<String>, line: String, key: &str) {
    if find_key(lines, "", key).is_some() {
        return;
    }
    match first_section_idx(lines) {
        Some(idx) => lines.insert(idx, line),
        None => lines.push(line),
    }
}

fn ensure_section_key(lines: &mut Vec<String>, section: &str, line: String, key: &str) {
    if find_key(lines, section, key).is_some() {
        return;
    }
    match find_section_header(lines, section) {
        Some(idx) => lines.insert(idx + 1, line),
        None => {
            if !lines.is_empty() {
                lines.push(String::new());
            }
            lines.push(section.to_string());
            lines.push(line);
        }
    }
}

fn upsert_line(lines: &mut Vec<String>, section: &str, key: &str, value: Option<String>) {
    match value {
        Some(line) => match find_key(lines, section, key) {
            Some(idx) => lines[idx] = line,
            None => {
                if section.is_empty() {
                    ensure_top_level(lines, line, key);
                } else {
                    ensure_section_key(lines, section, line, key);
                }
            }
        },
        None => {
            if let Some(idx) = find_key(lines, section, key) {
                lines.remove(idx);
            }
        }
    }
}

fn exclude_spans_lines(text: &str) -> bool {
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        if let Some((lhs, rhs)) = trimmed.split_once('=') {
            if lhs.trim() == "exclude" && rhs.contains('[') && !rhs.contains(']') {
                return true;
            }
        }
    }
    false
}

pub(super) fn handle_config_put(req: &RawRequest, state: &AppState) -> RawResponse {
    if state.deps.frozen {
        return conflict("frozen_mode");
    }
    let _config_guard = match lock_or_500(state.config_lock.lock()) {
        Ok(g) => g,
        Err(e) => return e,
    };
    let value = match json_body(req) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let version = match value.get("version").and_then(|v| v.as_u64()) {
        Some(v) => v,
        None => return bad_request("invalid_body", "invalid body"),
    };
    let fields = match value.get("fields").and_then(|f| f.as_object()) {
        Some(f) => f.clone(),
        None => return bad_request("invalid_body", "invalid body"),
    };
    let fields_value = serde_json::Value::Object(fields.clone());
    for key in fields.keys() {
        if !CONFIG_FIELDS.contains(&key.as_str()) {
            return bad_request("invalid_field", "invalid field");
        }
    }
    let older_than_days: Option<Option<u32>> =
        match opt_u32_or_null_opt(&fields_value, "policy_older_than_days") {
            Ok(v) => v,
            Err(e) => return e,
        };
    let larger_than_mb: Option<Option<u64>> =
        match opt_u64_or_null(&fields_value, "policy_larger_than_mb") {
            Ok(v) => v,
            Err(e) => return e,
        };
    let policy_include_manual: Option<bool> =
        match opt_bool_field(&fields_value, "policy_include_manual") {
            Ok(v) => v,
            Err(e) => return e,
        };
    let trash_mode: Option<bool> = match opt_bool_field(&fields_value, "trash_mode") {
        Ok(v) => v,
        Err(e) => return e,
    };
    let logs_keep_days: Option<u32> = match opt_u32_field(&fields_value, "logs_keep_days") {
        Ok(v) => v,
        Err(e) => return e,
    };
    let exclude: Option<Vec<String>> = match fields.get("exclude") {
        None => None,
        Some(v) => match v.as_array() {
            Some(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    match item.as_str() {
                        Some(s) => out.push(s.to_string()),
                        None => return bad_request("invalid_body", "invalid body"),
                    }
                }
                Some(out)
            }
            None => return bad_request("invalid_body", "invalid body"),
        },
    };
    if let Some(n) = logs_keep_days {
        if !(1..=3650).contains(&n) {
            return bad_request("invalid_body", "invalid body");
        }
    }
    if let Some(Some(n)) = older_than_days {
        if !(1..=3650).contains(&n) {
            return bad_request("invalid_body", "invalid body");
        }
    }
    if let Some(Some(n)) = larger_than_mb {
        if !(1..=1_000_000).contains(&n) {
            return bad_request("invalid_body", "invalid body");
        }
    }
    if let Some(ref items) = exclude {
        if items.len() > 100 {
            return bad_request("invalid_body", "invalid body");
        }
        for s in items {
            let len = s.chars().count();
            if s.is_empty() || len > 1024 {
                return bad_request("invalid_body", "invalid body");
            }
            if toml_string(s).is_none() {
                return bad_request("invalid_body", "invalid body");
            }
        }
    }
    if config_version(&state.deps.config_path) != version {
        return conflict("config_conflict");
    }
    let current_text = std::fs::read_to_string(&state.deps.config_path).unwrap_or_default();
    if exclude.is_some() && exclude_spans_lines(&current_text) {
        return bad_request("uneditable", "uneditable");
    }
    let mut lines: Vec<String> = if current_text.is_empty() {
        Vec::new()
    } else {
        current_text.lines().map(|l| l.to_string()).collect()
    };
    match older_than_days {
        Some(Some(n)) => upsert_line(
            &mut lines,
            "[policy]",
            "older_than_days",
            Some(format!("older_than_days = {n}")),
        ),
        Some(None) => upsert_line(&mut lines, "[policy]", "older_than_days", None),
        None => {}
    }
    match larger_than_mb {
        Some(Some(n)) => upsert_line(
            &mut lines,
            "[policy]",
            "larger_than_mb",
            Some(format!("larger_than_mb = {n}")),
        ),
        Some(None) => upsert_line(&mut lines, "[policy]", "larger_than_mb", None),
        None => {}
    }
    if let Some(b) = policy_include_manual {
        upsert_line(
            &mut lines,
            "[policy]",
            "include_manual",
            Some(format!("include_manual = {b}")),
        );
    }
    if let Some(b) = trash_mode {
        upsert_line(
            &mut lines,
            "",
            "trash_mode",
            Some(format!("trash_mode = {b}")),
        );
    }
    if let Some(n) = logs_keep_days {
        upsert_line(
            &mut lines,
            "[logs]",
            "keep_days",
            Some(format!("keep_days = {n}")),
        );
    }
    if let Some(items) = exclude {
        let rendered: Option<Vec<String>> = items.iter().map(|s| toml_string(s)).collect();
        let Some(rendered) = rendered else {
            return bad_request("invalid_body", "invalid body");
        };
        let line = format!("exclude = [{}]", rendered.join(", "));
        upsert_line(&mut lines, "", "exclude", Some(line));
    }
    let mut new_text = lines.join("\n");
    if !new_text.is_empty() {
        new_text.push('\n');
    }
    let parent: PathBuf = state
        .deps
        .config_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    if !parent.as_os_str().is_empty() {
        let _ = std::fs::create_dir_all(&parent);
    }
    let validate_path = parent.join(".sasurahime-web-validate.toml");
    if std::fs::write(&validate_path, &new_text).is_err() {
        return http::error_response(WebError::Internal, false);
    }
    let valid = crate::config::Config::load_from_path(&validate_path).is_ok();
    let _ = std::fs::remove_file(&validate_path);
    if !valid {
        return http::error_response(WebError::Internal, false);
    }
    let tmp_path = parent.join(".sasurahime-web-config.tmp");
    if std::fs::write(&tmp_path, &new_text).is_err() {
        return http::error_response(WebError::Internal, false);
    }
    if std::fs::rename(&tmp_path, &state.deps.config_path).is_err() {
        let _ = std::fs::remove_file(&tmp_path);
        return http::error_response(WebError::Internal, false);
    }
    http::json(
        200,
        &serde_json::json!({"config_version": config_version(&state.deps.config_path)}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::api::handle_api;
    use crate::web::api::test_support::*;
    use crate::web::http::HttpMethod;

    #[test]
    fn views_config_reports_version_zero_when_missing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let token = state.token.hex();
        let resp = handle_api(&get("/api/views/config", 8471, &token), &state, 0);
        assert_eq!(resp.status, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["trash_mode"], true);
        assert_eq!(v["config_version"], 0);
    }

    #[test]
    fn config_put_version_mismatch_conflicts() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let token = state.token.hex();
        let body = br#"{"version":999,"fields":{"trash_mode":true}}"#.to_vec();
        let req = RawRequest {
            method: HttpMethod::Put,
            path: "/api/config".to_string(),
            query: String::new(),
            headers: vec![
                ("Host".to_string(), "127.0.0.1:8471".to_string()),
                ("Origin".to_string(), "http://127.0.0.1:8471".to_string()),
                ("X-Sasurahime-Token".to_string(), token),
            ],
            body,
            bound_port: 8471,
        };
        let resp = handle_api(&req, &state, 0);
        assert_eq!(resp.status, 409);
    }

    #[test]
    fn config_put_unknown_field_is_400() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let token = state.token.hex();
        let body = br#"{"version":0,"fields":{"bogus":1}}"#.to_vec();
        let req = RawRequest {
            method: HttpMethod::Put,
            path: "/api/config".to_string(),
            query: String::new(),
            headers: vec![
                ("Host".to_string(), "127.0.0.1:8471".to_string()),
                ("Origin".to_string(), "http://127.0.0.1:8471".to_string()),
                ("X-Sasurahime-Token".to_string(), token),
            ],
            body,
            bound_port: 8471,
        };
        let resp = handle_api(&req, &state, 0);
        assert_eq!(resp.status, 400);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["error"]["code"], "invalid_field");
    }

    #[test]
    fn config_put_rejects_out_of_range() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("config.toml");
        std::fs::write(&path, "trash_mode = true\n").unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.config_path = path.clone();
        let state = test_state_with_deps(deps);
        let hex = state.token.hex();
        let version = config_version(&path);
        let bodies = [
            format!("{{\"version\":{version},\"fields\":{{\"logs_keep_days\":0}}}}"),
            format!("{{\"version\":{version},\"fields\":{{\"logs_keep_days\":3651}}}}"),
            format!("{{\"version\":{version},\"fields\":{{\"policy_older_than_days\":0}}}}"),
            format!("{{\"version\":{version},\"fields\":{{\"policy_larger_than_mb\":1000001}}}}"),
        ];
        for body in &bodies {
            let req = RawRequest {
                method: HttpMethod::Put,
                path: "/api/config".to_string(),
                query: String::new(),
                headers: vec![
                    ("Host".to_string(), "127.0.0.1:8471".to_string()),
                    ("Origin".to_string(), "http://127.0.0.1:8471".to_string()),
                    ("X-Sasurahime-Token".to_string(), hex.clone()),
                ],
                body: body.clone().into_bytes(),
                bound_port: 8471,
            };
            let resp = handle_api(&req, &state, 0);
            assert_eq!(resp.status, 400, "{body:?}");
        }
    }

    #[test]
    fn config_put_rejects_control_chars_in_exclude() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("config.toml");
        std::fs::write(&path, "trash_mode = true\n").unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.config_path = path.clone();
        let state = test_state_with_deps(deps);
        let hex = state.token.hex();
        let version = config_version(&path);
        let body = format!("{{\"version\":{version},\"fields\":{{\"exclude\":[\"a\\nb\"]}}}}")
            .into_bytes();
        let req = RawRequest {
            method: HttpMethod::Put,
            path: "/api/config".to_string(),
            query: String::new(),
            headers: vec![
                ("Host".to_string(), "127.0.0.1:8471".to_string()),
                ("Origin".to_string(), "http://127.0.0.1:8471".to_string()),
                ("X-Sasurahime-Token".to_string(), hex),
            ],
            body,
            bound_port: 8471,
        };
        let resp = handle_api(&req, &state, 0);
        assert_eq!(resp.status, 400);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["error"]["code"], "invalid_body");
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text, "trash_mode = true\n");
    }

    #[test]
    fn config_put_roundtrip_writes_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("config.toml");
        std::fs::write(&path, "trash_mode = true\n").unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.config_path = path.clone();
        let state = test_state_with_deps(deps);
        let hex = state.token.hex();
        let version = config_version(&path);
        let body =
            format!("{{\"version\":{version},\"fields\":{{\"logs_keep_days\":30}}}}").into_bytes();
        let req = RawRequest {
            method: HttpMethod::Put,
            path: "/api/config".to_string(),
            query: String::new(),
            headers: vec![
                ("Host".to_string(), "127.0.0.1:8471".to_string()),
                ("Origin".to_string(), "http://127.0.0.1:8471".to_string()),
                ("X-Sasurahime-Token".to_string(), hex),
            ],
            body,
            bound_port: 8471,
        };
        let resp = handle_api(&req, &state, 0);
        assert_eq!(resp.status, 200);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("keep_days = 30"));
    }

    fn put_config(state: &AppState, body: String) -> RawResponse {
        let req = RawRequest {
            method: HttpMethod::Put,
            path: "/api/config".to_string(),
            query: String::new(),
            headers: vec![
                ("Host".to_string(), "127.0.0.1:8471".to_string()),
                ("Origin".to_string(), "http://127.0.0.1:8471".to_string()),
                ("X-Sasurahime-Token".to_string(), state.token.hex()),
            ],
            body: body.into_bytes(),
            bound_port: 8471,
        };
        handle_api(&req, state, 0)
    }

    #[test]
    fn config_put_multiline_array_for_another_key_is_not_mismatched() {
        // A multi-line array belonging to a different top-level key spans
        // several lines. find_key must only match a line whose left-hand
        // side is exactly the requested key, so the array's element lines
        // (inline tables, quoted strings) must never be rewritten, and the
        // upserted keys must land outside the array.
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("config.toml");
        std::fs::write(
            &path,
            "notes = [\n  { keep_days = 5, text = \"trash_mode = false\" },\n]\n\n[[custom]]\nname = \"a\"\npath = \"/tmp/a\"\n",
        )
        .unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.config_path = path.clone();
        let state = test_state_with_deps(deps);
        let version = config_version(&path);
        let body = format!(
            "{{\"version\":{version},\"fields\":{{\"trash_mode\":true,\"logs_keep_days\":30}}}}"
        );
        let resp = put_config(&state, body);
        assert_eq!(resp.status, 200, "{resp:?}");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("{ keep_days = 5, text = \"trash_mode = false\" },"),
            "the unrelated multiline array must stay untouched:\n{text}"
        );
        let lines: Vec<&str> = text.lines().collect();
        let arr_close = lines.iter().position(|l| *l == "]").unwrap();
        let trash = lines
            .iter()
            .position(|l| *l == "trash_mode = true")
            .unwrap();
        let custom = lines.iter().position(|l| *l == "[[custom]]").unwrap();
        assert!(
            arr_close < trash && trash < custom,
            "trash_mode must be inserted at the top level, not inside the array:\n{text}"
        );
        let logs = lines.iter().position(|l| *l == "[logs]").unwrap();
        let keep = lines.iter().position(|l| *l == "keep_days = 30").unwrap();
        assert!(logs < keep, "keep_days must land in [logs]:\n{text}");
        let cfg = crate::config::Config::load_from_path(&path).unwrap();
        assert!(cfg.trash_mode);
        assert_eq!(cfg.logs_keep_days, 30);
    }

    #[test]
    fn config_put_multiline_string_content_is_not_matched() {
        // Inside [logs], a multi-line string can contain lines that look
        // like key = value. The section-scoped lookup must rewrite the real
        // key line (the one before the string) and never the string's
        // content, and the top-level lookup must not match inside the
        // string because the active section is [logs].
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("config.toml");
        std::fs::write(
            &path,
            "[logs]\nkeep_days = 7\nbanner = \"\"\"\ntrash_mode = true\nkeep_days = 99\n\"\"\"\n",
        )
        .unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.config_path = path.clone();
        let state = test_state_with_deps(deps);
        let version = config_version(&path);
        let body = format!(
            "{{\"version\":{version},\"fields\":{{\"trash_mode\":true,\"logs_keep_days\":30}}}}"
        );
        let resp = put_config(&state, body);
        assert_eq!(resp.status, 200, "{resp:?}");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("trash_mode = true\nkeep_days = 99"),
            "multiline string content must stay untouched:\n{text}"
        );
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[0], "trash_mode = true",
            "inserted before [logs]:\n{text}"
        );
        assert_eq!(
            lines.iter().filter(|l| **l == "keep_days = 30").count(),
            1,
            "only the real key line is rewritten:\n{text}"
        );
        assert!(
            !lines.contains(&"keep_days = 7"),
            "the real key line must be replaced:\n{text}"
        );
        let cfg = crate::config::Config::load_from_path(&path).unwrap();
        assert!(cfg.trash_mode);
        assert_eq!(cfg.logs_keep_days, 30);
    }

    #[test]
    fn config_put_rejects_multiline_exclude_span_but_skips_comments() {
        // An unterminated "exclude = [" opens a multi-line array the line
        // editor cannot safely rewrite, so a PUT that would rewrite exclude
        // must refuse with "uneditable" and leave the file alone. A
        // commented-out bracket line is not a span (comment lines are
        // skipped by both exclude_spans_lines and key_line_matches) and
        // must not block the edit.
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("config.toml");
        std::fs::write(&path, "trash_mode = true\nexclude = [\n  \"a\",\n]\n").unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.config_path = path.clone();
        let state = test_state_with_deps(deps);
        let version = config_version(&path);
        let body = format!("{{\"version\":{version},\"fields\":{{\"exclude\":[\"x\"]}}}}");
        let resp = put_config(&state, body);
        assert_eq!(resp.status, 400);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["error"]["code"], "uneditable");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "trash_mode = true\nexclude = [\n  \"a\",\n]\n"
        );

        std::fs::write(&path, "trash_mode = true\n# exclude = [\n").unwrap();
        let version = config_version(&path);
        let body = format!("{{\"version\":{version},\"fields\":{{\"exclude\":[\"x\"]}}}}");
        let resp = put_config(&state, body);
        assert_eq!(resp.status, 200, "{resp:?}");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# exclude = ["), "{text}");
        assert!(text.contains("exclude = [\"x\"]"), "{text}");
    }
}
