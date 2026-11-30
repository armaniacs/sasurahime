//! JSON API routes: scan/config/policy views, job lifecycle and exports.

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

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use super::{AppState, ScanSnapshot, WebDeps};
use crate::web::http::{self, HttpMethod, RawRequest, RawResponse, WebError};

fn err(status: u16, code: &str, message: &str) -> RawResponse {
    http::json(
        status,
        &serde_json::json!({"error": {"code": code, "message": message}}),
    )
}

fn bad_request(code: &str, message: &str) -> RawResponse {
    err(400, code, message)
}

fn not_found(code: &str, message: &str) -> RawResponse {
    err(404, code, message)
}

fn conflict(code: &'static str) -> RawResponse {
    http::error_response(WebError::Conflict { code }, false)
}

fn lock_or_500<'a, T>(
    guard: std::sync::LockResult<std::sync::MutexGuard<'a, T>>,
) -> Result<std::sync::MutexGuard<'a, T>, RawResponse> {
    guard.map_err(|_| http::error_response(WebError::Internal, false))
}

fn json_body(req: &RawRequest) -> Result<serde_json::Value, RawResponse> {
    serde_json::from_slice(&req.body).map_err(|_| bad_request("invalid_body", "invalid body"))
}

fn req_str<'a>(value: &'a serde_json::Value, key: &str) -> Result<&'a str, RawResponse> {
    value
        .get(key)
        .and_then(|v| v.as_str())
        .ok_or_else(|| bad_request("invalid_body", "invalid body"))
}

fn req_bool(value: &serde_json::Value, key: &str) -> Result<bool, RawResponse> {
    value
        .get(key)
        .and_then(|v| v.as_bool())
        .ok_or_else(|| bad_request("invalid_body", "invalid body"))
}

fn opt_bool_field(value: &serde_json::Value, key: &str) -> Result<Option<bool>, RawResponse> {
    match value.get(key) {
        None => Ok(None),
        Some(v) => v
            .as_bool()
            .map(Some)
            .ok_or_else(|| bad_request("invalid_body", "invalid body")),
    }
}

fn opt_u32_or_null(value: &serde_json::Value, key: &str) -> Result<Option<u32>, RawResponse> {
    match value.get(key) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(v) => match v.as_u64().and_then(|n| u32::try_from(n).ok()) {
            Some(n) => Ok(Some(n)),
            None => Err(bad_request("invalid_body", "invalid body")),
        },
    }
}

fn opt_u32_or_null_opt(
    value: &serde_json::Value,
    key: &str,
) -> Result<Option<Option<u32>>, RawResponse> {
    match value.get(key) {
        None => Ok(None),
        Some(serde_json::Value::Null) => Ok(Some(None)),
        Some(v) => match v.as_u64().and_then(|n| u32::try_from(n).ok()) {
            Some(n) => Ok(Some(Some(n))),
            None => Err(bad_request("invalid_body", "invalid body")),
        },
    }
}

fn opt_u64_or_null(
    value: &serde_json::Value,
    key: &str,
) -> Result<Option<Option<u64>>, RawResponse> {
    match value.get(key) {
        None => Ok(None),
        Some(serde_json::Value::Null) => Ok(Some(None)),
        Some(v) => match v.as_u64() {
            Some(n) => Ok(Some(Some(n))),
            None => Err(bad_request("invalid_body", "invalid body")),
        },
    }
}

fn opt_u32_field(value: &serde_json::Value, key: &str) -> Result<Option<u32>, RawResponse> {
    match value.get(key) {
        None => Ok(None),
        Some(v) => match v.as_u64().and_then(|n| u32::try_from(n).ok()) {
            Some(n) => Ok(Some(n)),
            None => Err(bad_request("invalid_body", "invalid body")),
        },
    }
}

pub(crate) fn job_id_from(path: &str, suffix: &str) -> Option<u64> {
    let rest = path.strip_prefix("/api/jobs/")?;
    let id_part = if suffix.is_empty() {
        rest
    } else {
        rest.strip_suffix(suffix)?
    };
    if id_part.is_empty() || id_part.contains('/') {
        return None;
    }
    id_part.parse::<u64>().ok()
}

pub fn format_event(kind: &str, data: &str) -> String {
    let single: String = data
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect();
    format!("event: {kind}\ndata: {single}\n\n")
}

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

fn snapshot_array(raw: &str) -> Vec<serde_json::Value> {
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(serde_json::Value::Array(items)) => items,
        _ => Vec::new(),
    }
}

fn snapshot_items(snapshot: &ScanSnapshot) -> Vec<serde_json::Value> {
    snapshot_array(&snapshot.targets_json)
}

fn snapshot_size_map(snapshot: &ScanSnapshot) -> std::collections::HashMap<String, u64> {
    let mut map = std::collections::HashMap::new();
    for item in snapshot_items(snapshot) {
        if let Some(name) = item.get("name").and_then(|n| n.as_str()) {
            let size = item.get("size_bytes").and_then(|s| s.as_u64()).unwrap_or(0);
            map.insert(name.to_string(), size);
        }
    }
    map
}

pub fn refresh_snapshot(deps: &WebDeps, now_secs: u64) -> ScanSnapshot {
    let cleaners = (deps.list_cleaners)();
    let (results, available) = crate::scanner::detect_all(&cleaners);
    let mut risks = std::collections::HashMap::new();
    for &i in &available {
        risks.insert(cleaners[i].name(), cleaners[i].risk());
    }
    let denied = crate::doctor::denied_paths(&deps.home);
    let mut rows: Vec<crate::cleaner::ScanResult> =
        available.iter().map(|&i| results[i].clone()).collect();
    rows.sort_by(|a, b| {
        let ma = match &a.status {
            crate::cleaner::ScanStatus::Pruneable(v) => Some(*v),
            _ => None,
        };
        let mb = match &b.status {
            crate::cleaner::ScanStatus::Pruneable(v) => Some(*v),
            _ => None,
        };
        match (ma, mb) {
            (Some(x), Some(y)) => y.cmp(&x),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }
    });
    // WHY exclude hints from the total: the row stays in targets so Web
    // matches the CLI scan output, but hint bytes are not reclaimable here.
    let total: u64 = rows
        .iter()
        .filter(|r| r.name != "hints")
        .filter_map(|r| match &r.status {
            crate::cleaner::ScanStatus::Pruneable(b) => Some(*b),
            _ => None,
        })
        .sum();
    let doc = crate::scanner::scan_json_document(&rows, total, &risks, &denied);
    let parsed: serde_json::Value = serde_json::from_str(&doc).unwrap_or(serde_json::json!({}));
    let targets_json = parsed
        .get("targets")
        .map(|t| serde_json::to_string(t).unwrap_or_else(|_| "[]".to_string()))
        .unwrap_or_else(|| "[]".to_string());
    let total_bytes = parsed
        .get("total_reclaimable_bytes")
        .and_then(|t| t.as_u64())
        .unwrap_or(total);
    let advisories: Vec<serde_json::Value> = available
        .iter()
        .filter_map(|&i| {
            cleaners[i]
                .advisory()
                .map(|note| serde_json::json!({"target": cleaners[i].name(), "note": note}))
        })
        .collect();
    // CLI の scanner.rs と同一条件・同一文言: hints 行が Pruneable のときだけ
    // 重複注意文を載せる。文言は scanner::HINTS_OVERLAP_NOTE の一括所有。
    let hints_row_shown = rows
        .iter()
        .any(|r| r.name == "hints" && matches!(r.status, crate::cleaner::ScanStatus::Pruneable(_)));
    let notes: Vec<String> = if hints_row_shown {
        vec![crate::scanner::HINTS_OVERLAP_NOTE.to_string()]
    } else {
        Vec::new()
    };
    // CLI の Tip セクションと同一集合 (閾値以上・top5)。detect() 内の集計で
    // 捨てられているのと同じデータを、Web では表示のために保持する。
    let hints_apps: Vec<serde_json::Value> =
        crate::hint::collect_hints(&deps.home, deps.hint_runner.as_ref())
            .iter()
            .map(|h| {
                serde_json::json!({
                    "name": h.entry.display_name,
                    "size_bytes": h.size_bytes,
                    "running": h.running,
                    "commands": h.entry.commands,
                })
            })
            .collect();
    ScanSnapshot {
        targets_json,
        advisories_json: serde_json::to_string(&advisories).unwrap_or_else(|_| "[]".to_string()),
        notes_json: serde_json::to_string(&notes).unwrap_or_else(|_| "[]".to_string()),
        hints_apps_json: serde_json::to_string(&hints_apps).unwrap_or_else(|_| "[]".to_string()),
        total_reclaimable_bytes: total_bytes,
        computed_at_secs: now_secs,
        stale: false,
    }
}

fn csv_needs_formula_escape(cell: &str) -> bool {
    match cell.chars().next() {
        Some('=') | Some('+') | Some('-') | Some('@') => true,
        Some(c) if c.is_whitespace() => true,
        _ => false,
    }
}

fn csv_field(raw: &str) -> String {
    let mut cell = raw.to_string();
    if csv_needs_formula_escape(&cell) {
        cell.insert(0, '\'');
    }
    if cell.contains([',', '"', '\n', '\r']) {
        cell = format!("\"{}\"", cell.replace('"', "\"\""));
    }
    cell
}

fn scan_csv(snapshot: &ScanSnapshot) -> String {
    let mut out = String::from("name,size_bytes,status,risk,estimable\r\n");
    for item in snapshot_items(snapshot) {
        let name = item
            .get("name")
            .and_then(|n| n.as_str())
            .unwrap_or_default();
        let size = item
            .get("size_bytes")
            .and_then(|s| s.as_u64())
            .map(|s| s.to_string())
            .unwrap_or_default();
        let status = item
            .get("status")
            .and_then(|s| s.as_str())
            .unwrap_or_default();
        let risk = item
            .get("risk")
            .and_then(|r| r.as_str())
            .unwrap_or_default();
        let estimable = item
            .get("estimable")
            .and_then(|e| e.as_bool())
            .unwrap_or(false);
        out.push_str(&csv_field(name));
        out.push(',');
        out.push_str(&csv_field(&size));
        out.push(',');
        out.push_str(&csv_field(status));
        out.push(',');
        out.push_str(&csv_field(risk));
        out.push(',');
        out.push_str(if estimable { "true" } else { "false" });
        out.push_str("\r\n");
    }
    out
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(c),
        }
    }
    out
}

fn snapshot_html(snapshot: &ScanSnapshot) -> String {
    let mut rows = String::new();
    for item in snapshot_items(snapshot) {
        let name = escape_html(item.get("name").and_then(|n| n.as_str()).unwrap_or(""));
        let size = item
            .get("size_bytes")
            .and_then(|s| s.as_u64())
            .map(|s| s.to_string())
            .unwrap_or_default();
        let status = escape_html(item.get("status").and_then(|s| s.as_str()).unwrap_or(""));
        let risk = escape_html(item.get("risk").and_then(|r| r.as_str()).unwrap_or(""));
        rows.push_str(&format!(
            "<tr><td>{name}</td><td>{size}</td><td>{status}</td><td>{risk}</td></tr>"
        ));
    }
    let mut sections = String::new();
    let advisories = snapshot_array(&snapshot.advisories_json);
    if !advisories.is_empty() {
        sections.push_str("<h2>Notes</h2><ul>");
        for a in &advisories {
            let target = escape_html(a.get("target").and_then(|t| t.as_str()).unwrap_or(""));
            let note = escape_html(a.get("note").and_then(|n| n.as_str()).unwrap_or(""));
            sections.push_str(&format!("<li><strong>{target}</strong>: {note}</li>"));
        }
        sections.push_str("</ul>");
    }
    let apps = snapshot_array(&snapshot.hints_apps_json);
    if !apps.is_empty() {
        sections.push_str(
            "<h2>Known app hints</h2><table><thead><tr><th>Name</th><th>Size</th>\
             <th>Running</th><th>Commands</th></tr></thead><tbody>",
        );
        for a in &apps {
            let name = escape_html(a.get("name").and_then(|n| n.as_str()).unwrap_or(""));
            let size = a
                .get("size_bytes")
                .and_then(|s| s.as_u64())
                .map(|s| s.to_string())
                .unwrap_or_default();
            let running = if a.get("running").and_then(|r| r.as_bool()).unwrap_or(false) {
                "yes"
            } else {
                "no"
            };
            let cmds = a
                .get("commands")
                .and_then(|c| c.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|c| c.as_str())
                        .map(escape_html)
                        .collect::<Vec<_>>()
                        .join("<br>")
                })
                .unwrap_or_default();
            sections.push_str(&format!(
                "<tr><td>{name}</td><td>{size}</td><td>{running}</td><td>{cmds}</td></tr>"
            ));
        }
        sections.push_str("</tbody></table>");
    }
    format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<title>Snapshot</title><style>table{{border-collapse:collapse}}td,th{{border:1px solid #999;padding:4px 8px}}</style></head>\
<body><h1>Snapshot</h1><p>Total reclaimable: {} bytes</p>\
<table><thead><tr><th>Name</th><th>Size</th><th>Status</th><th>Risk</th></tr></thead>\
<tbody>{rows}</tbody></table>{sections}</body></html>",
        snapshot.total_reclaimable_bytes
    )
}

fn skip_reason_name(reason: crate::unattended::SkipReason) -> &'static str {
    match reason {
        crate::unattended::SkipReason::NeverUnattended(_) => "never_unattended",
        crate::unattended::SkipReason::NeedsOptIn(_) => "needs_opt_in",
        crate::unattended::SkipReason::NeedsExplicitSelection(_) => "needs_explicit_selection",
    }
}

fn handle_exchange(req: &RawRequest, state: &AppState, now_secs: u64) -> RawResponse {
    let value = match json_body(req) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let code = match req_str(&value, "code") {
        Ok(c) => c,
        Err(e) => return e,
    };
    let mut store = match lock_or_500(state.exchange.lock()) {
        Ok(g) => g,
        Err(e) => return e,
    };
    match store.consume(code, now_secs) {
        Ok(token) => http::json(200, &serde_json::json!({"token": token.hex()})),
        Err(e) => http::error_response(e, false),
    }
}

fn handle_views_scan(state: &AppState) -> RawResponse {
    let snapshot = match lock_or_500(state.snapshot.lock()) {
        Ok(g) => g,
        Err(e) => return e,
    };
    let items = snapshot_items(&snapshot);
    http::json(
        200,
        &serde_json::json!({
            "targets": items,
            "total_reclaimable_bytes": snapshot.total_reclaimable_bytes,
            "computed_at_secs": snapshot.computed_at_secs,
            "stale": snapshot.stale,
            "advisories": snapshot_array(&snapshot.advisories_json),
            "notes": snapshot_array(&snapshot.notes_json),
            "hints_apps": snapshot_array(&snapshot.hints_apps_json),
        }),
    )
}

fn handle_views_targets(state: &AppState) -> RawResponse {
    let targets: Vec<serde_json::Value> = state
        .deps
        .target_list
        .iter()
        .map(|(name, description)| serde_json::json!({"name": name, "description": description}))
        .collect();
    http::json(200, &serde_json::json!({"targets": targets}))
}

fn handle_views_history(state: &AppState) -> RawResponse {
    let history_path = crate::history::default_history_dir(&state.deps.home).join("history.json");
    let entries = crate::history::load_history(&history_path);
    let summary = crate::history::compute_stats(&entries);
    let latest: Vec<&crate::history::HistoryEntry> = summary.entries.iter().take(200).collect();
    let mut per_day: BTreeMap<String, u64> = BTreeMap::new();
    for entry in &summary.entries {
        let day = entry
            .timestamp
            .get(..10)
            .unwrap_or(&entry.timestamp)
            .to_string();
        *per_day.entry(day).or_insert(0) += entry.freed_bytes;
    }
    let timeseries: Vec<serde_json::Value> = per_day
        .into_iter()
        .map(|(day, freed_bytes)| serde_json::json!({"day": day, "freed_bytes": freed_bytes}))
        .collect();
    http::json(
        200,
        &serde_json::json!({
            "entries": latest,
            "total_freed": summary.total_freed,
            "run_count": summary.run_count,
            "timeseries": timeseries,
        }),
    )
}

fn handle_views_doctor(state: &AppState) -> RawResponse {
    let denied = crate::doctor::denied_paths(&state.deps.home);
    http::json(200, &serde_json::json!({"denied_paths": denied}))
}

fn handle_views_explore_map() -> RawResponse {
    let patterns: Vec<serde_json::Value> = crate::explorer::MANAGED_PATTERNS
        .iter()
        .map(
            |p| serde_json::json!({"path_pattern": p.path_pattern, "clean_target": p.clean_target}),
        )
        .collect();
    http::json(200, &serde_json::json!({"patterns": patterns}))
}

fn fresh_config(state: &AppState) -> crate::config::Config {
    // WHY re-read here: PUT /api/config writes the file but AppState keeps
    // the startup copy; views and later cleans must see the saved values
    // without a server restart. Falls back to the startup copy when the
    // file is missing or unparsable, never 500s a read view.
    crate::config::Config::load_from_path(&state.deps.config_path)
        .unwrap_or_else(|_| state.deps.config.clone())
}

fn handle_views_config(state: &AppState) -> RawResponse {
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

fn handle_policy_preview(req: &RawRequest, state: &AppState) -> RawResponse {
    let value = match json_body(req) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let older_than_days: Option<u32> = match opt_u32_or_null(&value, "older_than_days") {
        Ok(v) => v,
        Err(e) => return e,
    };
    let larger_than_mb: Option<u64> = match opt_u64_or_null(&value, "larger_than_mb") {
        Ok(Some(v)) => v,
        Ok(None) => None,
        Err(e) => return e,
    };
    let include_manual = match req_bool(&value, "include_manual") {
        Ok(b) => b,
        Err(e) => return e,
    };
    let opts = crate::cleaner::CleanOptions {
        all: false,
        include_manual,
        older_than_days,
        larger_than_mb,
        trash_mode: state.deps.trash_mode,
    };
    let cleaners = (state.deps.list_cleaners)();
    let selection = crate::unattended::UnattendedPolicy::Auto.select(&cleaners, &opts);
    let run: Vec<String> = selection
        .run
        .iter()
        .map(|&(i, _)| cleaners[i].name().to_string())
        .collect();
    let skipped: Vec<serde_json::Value> = selection
        .skipped
        .iter()
        .map(|&(i, reason)| {
            serde_json::json!({"name": cleaners[i].name(), "reason": skip_reason_name(reason)})
        })
        .collect();
    let sizes = match lock_or_500(state.snapshot.lock()) {
        Ok(g) => snapshot_size_map(&g),
        Err(e) => return e,
    };
    let total: u64 = run.iter().map(|n| sizes.get(n).copied().unwrap_or(0)).sum();
    http::json(
        200,
        &serde_json::json!({
            "run": run,
            "skipped": skipped,
            "total_bytes_estimate": total,
        }),
    )
}

/// The one sub-target validation. The source of valid names is the target's
/// own resolution seam — NOT `sub_targets()`, which is top5-truncated for
/// hints and would reject names the clean seam resolves statically (dig 項目 9).
fn sub_is_valid(target: &str, sub: &str, deps: &WebDeps) -> bool {
    if target == "hints" {
        return crate::hint::is_known_hint_name(sub);
    }
    let cleaners = (deps.list_cleaners)();
    cleaners
        .iter()
        .find(|c| c.name() == target)
        .map(|c| c.sub_targets().iter().any(|(name, _)| *name == sub))
        .unwrap_or(false)
}

fn handle_jobs_create(req: &RawRequest, state: &AppState) -> RawResponse {
    if state.deps.frozen {
        return conflict("frozen_mode");
    }
    let value = match json_body(req) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let target = match req_str(&value, "target") {
        Ok(t) => t.to_string(),
        Err(e) => return e,
    };
    if !crate::web::is_web_job_supported_target(&target) {
        return bad_request("unsupported_target", "unsupported target");
    }
    match req_bool(&value, "dry_run") {
        Ok(true) => {}
        _ => return bad_request("invalid_body", "invalid body"),
    };
    let sub: Option<&str> = match value.get("sub") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => Some(s.as_str()),
        Some(_) => return bad_request("invalid_body", "invalid body"),
    };
    if !state.deps.target_list.iter().any(|(n, _)| n == &target) {
        return not_found("unknown_target", "unknown target");
    }
    if let Some(s) = sub {
        if !sub_is_valid(&target, s, &state.deps) {
            return bad_request("unsupported_sub", "unsupported sub-target");
        }
    }
    let id = match lock_or_500(state.jobs.lock()) {
        Ok(mut jobs) => match jobs.submit(&target, sub) {
            Ok(id) => id,
            Err(e) => return http::error_response(e, false),
        },
        Err(e) => return e,
    };
    let reporter = crate::progress::DeepSuppressReporter;
    let outcome = (state.deps.clean_by_name)(&target, sub, true, &reporter);
    match outcome {
        Ok(result) => {
            let freed = result.bytes_freed;
            let skipped = result.skipped.len();
            let mut jobs = match lock_or_500(state.jobs.lock()) {
                Ok(g) => g,
                Err(e) => return e,
            };
            match jobs.get(id) {
                None => return not_found("unknown_job", "unknown job"),
                Some(view) if view.state != "preview" => return conflict("invalid_state"),
                _ => {}
            }
            jobs.set_preview(id, freed, skipped);
            jobs.push_event(
                id,
                format_event("preview", &format!("freed_bytes {freed} skipped {skipped}")),
            );
            http::json(
                202,
                &serde_json::json!({"job_id": id, "preview": {"freed_bytes": freed, "skipped": skipped}}),
            )
        }
        Err(_) => {
            if let Ok(mut jobs) = state.jobs.lock() {
                let _ = jobs.cancel(id);
            }
            http::error_response(WebError::Internal, false)
        }
    }
}

fn handle_jobs_confirm(path: &str, state: &AppState) -> RawResponse {
    if state.deps.frozen {
        return conflict("frozen_mode");
    }
    let id = match job_id_from(path, "/confirm") {
        Some(id) => id,
        None => return not_found("unknown_job", "unknown job"),
    };
    let mut jobs = match lock_or_500(state.jobs.lock()) {
        Ok(g) => g,
        Err(e) => return e,
    };
    match jobs.confirm(id) {
        Ok(()) => http::json(202, &serde_json::json!({"job_id": id})),
        Err(WebError::NotFound) => not_found("unknown_job", "unknown job"),
        Err(e) => http::error_response(e, false),
    }
}

// WHY detached run: confirm only flips state, so the real clean borrows process-lifetime AppState here.
pub fn run_job(state: &AppState, id: u64) {
    let (target, sub) = match state.jobs.lock() {
        Ok(mut jobs) => {
            let (target, sub) = match jobs.get(id) {
                Some(view) => (view.target, view.sub),
                None => return,
            };
            jobs.push_event(id, format_event("started", "running"));
            (target, sub)
        }
        Err(_) => return,
    };
    let reporter = crate::progress::DeepSuppressReporter;
    let outcome = (state.deps.clean_by_name)(&target, sub.as_deref(), false, &reporter);
    if let Ok(mut jobs) = state.jobs.lock() {
        match outcome {
            Ok(result) => {
                let freed = result.bytes_freed;
                let skipped = result.skipped.len();
                jobs.finish(id, freed, skipped, result.uses_trash);
                jobs.push_event(
                    id,
                    format_event("done", &format!("freed_bytes {freed} skipped {skipped}")),
                );
            }
            Err(e) => {
                eprintln!("[web] job {id} clean failed: {e:#}");
                jobs.push_event(id, format_event("error", "clean failed"));
                jobs.finish(id, 0, 0, false);
            }
        }
    }
}

fn handle_jobs_cancel(path: &str, state: &AppState) -> RawResponse {
    let id = match job_id_from(path, "/cancel") {
        Some(id) => id,
        None => return not_found("unknown_job", "unknown job"),
    };
    match lock_or_500(state.jobs.lock()) {
        Ok(mut jobs) => match jobs.cancel(id) {
            // WHY cancel is Preview-only: a Running clean cannot be
            // interrupted mid-call, so Running stays 409 invalid_state.
            Ok(()) => http::json(200, &serde_json::json!({"cancelled": true})),
            Err(WebError::NotFound) => not_found("unknown_job", "unknown job"),
            Err(e) => http::error_response(e, false),
        },
        Err(e) => e,
    }
}

fn handle_jobs_get(path: &str, state: &AppState) -> RawResponse {
    let id = match job_id_from(path, "") {
        Some(id) => id,
        None => return not_found("unknown_job", "unknown job"),
    };
    match lock_or_500(state.jobs.lock()) {
        Ok(jobs) => match jobs.get(id) {
            Some(view) => http::json(200, &serde_json::json!({"job": view})),
            None => not_found("unknown_job", "unknown job"),
        },
        Err(e) => e,
    }
}

fn handle_jobs_events(path: &str, state: &AppState) -> RawResponse {
    let id = match job_id_from(path, "/events") {
        Some(id) => id,
        None => return not_found("unknown_job", "unknown job"),
    };
    match lock_or_500(state.jobs.lock()) {
        Ok(jobs) => match jobs.get(id) {
            Some(view) => {
                let body: String = view.events_tail.concat();
                http::text(200, body, "text/event-stream")
            }
            None => not_found("unknown_job", "unknown job"),
        },
        Err(e) => e,
    }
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

fn handle_config_put(req: &RawRequest, state: &AppState) -> RawResponse {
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

fn handle_export_csv(state: &AppState) -> RawResponse {
    let snapshot = match lock_or_500(state.snapshot.lock()) {
        Ok(g) => g,
        Err(e) => return e,
    };
    http::text(200, scan_csv(&snapshot), "text/csv; charset=utf-8")
}

fn handle_export_json(state: &AppState) -> RawResponse {
    handle_views_scan(state)
}

fn handle_export_html(state: &AppState) -> RawResponse {
    let snapshot = match lock_or_500(state.snapshot.lock()) {
        Ok(g) => g,
        Err(e) => return e,
    };
    http::html(200, snapshot_html(&snapshot))
}

pub fn handle_api(req: &RawRequest, state: &AppState, now_secs: u64) -> RawResponse {
    let head_only = matches!(req.method, HttpMethod::Head);
    let effective = match req.method {
        HttpMethod::Head => HttpMethod::Get,
        HttpMethod::Get => HttpMethod::Get,
        HttpMethod::Post => HttpMethod::Post,
        HttpMethod::Put => HttpMethod::Put,
        HttpMethod::Other => HttpMethod::Other,
    };
    let mut resp = match (&effective, req.path.as_str()) {
        (HttpMethod::Post, "/api/auth/exchange") => handle_exchange(req, state, now_secs),
        (HttpMethod::Get, "/api/views/scan") => handle_views_scan(state),
        (HttpMethod::Post, "/api/views/scan/refresh") => {
            if let Ok(mut snapshot) = state.snapshot.lock() {
                snapshot.stale = true;
            }
            http::json(202, &serde_json::json!({"accepted": true}))
        }
        (HttpMethod::Get, "/api/views/targets") => handle_views_targets(state),
        (HttpMethod::Get, "/api/views/history") => handle_views_history(state),
        (HttpMethod::Get, "/api/views/doctor") => handle_views_doctor(state),
        (HttpMethod::Get, "/api/views/explore-map") => handle_views_explore_map(),
        (HttpMethod::Get, "/api/views/config") => handle_views_config(state),
        (HttpMethod::Get, "/api/export/scan.csv") => handle_export_csv(state),
        (HttpMethod::Get, "/api/export/scan.json") => handle_export_json(state),
        (HttpMethod::Get, "/api/export/snapshot.html") => handle_export_html(state),
        (HttpMethod::Get, "/api/export/scan") => {
            let format = crate::web::query::parse_format(&req.query);
            match format {
                Ok(crate::web::query::ExportFormat::Csv) => handle_export_csv(state),
                Ok(crate::web::query::ExportFormat::Json) => handle_export_json(state),
                Ok(crate::web::query::ExportFormat::Html) => handle_export_html(state),
                Err(e) => http::error_response(e, false),
            }
        }
        (HttpMethod::Post, "/api/policy/preview") => handle_policy_preview(req, state),
        (HttpMethod::Post, "/api/jobs") => handle_jobs_create(req, state),
        (HttpMethod::Get, path) if path.starts_with("/api/jobs/") && path.ends_with("/events") => {
            handle_jobs_events(path, state)
        }
        (HttpMethod::Post, path)
            if path.starts_with("/api/jobs/") && path.ends_with("/confirm") =>
        {
            handle_jobs_confirm(path, state)
        }
        (HttpMethod::Post, path) if path.starts_with("/api/jobs/") && path.ends_with("/cancel") => {
            handle_jobs_cancel(path, state)
        }
        (HttpMethod::Get, path) if path.starts_with("/api/jobs/") => handle_jobs_get(path, state),
        (HttpMethod::Put, "/api/config") => handle_config_put(req, state),
        _ => http::error_response(WebError::NotFound, false),
    };
    if head_only {
        resp.body.clear();
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::auth;
    use std::sync::{Arc, Mutex};

    fn test_deps_in(dir: &tempfile::TempDir) -> WebDeps {
        WebDeps {
            home: dir.path().to_path_buf(),
            config: crate::config::Config::default(),
            trash_mode: crate::trash::TrashMode::Trash,
            frozen: false,
            dev_dir: None,
            port: 0,
            open_browser: false,
            target_count: 1,
            list_cleaners: Arc::new(Vec::new),
            clean_by_name: Arc::new(|_, _, _, _| anyhow::bail!("not implemented")),
            target_list: vec![("uv".to_string(), "Uv cache".to_string())],
            hint_runner: Arc::new(crate::test_helpers::MockRunner::new()),
            config_path: dir.path().join("config.toml"),
        }
    }

    fn test_state_in(dir: &tempfile::TempDir) -> AppState {
        let token = auth::generate_token();
        AppState {
            deps: test_deps_in(dir),
            exchange: Mutex::new(auth::ExchangeStore::new(token.clone())),
            snapshot: Mutex::new(ScanSnapshot {
                targets_json: "[]".to_string(),
                advisories_json: "[]".to_string(),
                notes_json: "[]".to_string(),
                hints_apps_json: "[]".to_string(),
                total_reclaimable_bytes: 0,
                computed_at_secs: 0,
                stale: true,
            }),
            jobs: Mutex::new(crate::web::jobs::JobRegistry::default()),
            config_lock: Mutex::new(()),
            token,
        }
    }

    fn post(path: &str, body: Vec<u8>, port: u16, token: &str) -> RawRequest {
        RawRequest {
            method: HttpMethod::Post,
            path: path.to_string(),
            query: String::new(),
            headers: vec![
                ("Host".to_string(), format!("127.0.0.1:{port}")),
                ("Origin".to_string(), format!("http://127.0.0.1:{port}")),
                ("X-Sasurahime-Token".to_string(), token.to_string()),
            ],
            body,
            bound_port: port,
        }
    }

    fn get(path: &str, port: u16, token: &str) -> RawRequest {
        RawRequest {
            method: HttpMethod::Get,
            path: path.to_string(),
            query: String::new(),
            headers: vec![
                ("Host".to_string(), format!("127.0.0.1:{port}")),
                ("X-Sasurahime-Token".to_string(), token.to_string()),
            ],
            body: Vec::new(),
            bound_port: port,
        }
    }

    #[test]
    fn format_event_replaces_newlines() {
        assert_eq!(format_event("done", "a\nb"), "event: done\ndata: a b\n\n");
    }

    #[test]
    fn format_event_replaces_cr_and_crlf() {
        assert_eq!(
            format_event("done", "a\rb\r\nc"),
            "event: done\ndata: a b  c\n\n"
        );
    }

    #[test]
    fn exchange_roundtrip_returns_token_hex() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let code = state.exchange.lock().unwrap().mint(1000);
        let hex = state.token.hex();
        let req = RawRequest {
            method: HttpMethod::Post,
            path: "/api/auth/exchange".to_string(),
            query: String::new(),
            headers: vec![
                ("Host".to_string(), "127.0.0.1:8471".to_string()),
                ("Origin".to_string(), "http://127.0.0.1:8471".to_string()),
            ],
            body: format!("{{\"code\":\"{code}\"}}").into_bytes(),
            bound_port: 8471,
        };
        let resp = handle_api(&req, &state, 1000);
        assert_eq!(resp.status, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["token"], hex);
        assert_eq!(hex.len(), 64);
    }

    #[test]
    fn exchange_invalid_code_is_401() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let token = state.token.hex();
        let resp = handle_api(
            &post(
                "/api/auth/exchange",
                b"{\"code\":\"nope\"}".to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(resp.status, 401);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["error"]["code"], "invalid_code");
    }

    #[test]
    fn exchange_invalid_json_is_400() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let req = RawRequest {
            method: HttpMethod::Post,
            path: "/api/auth/exchange".to_string(),
            query: String::new(),
            headers: vec![],
            body: b"{{{".to_vec(),
            bound_port: 8471,
        };
        let resp = handle_api(&req, &state, 0);
        assert_eq!(resp.status, 400);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["error"]["code"], "invalid_body");
    }

    #[test]
    fn views_scan_echoes_snapshot() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let token = state.token.hex();
        let resp = handle_api(&get("/api/views/scan", 8471, &token), &state, 0);
        assert_eq!(resp.status, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["stale"], true);
        assert_eq!(v["total_reclaimable_bytes"], 0);
    }

    #[test]
    fn views_scan_returns_analysis_sections() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        {
            let mut snap = state.snapshot.lock().unwrap();
            snap.targets_json = "[{\"name\":\"uv\",\"size_bytes\":10,\"status\":\"pruneable\",\"risk\":\"Safe\",\"estimable\":true}]".to_string();
            snap.advisories_json = "[{\"target\":\"uv\",\"note\":\"n\"}]".to_string();
            snap.notes_json = "[\"overlap note\"]".to_string();
            snap.hints_apps_json =
                "[{\"name\":\"Microsoft Edge\",\"size_bytes\":681574400,\"running\":false,\"commands\":[]}]".to_string();
        }
        let token = state.token.hex();
        let resp = handle_api(&get("/api/views/scan", 8471, &token), &state, 0);
        assert_eq!(resp.status, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["advisories"][0]["target"], "uv");
        assert_eq!(v["notes"][0], "overlap note");
        assert_eq!(v["hints_apps"][0]["name"], "Microsoft Edge");
    }

    #[test]
    fn refresh_marks_stale_and_accepts() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        {
            state.snapshot.lock().unwrap().stale = false;
        }
        let token = state.token.hex();
        let resp = handle_api(
            &post("/api/views/scan/refresh", Vec::new(), 8471, &token),
            &state,
            0,
        );
        assert_eq!(resp.status, 202);
        assert!(state.snapshot.lock().unwrap().stale);
    }

    #[test]
    fn refresh_snapshot_builds_doc() {
        let tmp = tempfile::TempDir::new().unwrap();
        let deps = test_deps_in(&tmp);
        let snap = refresh_snapshot(&deps, 123);
        assert!(!snap.stale);
        assert_eq!(snap.computed_at_secs, 123);
        let v: serde_json::Value = serde_json::from_str(&snap.targets_json).unwrap();
        assert!(v.is_array());
    }

    #[test]
    fn snapshot_has_analysis_fields() {
        let tmp = tempfile::TempDir::new().unwrap();
        let deps = test_deps_in(&tmp);
        let snap = refresh_snapshot(&deps, 1);
        let advisories: serde_json::Value = serde_json::from_str(&snap.advisories_json).unwrap();
        assert!(advisories.is_array());
        let notes: serde_json::Value = serde_json::from_str(&snap.notes_json).unwrap();
        assert!(notes.is_array());
        let apps: serde_json::Value = serde_json::from_str(&snap.hints_apps_json).unwrap();
        assert!(apps.is_array());
    }

    struct AdvisoryStubCleaner;

    impl crate::cleaner::Cleaner for AdvisoryStubCleaner {
        fn name(&self) -> &'static str {
            "advisory-stub"
        }
        fn detect(&self) -> crate::cleaner::ScanResult {
            crate::cleaner::ScanResult::new(
                "advisory-stub",
                crate::cleaner::ScanStatus::Pruneable(123),
            )
        }
        fn clean(
            &self,
            _dry_run: bool,
            _reporter: &dyn crate::progress::ProgressReporter,
            _opts: &crate::cleaner::CleanOptions,
        ) -> anyhow::Result<crate::cleaner::CleanResult> {
            Ok(crate::cleaner::CleanResult::empty("advisory-stub"))
        }
        fn advisory(&self) -> Option<String> {
            Some("test advisory".to_string())
        }
    }

    #[test]
    fn refresh_snapshot_collects_advisories() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.list_cleaners = Arc::new(|| vec![Box::new(AdvisoryStubCleaner)]);
        let snap = refresh_snapshot(&deps, 7);
        let advisories: serde_json::Value = serde_json::from_str(&snap.advisories_json).unwrap();
        assert_eq!(advisories[0]["target"], "advisory-stub");
        assert_eq!(advisories[0]["note"], "test advisory");
        let notes: serde_json::Value = serde_json::from_str(&snap.notes_json).unwrap();
        // hints 行が無いので重複注意文は空。
        assert!(notes.as_array().unwrap().is_empty());
    }

    #[test]
    fn refresh_snapshot_lists_hint_apps_above_threshold() {
        let tmp = tempfile::TempDir::new().unwrap();
        let deps = test_deps_in(&tmp);
        // "Microsoft Edge" エントリ (src/hint/apps.rs の第1エントリ): 閾値 64 MB。
        // dir_size はブロック数で計測するため実バイトを書く (既存 hint テストと同一パターン)。
        let app_dir = tmp.path().join("Library/Caches/Microsoft Edge");
        std::fs::create_dir_all(&app_dir).unwrap();
        std::fs::write(app_dir.join("cache.bin"), vec![0u8; 70 * 1024 * 1024]).unwrap();
        let snap = refresh_snapshot(&deps, 7);
        let apps: serde_json::Value = serde_json::from_str(&snap.hints_apps_json).unwrap();
        assert_eq!(apps[0]["name"], "Microsoft Edge");
        assert_eq!(apps[0]["running"], false);
        assert!(apps[0]["size_bytes"].as_u64().unwrap() > 64 * 1024 * 1024);
    }

    #[test]
    fn views_targets_lists_names() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let token = state.token.hex();
        let resp = handle_api(&get("/api/views/targets", 8471, &token), &state, 0);
        assert_eq!(resp.status, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["targets"][0]["name"], "uv");
    }

    #[test]
    fn views_history_empty_when_missing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let absent = tmp.path().join("no-history-here");
        let mut deps = test_deps_in(&tmp);
        deps.home = absent;
        let token = auth::generate_token();
        let state = AppState {
            deps,
            exchange: Mutex::new(auth::ExchangeStore::new(token.clone())),
            snapshot: Mutex::new(ScanSnapshot {
                targets_json: "[]".to_string(),
                advisories_json: "[]".to_string(),
                notes_json: "[]".to_string(),
                hints_apps_json: "[]".to_string(),
                total_reclaimable_bytes: 0,
                computed_at_secs: 0,
                stale: true,
            }),
            jobs: Mutex::new(crate::web::jobs::JobRegistry::default()),
            config_lock: Mutex::new(()),
            token,
        };
        let token = state.token.hex();
        let resp = handle_api(&get("/api/views/history", 8471, &token), &state, 0);
        assert_eq!(resp.status, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["total_freed"], 0);
        assert_eq!(v["run_count"], 0);
    }

    #[test]
    fn views_doctor_and_explore_map() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let token = state.token.hex();
        let resp = handle_api(&get("/api/views/doctor", 8471, &token), &state, 0);
        assert_eq!(resp.status, 200);
        let resp = handle_api(&get("/api/views/explore-map", 8471, &token), &state, 0);
        assert_eq!(resp.status, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert!(!v["patterns"].as_array().unwrap().is_empty());
    }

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
    fn export_csv_has_crlf_and_formula_escape() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        {
            let mut snap = state.snapshot.lock().unwrap();
            snap.targets_json = r#"[{"name":"=evil","size_bytes":10,"status":"pruneable","risk":"Safe","estimable":true}]"#.to_string();
        }
        let token = state.token.hex();
        let resp = handle_api(&get("/api/export/scan.csv", 8471, &token), &state, 0);
        assert_eq!(resp.status, 200);
        assert!(resp.headers.iter().any(|(_, v)| v.contains("text/csv")));
        let body = String::from_utf8(resp.body).unwrap();
        assert!(body.contains("\r\n"));
        assert!(body.contains("'=evil"));
        assert!(body.starts_with("name,size_bytes,status,risk,estimable\r\n"));
    }

    #[test]
    fn export_json_matches_scan() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let token = state.token.hex();
        let a = handle_api(&get("/api/export/scan.json", 8471, &token), &state, 0);
        let b = handle_api(&get("/api/views/scan", 8471, &token), &state, 0);
        assert_eq!(a.status, 200);
        assert_eq!(a.body, b.body);
    }

    #[test]
    fn export_html_has_no_forbidden_strings() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let token = state.token.hex();
        let resp = handle_api(&get("/api/export/snapshot.html", 8471, &token), &state, 0);
        assert_eq!(resp.status, 200);
        let body = String::from_utf8(resp.body).unwrap();
        for needle in ["<script", "X-Sasurahime-Token", "127.0.0.1", "exchange"] {
            assert!(!body.contains(needle), "forbidden {needle}");
        }
        assert!(!body.contains(&token));
    }

    #[test]
    fn snapshot_html_includes_analysis_sections() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        {
            let mut snap = state.snapshot.lock().unwrap();
            snap.advisories_json = "[{\"target\":\"uv\",\"note\":\"n\"}]".to_string();
            snap.hints_apps_json =
                "[{\"name\":\"Microsoft Edge\",\"size_bytes\":681574400,\"running\":false,\"commands\":[\"rm -rf x\"]}]"
                    .to_string();
        }
        let html = snapshot_html(&state.snapshot.lock().unwrap());
        assert!(html.contains("<h2>Notes</h2>"));
        assert!(html.contains("Microsoft Edge"));
        assert!(html.contains("rm -rf x"));
    }

    #[test]
    fn policy_preview_maps_skip_reasons() {
        struct Moderate;
        impl crate::cleaner::Cleaner for Moderate {
            fn name(&self) -> &'static str {
                "modx"
            }
            fn detect(&self) -> crate::cleaner::ScanResult {
                crate::cleaner::ScanResult::new("modx", crate::cleaner::ScanStatus::Clean)
            }
            fn clean(
                &self,
                _: bool,
                _: &dyn crate::progress::ProgressReporter,
                _: &crate::cleaner::CleanOptions,
            ) -> anyhow::Result<crate::cleaner::CleanResult> {
                Ok(crate::cleaner::CleanResult::empty("modx"))
            }
            fn risk(&self) -> crate::cleaner::Risk {
                crate::cleaner::Risk::Moderate
            }
        }
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.list_cleaners =
            Arc::new(|| vec![Box::new(Moderate) as Box<dyn crate::cleaner::Cleaner>]);
        let token = auth::generate_token();
        let state = AppState {
            deps,
            exchange: Mutex::new(auth::ExchangeStore::new(token.clone())),
            snapshot: Mutex::new(ScanSnapshot {
                targets_json: "[]".to_string(),
                advisories_json: "[]".to_string(),
                notes_json: "[]".to_string(),
                hints_apps_json: "[]".to_string(),
                total_reclaimable_bytes: 0,
                computed_at_secs: 0,
                stale: false,
            }),
            jobs: Mutex::new(crate::web::jobs::JobRegistry::default()),
            config_lock: Mutex::new(()),
            token,
        };
        let hex = state.token.hex();
        let body =
            br#"{"older_than_days":null,"larger_than_mb":null,"include_manual":false}"#.to_vec();
        let resp = handle_api(&post("/api/policy/preview", body, 8471, &hex), &state, 0);
        assert_eq!(resp.status, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["skipped"][0]["reason"], "needs_opt_in");
    }

    #[test]
    fn frozen_policy_preview_still_ok() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.frozen = true;
        let token = auth::generate_token();
        let state = AppState {
            deps,
            exchange: Mutex::new(auth::ExchangeStore::new(token.clone())),
            snapshot: Mutex::new(ScanSnapshot {
                targets_json: "[]".to_string(),
                advisories_json: "[]".to_string(),
                notes_json: "[]".to_string(),
                hints_apps_json: "[]".to_string(),
                total_reclaimable_bytes: 0,
                computed_at_secs: 0,
                stale: false,
            }),
            jobs: Mutex::new(crate::web::jobs::JobRegistry::default()),
            config_lock: Mutex::new(()),
            token,
        };
        let hex = state.token.hex();
        let body =
            br#"{"older_than_days":null,"larger_than_mb":null,"include_manual":false}"#.to_vec();
        let resp = handle_api(&post("/api/policy/preview", body, 8471, &hex), &state, 0);
        assert_eq!(resp.status, 200);
    }

    #[test]
    fn jobs_create_requires_dry_run_true() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let token = state.token.hex();
        let body = br#"{"target":"uv","dry_run":false}"#.to_vec();
        let resp = handle_api(&post("/api/jobs", body, 8471, &token), &state, 0);
        assert_eq!(resp.status, 400);
    }

    #[test]
    fn jobs_create_then_cancel_returns_conflict() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.clean_by_name = Arc::new(|_, _, dry, _| {
            assert!(dry);
            anyhow::bail!("dry run ok")
        });
        let token = auth::generate_token();
        let state = Arc::new(AppState {
            deps,
            exchange: Mutex::new(auth::ExchangeStore::new(token.clone())),
            snapshot: Mutex::new(ScanSnapshot {
                targets_json: "[]".to_string(),
                advisories_json: "[]".to_string(),
                notes_json: "[]".to_string(),
                hints_apps_json: "[]".to_string(),
                total_reclaimable_bytes: 0,
                computed_at_secs: 0,
                stale: false,
            }),
            jobs: Mutex::new(crate::web::jobs::JobRegistry::default()),
            config_lock: Mutex::new(()),
            token,
        });
        let id = state.jobs.lock().unwrap().submit("uv", None).unwrap();
        state.jobs.lock().unwrap().cancel(id).unwrap();
        let view = state.jobs.lock().unwrap().get(id).unwrap();
        assert_eq!(view.state, "cancelled");
    }

    #[test]
    fn jobs_create_cancel_during_dry_run_conflicts() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.clean_by_name =
            Arc::new(|_, _, _, _| Ok(crate::cleaner::CleanResult::freed("uv", 10, false)));
        let token = auth::generate_token();
        let state = AppState {
            deps,
            exchange: Mutex::new(auth::ExchangeStore::new(token.clone())),
            snapshot: Mutex::new(ScanSnapshot {
                targets_json: "[]".to_string(),
                advisories_json: "[]".to_string(),
                notes_json: "[]".to_string(),
                hints_apps_json: "[]".to_string(),
                total_reclaimable_bytes: 0,
                computed_at_secs: 0,
                stale: false,
            }),
            jobs: Mutex::new(crate::web::jobs::JobRegistry::default()),
            config_lock: Mutex::new(()),
            token,
        };
        let hex = state.token.hex();
        let body = br#"{"target":"uv","dry_run":true}"#.to_vec();
        let resp = handle_api(&post("/api/jobs", body, 8471, &hex), &state, 0);
        assert_eq!(resp.status, 202);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        let id = v["job_id"].as_u64().unwrap();
        state.jobs.lock().unwrap().cancel(id).unwrap();
        let cancelled = state.jobs.lock().unwrap().get(id).unwrap();
        assert_eq!(cancelled.state, "cancelled");
        let resp = handle_api(
            &post(&format!("/api/jobs/{id}/confirm"), Vec::new(), 8471, &hex),
            &state,
            0,
        );
        assert_eq!(resp.status, 409);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["error"]["code"], "invalid_state");
    }

    #[test]
    fn jobs_create_interleaved_cancel_returns_conflict() {
        use std::sync::Arc as StdArc;
        let tmp = tempfile::TempDir::new().unwrap();
        let slot: StdArc<Mutex<Option<usize>>> = StdArc::new(Mutex::new(None));
        let slot_in_closure = StdArc::clone(&slot);
        let mut deps = test_deps_in(&tmp);
        deps.clean_by_name = Arc::new(move |_, _, dry, _| {
            assert!(dry);
            if let Some(addr) = *slot_in_closure.lock().unwrap() {
                // WHY address round-trip: the dry-run closure runs inside
                // handle_jobs_create, so it cancels through the live
                // registry to simulate a racing cancel.
                let ptr = addr as *const Mutex<crate::web::jobs::JobRegistry>;
                unsafe {
                    let _ = (&*ptr).lock().unwrap().cancel(0);
                }
            }
            Ok(crate::cleaner::CleanResult::freed("uv", 10, false))
        });
        let token = auth::generate_token();
        let state = AppState {
            deps,
            exchange: Mutex::new(auth::ExchangeStore::new(token.clone())),
            snapshot: Mutex::new(ScanSnapshot {
                targets_json: "[]".to_string(),
                advisories_json: "[]".to_string(),
                notes_json: "[]".to_string(),
                hints_apps_json: "[]".to_string(),
                total_reclaimable_bytes: 0,
                computed_at_secs: 0,
                stale: false,
            }),
            jobs: Mutex::new(crate::web::jobs::JobRegistry::default()),
            config_lock: Mutex::new(()),
            token,
        };
        *slot.lock().unwrap() = Some(&state.jobs as *const _ as usize);
        let hex = state.token.hex();
        let body = br#"{"target":"uv","dry_run":true}"#.to_vec();
        let resp = handle_api(&post("/api/jobs", body, 8471, &hex), &state, 0);
        assert_eq!(resp.status, 409);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["error"]["code"], "invalid_state");
    }

    #[test]
    fn jobs_unknown_target_is_404() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let token = state.token.hex();
        let body = br#"{"target":"nope","dry_run":true}"#.to_vec();
        let resp = handle_api(&post("/api/jobs", body, 8471, &token), &state, 0);
        assert_eq!(resp.status, 404);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["error"]["code"], "unknown_target");
    }

    #[test]
    fn jobs_create_with_valid_sub_previews() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.target_list = vec![("hints".to_string(), "Known app hints".to_string())];
        deps.clean_by_name = Arc::new(|_name, _sub, _dry, _rep| {
            // WHY literal: CleanResult::empty requires &'static str.
            Ok(crate::cleaner::CleanResult::empty("hints"))
        });
        let token = auth::generate_token();
        let state = AppState {
            deps,
            exchange: Mutex::new(auth::ExchangeStore::new(token.clone())),
            snapshot: Mutex::new(ScanSnapshot {
                targets_json: "[]".to_string(),
                advisories_json: "[]".to_string(),
                notes_json: "[]".to_string(),
                hints_apps_json: "[]".to_string(),
                total_reclaimable_bytes: 0,
                computed_at_secs: 0,
                stale: true,
            }),
            jobs: Mutex::new(crate::web::jobs::JobRegistry::default()),
            config_lock: Mutex::new(()),
            token,
        };
        let token = state.token.hex();
        let body = br#"{"target":"hints","sub":"Microsoft Edge","dry_run":true}"#.to_vec();
        let resp = handle_api(&post("/api/jobs", body, 8471, &token), &state, 0);
        assert_eq!(resp.status, 202);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert!(v["job_id"].as_u64().is_some());
        assert_eq!(v["preview"]["freed_bytes"], 0);
    }

    #[test]
    fn jobs_create_previews_with_sub() {
        let tmp = tempfile::TempDir::new().unwrap();
        #[allow(clippy::type_complexity)]
        let captured: Arc<std::sync::Mutex<Vec<(String, Option<String>, bool)>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let cap = captured.clone();
        let mut deps = test_deps_in(&tmp);
        deps.target_list = vec![("hints".to_string(), "Known app hints".to_string())];
        deps.clean_by_name = Arc::new(move |name, sub, dry, _rep| {
            cap.lock()
                .unwrap()
                .push((name.to_string(), sub.map(|s| s.to_string()), dry));
            // WHY literal: CleanResult::empty requires &'static str.
            Ok(crate::cleaner::CleanResult::empty("hints"))
        });
        let token = auth::generate_token();
        let state = AppState {
            deps,
            exchange: Mutex::new(auth::ExchangeStore::new(token.clone())),
            snapshot: Mutex::new(ScanSnapshot {
                targets_json: "[]".to_string(),
                advisories_json: "[]".to_string(),
                notes_json: "[]".to_string(),
                hints_apps_json: "[]".to_string(),
                total_reclaimable_bytes: 0,
                computed_at_secs: 0,
                stale: true,
            }),
            jobs: Mutex::new(crate::web::jobs::JobRegistry::default()),
            config_lock: Mutex::new(()),
            token,
        };
        let token = state.token.hex();
        let body = br#"{"target":"hints","sub":"Microsoft Edge","dry_run":true}"#.to_vec();
        let resp = handle_api(&post("/api/jobs", body, 8471, &token), &state, 0);
        assert_eq!(resp.status, 202);
        let calls = captured.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "hints");
        assert_eq!(calls[0].1.as_deref(), Some("Microsoft Edge"));
        assert!(calls[0].2);
    }

    #[test]
    fn jobs_create_rejects_unknown_sub() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.target_list = vec![("hints".to_string(), "Known app hints".to_string())];
        let token = auth::generate_token();
        let state = AppState {
            deps,
            exchange: Mutex::new(auth::ExchangeStore::new(token.clone())),
            snapshot: Mutex::new(ScanSnapshot {
                targets_json: "[]".to_string(),
                advisories_json: "[]".to_string(),
                notes_json: "[]".to_string(),
                hints_apps_json: "[]".to_string(),
                total_reclaimable_bytes: 0,
                computed_at_secs: 0,
                stale: true,
            }),
            jobs: Mutex::new(crate::web::jobs::JobRegistry::default()),
            config_lock: Mutex::new(()),
            token,
        };
        let token = state.token.hex();
        let body = br#"{"target":"hints","sub":"Not A Real App","dry_run":true}"#.to_vec();
        let resp = handle_api(&post("/api/jobs", body, 8471, &token), &state, 0);
        assert_eq!(resp.status, 400);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["error"]["code"], "unsupported_sub");
    }

    #[test]
    fn jobs_create_rejects_sub_on_plain_target() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let token = state.token.hex();
        let body = br#"{"target":"uv","sub":"Microsoft Edge","dry_run":true}"#.to_vec();
        let resp = handle_api(&post("/api/jobs", body, 8471, &token), &state, 0);
        assert_eq!(resp.status, 400);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["error"]["code"], "unsupported_sub");
    }

    #[test]
    fn jobs_create_rejects_sub_on_unsupported_target() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let token = state.token.hex();
        let body = br#"{"target":"all","sub":"Microsoft Edge","dry_run":true}"#.to_vec();
        let resp = handle_api(&post("/api/jobs", body, 8471, &token), &state, 0);
        assert_eq!(resp.status, 400);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["error"]["code"], "unsupported_target");
    }

    #[test]
    fn jobs_full_cycle_preview_confirm_get() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.clean_by_name =
            Arc::new(|_, _, _, _| Ok(crate::cleaner::CleanResult::freed("uv", 50, false)));
        let token = auth::generate_token();
        let state = AppState {
            deps,
            exchange: Mutex::new(auth::ExchangeStore::new(token.clone())),
            snapshot: Mutex::new(ScanSnapshot {
                targets_json: "[]".to_string(),
                advisories_json: "[]".to_string(),
                notes_json: "[]".to_string(),
                hints_apps_json: "[]".to_string(),
                total_reclaimable_bytes: 0,
                computed_at_secs: 0,
                stale: false,
            }),
            jobs: Mutex::new(crate::web::jobs::JobRegistry::default()),
            config_lock: Mutex::new(()),
            token,
        };
        let hex = state.token.hex();
        let body = br#"{"target":"uv","dry_run":true}"#.to_vec();
        let resp = handle_api(&post("/api/jobs", body, 8471, &hex), &state, 0);
        assert_eq!(resp.status, 202);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["preview"]["freed_bytes"], 50);
        let id = v["job_id"].as_u64().unwrap();
        let resp = handle_api(
            &post(&format!("/api/jobs/{id}/confirm"), Vec::new(), 8471, &hex),
            &state,
            0,
        );
        assert_eq!(resp.status, 202);
        run_job(&state, id);
        let done = state
            .jobs
            .lock()
            .ok()
            .and_then(|jobs| jobs.get(id))
            .is_some_and(|view| view.state == "done");
        assert!(done, "run_job must record Done");
        let resp = handle_api(&get(&format!("/api/jobs/{id}"), 8471, &hex), &state, 0);
        assert_eq!(resp.status, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["job"]["freed_bytes"], 50);
        let resp = handle_api(
            &get(&format!("/api/jobs/{id}/events"), 8471, &hex),
            &state,
            0,
        );
        assert_eq!(resp.status, 200);
        assert!(resp
            .headers
            .iter()
            .any(|(_, v)| v.contains("text/event-stream")));
    }

    #[test]
    fn run_job_error_frame_hides_os_path() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.clean_by_name = Arc::new(|_, _, dry, _| {
            if dry {
                return Ok(crate::cleaner::CleanResult::freed("uv", 1, false));
            }
            anyhow::bail!("clean failed at /tmp/sasurahime-secret-path: permission denied")
        });
        let token = auth::generate_token();
        let state = AppState {
            deps,
            exchange: Mutex::new(auth::ExchangeStore::new(token.clone())),
            snapshot: Mutex::new(ScanSnapshot {
                targets_json: "[]".to_string(),
                advisories_json: "[]".to_string(),
                notes_json: "[]".to_string(),
                hints_apps_json: "[]".to_string(),
                total_reclaimable_bytes: 0,
                computed_at_secs: 0,
                stale: false,
            }),
            jobs: Mutex::new(crate::web::jobs::JobRegistry::default()),
            config_lock: Mutex::new(()),
            token,
        };
        let hex = state.token.hex();
        let body = br#"{"target":"uv","dry_run":true}"#.to_vec();
        let resp = handle_api(&post("/api/jobs", body, 8471, &hex), &state, 0);
        assert_eq!(resp.status, 202);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        let id = v["job_id"].as_u64().unwrap();
        let resp = handle_api(
            &post(&format!("/api/jobs/{id}/confirm"), Vec::new(), 8471, &hex),
            &state,
            0,
        );
        assert_eq!(resp.status, 202);
        run_job(&state, id);
        let view = state.jobs.lock().unwrap().get(id).unwrap();
        assert_eq!(view.state, "done");
        assert_eq!(view.freed_bytes, 0);
        for frame in &view.events_tail {
            assert!(!frame.contains("/tmp"), "leaked os path in {frame:?}");
            assert!(
                !frame.contains("permission denied"),
                "leaked os error in {frame:?}"
            );
        }
        assert!(view.events_tail.iter().any(|f| f.contains("clean failed")));
        let resp = handle_api(&get(&format!("/api/jobs/{id}"), 8471, &hex), &state, 0);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        let rendered = serde_json::to_string(&v["job"]).unwrap();
        assert!(!rendered.contains("/tmp"));
    }

    #[test]
    fn run_job_passes_sub_to_the_clean_seam() {
        let tmp = tempfile::TempDir::new().unwrap();
        #[allow(clippy::type_complexity)]
        let captured: Arc<std::sync::Mutex<Vec<(String, Option<String>)>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let cap = captured.clone();
        let mut deps = test_deps_in(&tmp);
        deps.clean_by_name = Arc::new(move |name, sub, _dry, _rep| {
            cap.lock()
                .unwrap()
                .push((name.to_string(), sub.map(|s| s.to_string())));
            // WHY literal: CleanResult::empty requires &'static str; the
            // runtime `name` is still captured above for the assertion.
            Ok(crate::cleaner::CleanResult::empty("hints"))
        });
        let token = auth::generate_token();
        let state = AppState {
            deps,
            exchange: Mutex::new(auth::ExchangeStore::new(token.clone())),
            snapshot: Mutex::new(ScanSnapshot {
                targets_json: "[]".to_string(),
                advisories_json: "[]".to_string(),
                notes_json: "[]".to_string(),
                hints_apps_json: "[]".to_string(),
                total_reclaimable_bytes: 0,
                computed_at_secs: 0,
                stale: true,
            }),
            jobs: Mutex::new(crate::web::jobs::JobRegistry::default()),
            config_lock: Mutex::new(()),
            token,
        };
        {
            let mut jobs = state.jobs.lock().unwrap();
            let id = jobs.submit("hints", Some("Microsoft Edge")).unwrap();
            jobs.set_preview(id, 5, 0);
            jobs.confirm(id).unwrap();
        }
        run_job(&state, 0);
        let calls = captured.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "hints");
        assert_eq!(calls[0].1.as_deref(), Some("Microsoft Edge"));
    }

    #[test]
    fn jobs_frozen_is_409() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.frozen = true;
        let token = auth::generate_token();
        let state = AppState {
            deps,
            exchange: Mutex::new(auth::ExchangeStore::new(token.clone())),
            snapshot: Mutex::new(ScanSnapshot {
                targets_json: "[]".to_string(),
                advisories_json: "[]".to_string(),
                notes_json: "[]".to_string(),
                hints_apps_json: "[]".to_string(),
                total_reclaimable_bytes: 0,
                computed_at_secs: 0,
                stale: false,
            }),
            jobs: Mutex::new(crate::web::jobs::JobRegistry::default()),
            config_lock: Mutex::new(()),
            token,
        };
        let hex = state.token.hex();
        let body = br#"{"target":"uv","dry_run":true}"#.to_vec();
        let resp = handle_api(&post("/api/jobs", body, 8471, &hex), &state, 0);
        assert_eq!(resp.status, 409);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["error"]["code"], "frozen_mode");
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
        let token = auth::generate_token();
        let state = AppState {
            deps,
            exchange: Mutex::new(auth::ExchangeStore::new(token.clone())),
            snapshot: Mutex::new(ScanSnapshot {
                targets_json: "[]".to_string(),
                advisories_json: "[]".to_string(),
                notes_json: "[]".to_string(),
                hints_apps_json: "[]".to_string(),
                total_reclaimable_bytes: 0,
                computed_at_secs: 0,
                stale: false,
            }),
            jobs: Mutex::new(crate::web::jobs::JobRegistry::default()),
            config_lock: Mutex::new(()),
            token,
        };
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
        let token = auth::generate_token();
        let state = AppState {
            deps,
            exchange: Mutex::new(auth::ExchangeStore::new(token.clone())),
            snapshot: Mutex::new(ScanSnapshot {
                targets_json: "[]".to_string(),
                advisories_json: "[]".to_string(),
                notes_json: "[]".to_string(),
                hints_apps_json: "[]".to_string(),
                total_reclaimable_bytes: 0,
                computed_at_secs: 0,
                stale: false,
            }),
            jobs: Mutex::new(crate::web::jobs::JobRegistry::default()),
            config_lock: Mutex::new(()),
            token,
        };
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
        let token = auth::generate_token();
        let state = AppState {
            deps,
            exchange: Mutex::new(auth::ExchangeStore::new(token.clone())),
            snapshot: Mutex::new(ScanSnapshot {
                targets_json: "[]".to_string(),
                advisories_json: "[]".to_string(),
                notes_json: "[]".to_string(),
                hints_apps_json: "[]".to_string(),
                total_reclaimable_bytes: 0,
                computed_at_secs: 0,
                stale: false,
            }),
            jobs: Mutex::new(crate::web::jobs::JobRegistry::default()),
            config_lock: Mutex::new(()),
            token,
        };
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
}
