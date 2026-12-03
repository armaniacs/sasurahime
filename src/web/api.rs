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

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

pub use super::jobs::format_event;
use super::jobs::{
    safe_display_name, BatchItemResult, BatchItemSpec, DigestCollector, ErrorSummary,
    ExploreCleanPreviewItem, ExploreItemView, JobRegistry, PreviewSummary, ProgressDigest,
    SkippedDetail,
};
use super::{invoke_clean, AppState, ScanSnapshot, WebCleanParams, WebDeps};
use crate::cleaner::{
    CleanResult, Cleaner, ConfirmationRequirement, DeleteError, SkipCause, SkippedEntry,
};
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

pub(crate) fn batch_id_from(path: &str, suffix: &str) -> Option<u64> {
    let rest = path.strip_prefix("/api/batches/")?;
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

pub(crate) fn target_items_name_from(path: &str) -> Option<&str> {
    let name = path.strip_prefix("/api/targets/")?.strip_suffix("/items")?;
    if name.is_empty() || name.contains('/') {
        return None;
    }
    Some(name)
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

struct HeartbeatSignal {
    stopped: Mutex<bool>,
    cvar: Condvar,
}

impl HeartbeatSignal {
    fn new() -> Self {
        Self {
            stopped: Mutex::new(false),
            cvar: Condvar::new(),
        }
    }
}

struct ScopedHeartbeatGuard<'scope, 'env> {
    signal: &'env HeartbeatSignal,
    handle: Option<std::thread::ScopedJoinHandle<'scope, ()>>,
}

impl Drop for ScopedHeartbeatGuard<'_, '_> {
    fn drop(&mut self) {
        if let Ok(mut stopped) = self.signal.stopped.lock() {
            *stopped = true;
            self.signal.cvar.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn spawn_scoped_heartbeat<'scope, 'env, F>(
    scope: &'scope std::thread::Scope<'scope, 'env>,
    signal: &'env HeartbeatSignal,
    collector: &'env Mutex<DigestCollector>,
    stop: &'env std::sync::atomic::AtomicBool,
    start: Instant,
    on_digest: F,
) -> ScopedHeartbeatGuard<'scope, 'env>
where
    F: Fn(ProgressDigest) + Send + 'scope,
{
    let handle = scope.spawn(move || loop {
        {
            let Ok(guard) = signal.stopped.lock() else {
                break;
            };
            if *guard || stop.load(Ordering::SeqCst) {
                break;
            }
            let (guard, _) = match signal.cvar.wait_timeout(guard, Duration::from_millis(200)) {
                Ok(pair) => pair,
                Err(_) => break,
            };
            if *guard || stop.load(Ordering::SeqCst) {
                break;
            }
        }
        let maybe_digest = collector
            .lock()
            .ok()
            .and_then(|mut c| c.record_heartbeat(start.elapsed()));
        if let Some(digest) = maybe_digest {
            on_digest(digest);
        }
    });
    ScopedHeartbeatGuard {
        signal,
        handle: Some(handle),
    }
}

/// Runs `work` on the calling thread inside a scoped heartbeat: a background
/// thread feeds collector digests to `on_digest` every 200 ms until the work
/// finishes (or a stop is requested), then is joined before returning.
fn run_with_heartbeat<T, F, G>(
    state: &AppState,
    collector: &Mutex<DigestCollector>,
    start: Instant,
    on_digest: F,
    work: G,
) -> T
where
    F: Fn(ProgressDigest) + Send,
    G: FnOnce() -> T,
{
    let signal = HeartbeatSignal::new();
    std::thread::scope(|scope| {
        let hb = spawn_scoped_heartbeat(scope, &signal, collector, &state.stop, start, on_digest);
        let out = work();
        drop(hb);
        out
    })
}

pub struct WebProgressReporter<'a> {
    state: &'a AppState,
    job_id: u64,
    collector: &'a Mutex<DigestCollector>,
    start: Instant,
}

impl<'a> WebProgressReporter<'a> {
    pub fn new(
        state: &'a AppState,
        job_id: u64,
        collector: &'a Mutex<DigestCollector>,
        start: Instant,
    ) -> Self {
        Self {
            state,
            job_id,
            collector,
            start,
        }
    }
}

impl crate::progress::ProgressReporter for WebProgressReporter<'_> {
    fn show_spinner(&self) -> bool {
        false
    }

    fn progress_init(&self, label: &str, total: usize) {
        let digest = self
            .collector
            .lock()
            .ok()
            .map(|mut c| c.record_init(label, total, self.start.elapsed()));
        if let Some(d) = digest {
            if let Ok(mut jobs) = self.state.jobs.lock() {
                jobs.push_digest(self.job_id, d);
            }
        }
    }

    fn progress_tick(&self, path: &Path, current: usize, size_bytes: u64) {
        let name = safe_display_name(path);
        let maybe_digest = self
            .collector
            .lock()
            .ok()
            .and_then(|mut c| c.record_tick(&name, current, size_bytes, self.start.elapsed()));
        if let Some(d) = maybe_digest {
            if let Ok(mut jobs) = self.state.jobs.lock() {
                jobs.push_digest(self.job_id, d);
            }
        }
    }

    fn progress_finish(&self) {}
}

struct BatchProgressReporter<'a> {
    state: &'a AppState,
    batch_id: u64,
    collector: &'a Mutex<DigestCollector>,
    start: Instant,
}

impl crate::progress::ProgressReporter for BatchProgressReporter<'_> {
    fn show_spinner(&self) -> bool {
        false
    }

    fn progress_init(&self, _label: &str, _total: usize) {}

    fn progress_tick(&self, path: &Path, _current: usize, size_bytes: u64) {
        let name = safe_display_name(path);
        let maybe_digest = self
            .collector
            .lock()
            .ok()
            .and_then(|mut c| c.record_sub_tick(&name, size_bytes, self.start.elapsed()));
        if let Some(d) = maybe_digest {
            if let Ok(mut batches) = self.state.batches.lock() {
                batches.push_digest(self.batch_id, d);
            }
        }
    }

    fn progress_finish(&self) {}
}

pub fn refresh_snapshot(deps: &WebDeps, now_secs: u64) -> ScanSnapshot {
    let cleaners = (deps.list_cleaners)();
    let (results, available) = crate::scanner::detect_all(&cleaners);
    build_snapshot(deps, &cleaners, &results, &available, now_secs)
}

pub fn refresh_snapshot_with_progress(state: &AppState, now_secs: u64) {
    let cleaners = (state.deps.list_cleaners)();
    let available = crate::scanner::available_cleaners(&cleaners);
    let start = Instant::now();
    let collector = Mutex::new(DigestCollector::new("scan", "scan"));
    if let Ok(mut sp) = state.scan_progress.lock() {
        sp.start_run();
        if let Ok(mut c) = collector.lock() {
            let init = c.record_init("scan", available.len(), Duration::ZERO);
            sp.push_digest(init);
        }
    }
    let results = run_with_heartbeat(
        state,
        &collector,
        start,
        |digest| {
            if let Ok(mut sp) = state.scan_progress.lock() {
                sp.push_digest(digest);
            }
        },
        || {
            crate::scanner::detect_selected_with_progress(
                &cleaners,
                &available,
                |name, completed, total, total_bytes| {
                    let maybe_digest = collector.lock().ok().and_then(|mut c| {
                        c.record_snapshot_tick(name, completed, total, total_bytes, start.elapsed())
                    });
                    if let Some(digest) = maybe_digest {
                        if let Ok(mut sp) = state.scan_progress.lock() {
                            sp.push_digest(digest);
                        }
                    }
                },
            )
        },
    );
    let fresh = build_snapshot(&state.deps, &cleaners, &results, &available, now_secs);
    let total_bytes = fresh.total_reclaimable_bytes;
    let count = available.len();
    if let Ok(mut guard) = state.snapshot.lock() {
        *guard = fresh;
    }
    if let Ok(mut sp) = state.scan_progress.lock() {
        sp.finish_run(total_bytes, count);
    }
}

fn build_snapshot(
    deps: &WebDeps,
    cleaners: &[Box<dyn crate::cleaner::Cleaner>],
    results: &[crate::cleaner::ScanResult],
    available: &[usize],
    now_secs: u64,
) -> ScanSnapshot {
    let mut risks = std::collections::HashMap::new();
    for &i in available {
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
        Ok(token) => {
            let mut resp = http::json(200, &serde_json::json!({"token": token.hex()}));
            resp.headers
                .push(crate::web::auth::resume_set_cookie_header(
                    &state.resume_secret,
                ));
            resp
        }
        Err(e) => http::error_response(e, false),
    }
}

fn handle_resume(req: &RawRequest, state: &AppState) -> RawResponse {
    if let Err(err) = crate::web::auth::check_resume(&req.headers, &state.resume_secret) {
        return http::error_response(err, false);
    }
    http::json(200, &serde_json::json!({"token": state.token.hex()}))
}

fn handle_server_shutdown(state: &AppState) -> RawResponse {
    state.stop.store(true, std::sync::atomic::Ordering::SeqCst);
    http::json(200, &serde_json::json!({"shutting_down": true}))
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

fn handle_views_scan_status(state: &AppState) -> RawResponse {
    let stale = match lock_or_500(state.snapshot.lock()) {
        Ok(g) => g.stale,
        Err(e) => return e,
    };
    let (scanning, digest) = match lock_or_500(state.scan_progress.lock()) {
        Ok(sp) => (sp.active, sp.latest_digest.clone()),
        Err(e) => return e,
    };
    http::json(
        200,
        &serde_json::json!({
            "scanning": scanning,
            "stale": stale,
            "digest": digest,
        }),
    )
}

fn handle_views_scan_events(state: &AppState) -> RawResponse {
    match lock_or_500(state.scan_progress.lock()) {
        Ok(sp) => {
            let body: String = sp.events.iter().cloned().collect();
            http::text(200, body, "text/event-stream")
        }
        Err(e) => e,
    }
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

fn current_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn to_explore_item_views(
    entries: Vec<crate::explorer::ExploreEntry>,
    home: &Path,
) -> Vec<ExploreItemView> {
    entries
        .into_iter()
        .map(|entry| ExploreItemView {
            display_path: crate::explorer::display_path_for(&entry.path, home),
            abs_path: entry.path,
            size_bytes: entry.size,
            managed_target: entry.managed.map(str::to_string),
        })
        .collect()
}

fn resolve_explore_candidate_path(raw: &str, home: &Path) -> Result<PathBuf, RawResponse> {
    if raw.is_empty() || raw.contains('\0') || raw.contains("..") {
        return Err(bad_request("unsafe_path", "unsafe path"));
    }
    if raw == "~" || raw == "~/" || raw == "/" {
        return Err(bad_request("unsafe_path", "unsafe path"));
    }
    let candidate = if let Some(rel) = raw.strip_prefix("~/") {
        let rel_path = Path::new(rel);
        if rel.is_empty()
            || rel_path.is_absolute()
            || rel_path
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return Err(bad_request("unsafe_path", "unsafe path"));
        }
        home.join(rel_path)
    } else {
        let p = Path::new(raw);
        if !p.is_absolute() {
            return Err(bad_request("unsafe_path", "unsafe path"));
        }
        p.to_path_buf()
    };
    let home_canon = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    if candidate == home || candidate == home_canon {
        return Err(bad_request("unsafe_path", "unsafe path"));
    }
    if !candidate.starts_with(home) && !candidate.starts_with(&home_canon) {
        return Err(bad_request("unsafe_path", "unsafe path"));
    }
    if !crate::safety::is_safe_delete_target(&candidate) {
        return Err(bad_request("unsafe_path", "unsafe path"));
    }
    let scope_base = if candidate.starts_with(home) {
        home
    } else {
        &home_canon
    };
    if matches!(
        crate::safety::symlink_scope(scope_base, &candidate),
        crate::safety::SymlinkScope::Rejected
    ) {
        return Err(bad_request("unsafe_path", "unsafe path"));
    }
    if let Ok(canon) = std::fs::canonicalize(&candidate) {
        if canon == home_canon
            || !canon.starts_with(&home_canon)
            || !crate::safety::is_safe_delete_target(&canon)
        {
            return Err(bad_request("unsafe_path", "unsafe path"));
        }
    }
    Ok(candidate)
}

fn handle_explore_scan(req: &RawRequest, state: &AppState) -> RawResponse {
    let preset = if req.body.iter().all(|b| b.is_ascii_whitespace()) {
        "default".to_string()
    } else {
        let value = match json_body(req) {
            Ok(v) => v,
            Err(e) => return e,
        };
        if !value.is_object() {
            return bad_request("invalid_body", "invalid body");
        }
        match value.get("preset") {
            None | Some(serde_json::Value::Null) => "default".to_string(),
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(_) => return bad_request("invalid_body", "invalid body"),
        }
    };
    if crate::explorer::preset_roots(&state.deps.home, &preset).is_none() {
        return bad_request("invalid_body", "invalid preset");
    }
    let mut ex = match lock_or_500(state.explore.lock()) {
        Ok(g) => g,
        Err(e) => return e,
    };
    if ex.active || ex.clean_active {
        return conflict("already_running");
    }
    ex.start_run(&preset);
    let mut collector = DigestCollector::new("explore", &preset);
    let init = collector.record_init(&preset, 0, Duration::ZERO);
    ex.push_digest(init);
    http::json(
        202,
        &serde_json::json!({
            "accepted": true,
            "preset": preset,
        }),
    )
}

pub fn run_explore_scan(state: &AppState) {
    let preset = match state.explore.lock() {
        Ok(ex) => {
            if !ex.active {
                return;
            }
            ex.preset.clone()
        }
        Err(_) => return,
    };
    struct ExploreScanGuard<'a>(&'a AppState);
    impl Drop for ExploreScanGuard<'_> {
        fn drop(&mut self) {
            if let Ok(mut ex) = self.0.explore.lock() {
                ex.active = false;
            }
        }
    }
    let _guard = ExploreScanGuard(state);

    let roots = crate::explorer::preset_roots(&state.deps.home, &preset)
        .unwrap_or_else(|| crate::explorer::default_roots(&state.deps.home));
    let opts = crate::explorer::ExploreOptions {
        roots,
        top: None,
        dry_run: false,
    };
    let start = Instant::now();
    let collector = Mutex::new(DigestCollector::new("explore", &preset));
    if let Ok(mut c) = collector.lock() {
        let _ = c.record_init(&preset, 0, Duration::ZERO);
    }
    let (managed_raw, unmanaged_raw) = run_with_heartbeat(
        state,
        &collector,
        start,
        |digest| {
            if let Ok(mut ex) = state.explore.lock() {
                ex.push_digest(digest);
            }
        },
        || {
            crate::explorer::explore_results_with_progress(
                &state.deps.home,
                &opts,
                |path, _size, completed, total, total_bytes| {
                    let name = safe_display_name(path);
                    let maybe_digest = collector.lock().ok().and_then(|mut c| {
                        c.record_snapshot_tick(
                            &name,
                            completed,
                            total,
                            total_bytes,
                            start.elapsed(),
                        )
                    });
                    if let Some(digest) = maybe_digest {
                        if let Ok(mut ex) = state.explore.lock() {
                            ex.push_digest(digest);
                        }
                    }
                },
            )
        },
    );
    let managed = to_explore_item_views(managed_raw, &state.deps.home);
    let unmanaged = to_explore_item_views(unmanaged_raw, &state.deps.home);
    if let Ok(mut ex) = state.explore.lock() {
        ex.finish_run(managed, unmanaged, current_unix_secs());
    }
}

fn handle_explore_events(state: &AppState) -> RawResponse {
    match lock_or_500(state.explore.lock()) {
        Ok(ex) => {
            let body: String = ex.events.iter().cloned().collect();
            http::text(200, body, "text/event-stream")
        }
        Err(e) => e,
    }
}

fn handle_explore_results(state: &AppState) -> RawResponse {
    match lock_or_500(state.explore.lock()) {
        Ok(ex) => http::json(
            200,
            &serde_json::json!({
                "active": ex.active,
                "clean_active": ex.clean_active,
                "preset": ex.preset,
                "computed_at_secs": ex.computed_at_secs,
                "digest": ex.latest_digest,
                "managed": ex.managed,
                "unmanaged": ex.unmanaged,
            }),
        ),
        Err(e) => e,
    }
}

fn handle_explore_clean(req: &RawRequest, state: &AppState) -> RawResponse {
    if state.deps.frozen {
        return conflict("frozen_mode");
    }
    let value = match json_body(req) {
        Ok(v) => v,
        Err(e) => return e,
    };
    if !value.is_object() {
        return bad_request("invalid_body", "invalid body");
    }
    let dry_run = match req_bool(&value, "dry_run") {
        Ok(b) => b,
        Err(e) => return e,
    };
    let raw_paths = match value.get("paths").and_then(|v| v.as_array()) {
        Some(arr) if !arr.is_empty() && arr.len() <= 200 => arr,
        _ => return bad_request("invalid_body", "invalid body"),
    };
    let mut seen = HashSet::with_capacity(raw_paths.len());
    let mut requested = Vec::with_capacity(raw_paths.len());
    for entry in raw_paths {
        let Some(s) = entry.as_str() else {
            return bad_request("invalid_body", "invalid body");
        };
        if s.is_empty() || s.len() > 4096 {
            return bad_request("unsafe_path", "unsafe path");
        }
        let candidate = match resolve_explore_candidate_path(s, &state.deps.home) {
            Ok(c) => c,
            Err(resp) => return resp,
        };
        if seen.insert(candidate.clone()) {
            requested.push((s.to_string(), candidate));
        }
    }

    let matched: Vec<ExploreItemView> = {
        let mut ex = match lock_or_500(state.explore.lock()) {
            Ok(g) => g,
            Err(e) => return e,
        };
        if ex.active || ex.clean_active {
            return conflict("already_running");
        }
        let mut items = Vec::with_capacity(requested.len());
        for (raw, candidate) in &requested {
            if ex
                .managed
                .iter()
                .any(|m| &m.display_path == raw || &m.abs_path == candidate)
            {
                return bad_request(
                    "unsafe_path",
                    "managed paths must be cleaned via their dedicated target",
                );
            }
            let Some(found) = ex
                .unmanaged
                .iter()
                .find(|u| &u.display_path == raw || &u.abs_path == candidate)
            else {
                return bad_request("not_found", "path not in latest explore results");
            };
            items.push(found.clone());
        }
        if !dry_run {
            ex.clean_active = true;
        }
        items
    };

    struct CleanActiveGuard<'a>(&'a AppState);
    impl Drop for CleanActiveGuard<'_> {
        fn drop(&mut self) {
            if let Ok(mut ex) = self.0.explore.lock() {
                ex.clean_active = false;
            }
        }
    }
    let _clean_guard = if !dry_run {
        Some(CleanActiveGuard(state))
    } else {
        None
    };

    let home_canon =
        std::fs::canonicalize(&state.deps.home).unwrap_or_else(|_| state.deps.home.to_path_buf());
    for item in &matched {
        let scope_base = if item.abs_path.starts_with(&state.deps.home) {
            &state.deps.home
        } else {
            &home_canon
        };
        if item.abs_path == state.deps.home
            || item.abs_path == home_canon
            || !crate::safety::is_safe_delete_target(&item.abs_path)
            || matches!(
                crate::safety::symlink_scope(scope_base, &item.abs_path),
                crate::safety::SymlinkScope::Rejected
            )
        {
            return bad_request("unsafe_path", "unsafe path");
        }
    }

    if dry_run {
        let mut total_bytes: u64 = 0;
        let mut items_out = Vec::with_capacity(matched.len());
        for item in &matched {
            let size = crate::format::dir_size(&item.abs_path);
            total_bytes = total_bytes.saturating_add(size);
            items_out.push(ExploreCleanPreviewItem {
                display_path: item.display_path.clone(),
                size_bytes: size,
            });
        }
        return http::json(
            200,
            &serde_json::json!({
                "dry_run": true,
                "total_bytes": total_bytes,
                "items": items_out,
            }),
        );
    }

    let trash_mode = if fresh_config(state).trash_mode {
        crate::trash::TrashMode::Trash
    } else {
        crate::trash::TrashMode::Permanent
    };
    let delete_items: Vec<(PathBuf, u64)> = matched
        .iter()
        .map(|item| {
            let size = crate::format::dir_size(&item.abs_path);
            (item.abs_path.clone(), size)
        })
        .collect();

    struct ExploreCleanReporter<'a> {
        state: &'a AppState,
        collector: &'a Mutex<DigestCollector>,
        start: Instant,
    }
    impl crate::progress::ProgressReporter for ExploreCleanReporter<'_> {
        fn show_spinner(&self) -> bool {
            false
        }
        fn progress_init(&self, label: &str, total: usize) {
            let digest = self
                .collector
                .lock()
                .ok()
                .map(|mut c| c.record_init(label, total, self.start.elapsed()));
            if let Some(d) = digest {
                if let Ok(mut ex) = self.state.explore.lock() {
                    ex.push_digest(d);
                }
            }
        }
        fn progress_tick(&self, path: &Path, current: usize, size_bytes: u64) {
            let name = safe_display_name(path);
            let maybe_digest =
                self.collector.lock().ok().and_then(|mut c| {
                    c.record_tick(&name, current, size_bytes, self.start.elapsed())
                });
            if let Some(d) = maybe_digest {
                if let Ok(mut ex) = self.state.explore.lock() {
                    ex.push_digest(d);
                }
            }
        }
        fn progress_finish(&self) {}
    }

    let start = Instant::now();
    let collector = Mutex::new(DigestCollector::new("clean", "explore"));
    let runner = crate::command::SystemCommandRunner;
    let clean_result = run_with_heartbeat(
        state,
        &collector,
        start,
        |digest| {
            if let Ok(mut ex) = state.explore.lock() {
                ex.push_digest(digest);
            }
        },
        || {
            let reporter = ExploreCleanReporter {
                state,
                collector: &collector,
                start,
            };
            crate::trash::delete_ledger(
                "explore",
                &reporter,
                &delete_items,
                crate::trash::seam_delete(&runner, trash_mode),
            )
        },
    );

    let skipped_details = build_skipped_details(&clean_result.skipped, &state.deps.home);
    // History goes through the one recording guard, the same owner the CLI
    // and the web job path use (report_single_target): it owns the real-run
    // and zero-byte policy and the timestamp format, and a write failure is
    // logged there without ever failing the clean itself. This is a real
    // clean (the dry-run branch returned above), so the guard's dry_run side
    // is false by construction.
    crate::batch::write_history_entry_if_needed(
        "explore",
        false,
        clean_result.bytes_freed,
        clean_result.skipped.len(),
        clean_result.uses_trash,
    );

    let skipped_set: HashSet<PathBuf> = clean_result
        .skipped
        .iter()
        .map(|s| s.path.clone())
        .collect();
    let removed_set: HashSet<PathBuf> = matched
        .iter()
        .filter(|item| !skipped_set.contains(&item.abs_path))
        .map(|item| item.abs_path.clone())
        .collect();
    let cleaned_paths: Vec<String> = matched
        .iter()
        .filter(|item| removed_set.contains(&item.abs_path))
        .map(|item| item.display_path.clone())
        .collect();

    if let Ok(mut ex) = state.explore.lock() {
        ex.remove_unmanaged_paths(&removed_set);
        ex.clean_active = false;
    }

    http::json(
        200,
        &serde_json::json!({
            "dry_run": false,
            "freed_bytes": clean_result.bytes_freed,
            "uses_trash": clean_result.uses_trash,
            "skipped_count": clean_result.skipped.len(),
            "skipped_details": skipped_details,
            "cleaned_paths": cleaned_paths,
        }),
    )
}

fn handle_explore_reveal(req: &RawRequest, state: &AppState) -> RawResponse {
    let value = match json_body(req) {
        Ok(v) => v,
        Err(e) => return e,
    };
    if !value.is_object() {
        return bad_request("invalid_body", "invalid body");
    }
    let raw_path = match req_str(&value, "path") {
        Ok(p) => p,
        Err(e) => return e,
    };
    let candidate = match resolve_explore_candidate_path(raw_path, &state.deps.home) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let matched = {
        let ex = match lock_or_500(state.explore.lock()) {
            Ok(g) => g,
            Err(e) => return e,
        };
        ex.managed
            .iter()
            .chain(ex.unmanaged.iter())
            .find(|item| item.display_path == raw_path || item.abs_path == candidate)
            .cloned()
    };
    let Some(item) = matched else {
        return not_found("not_found", "path not in latest explore results");
    };
    let home_canon =
        std::fs::canonicalize(&state.deps.home).unwrap_or_else(|_| state.deps.home.to_path_buf());
    let scope_base = if item.abs_path.starts_with(&state.deps.home) {
        &state.deps.home
    } else {
        &home_canon
    };
    if (!item.abs_path.starts_with(&state.deps.home) && !item.abs_path.starts_with(&home_canon))
        || matches!(
            crate::safety::symlink_scope(scope_base, &item.abs_path),
            crate::safety::SymlinkScope::Rejected
        )
    {
        return bad_request("unsafe_path", "unsafe path");
    }
    if !item.abs_path.exists() {
        return not_found("not_found", "path does not exist");
    }
    match crate::command::open_reveal(state.deps.explore_runner.as_ref(), &item.abs_path) {
        Ok(()) => http::json(
            200,
            &serde_json::json!({
                "revealed": true,
                "path": item.display_path,
            }),
        ),
        Err(e) => {
            eprintln!("[web] explore reveal failed: {e:#}");
            http::error_response(WebError::Internal, false)
        }
    }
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
        ..Default::default()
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
/// own resolution seam -- NOT `sub_targets()`, which is top5-truncated for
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

fn handle_targets_items(path: &str, state: &AppState) -> RawResponse {
    let Some(name) = target_items_name_from(path) else {
        return http::error_response(WebError::NotFound, false);
    };
    if !crate::web::is_web_job_supported_target(name) {
        return bad_request("unsupported_target", "unsupported target");
    }
    if !state.deps.target_list.iter().any(|(n, _)| n == name) {
        return not_found("unknown_target", "unknown target");
    }
    let cleaners = (state.deps.list_cleaners)();
    let Some(cleaner) = cleaners.iter().find(|c| c.name() == name) else {
        return not_found("unknown_target", "unknown target");
    };
    if !cleaner.supports_item_selection() {
        return bad_request(
            "items_not_supported",
            "target does not support item selection",
        );
    }
    match cleaner.selectable_items() {
        Ok(items) => http::json(
            200,
            &serde_json::json!({
                "target": name,
                "supports_items": true,
                "items": items,
            }),
        ),
        Err(_) => http::error_response(WebError::Internal, false),
    }
}

fn parse_items_field(value: &serde_json::Value) -> Result<Option<Vec<String>>, RawResponse> {
    match value.get("items") {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Array(arr)) => {
            if arr.is_empty() || arr.len() > 500 {
                return Err(bad_request("invalid_body", "invalid body"));
            }
            let mut seen = HashSet::with_capacity(arr.len());
            let mut out = Vec::with_capacity(arr.len());
            for entry in arr {
                let Some(s) = entry.as_str() else {
                    return Err(bad_request("invalid_body", "invalid body"));
                };
                if s.is_empty() {
                    return Err(bad_request("invalid_body", "invalid body"));
                }
                if seen.insert(s.to_string()) {
                    out.push(s.to_string());
                }
            }
            Ok(Some(out))
        }
        Some(_) => Err(bad_request("invalid_body", "invalid body")),
    }
}

fn parse_thin_field(
    target: &str,
    value: &serde_json::Value,
) -> Result<Option<(u64, u32)>, RawResponse> {
    let Some(thin_val) = value.get("thin") else {
        return Ok(None);
    };
    if thin_val.is_null() {
        return Ok(None);
    }
    if target != "apfs-snapshot" {
        return Err(bad_request("invalid_body", "invalid body"));
    }
    let Some(obj) = thin_val.as_object() else {
        return Err(bad_request("invalid_body", "invalid body"));
    };
    let Some(size_str) = obj.get("size").and_then(|v| v.as_str()) else {
        return Err(bad_request("invalid_body", "invalid body"));
    };
    let Some(target_bytes) = crate::cleaners::apfs_snapshot::parse_size_decimal(size_str) else {
        return Err(bad_request("invalid_body", "invalid body"));
    };
    let Some(urgency_u64) = obj.get("urgency").and_then(|v| v.as_u64()) else {
        return Err(bad_request("invalid_body", "invalid body"));
    };
    let Ok(urgency) = u32::try_from(urgency_u64) else {
        return Err(bad_request("invalid_body", "invalid body"));
    };
    if !crate::cleaners::apfs_snapshot::validate_urgency(urgency) {
        return Err(bad_request("invalid_body", "invalid body"));
    }
    Ok(Some((target_bytes, urgency)))
}

fn ensure_mutually_exclusive_options(
    sub: Option<&str>,
    items: Option<&[String]>,
    thin: Option<(u64, u32)>,
) -> Result<(), RawResponse> {
    let count =
        usize::from(sub.is_some()) + usize::from(items.is_some()) + usize::from(thin.is_some());
    if count > 1 {
        return Err(bad_request(
            "invalid_body",
            "specify sub, items, or thin, not multiple",
        ));
    }
    Ok(())
}

fn validate_selected_items(
    target: &str,
    items: &[String],
    deps: &WebDeps,
) -> Result<(), RawResponse> {
    for id in items {
        if id.contains("..") || id.contains('\0') {
            return Err(bad_request("invalid_item", "invalid or unlisted item"));
        }
    }
    let cleaners = (deps.list_cleaners)();
    let Some(cleaner) = cleaners.iter().find(|c| c.name() == target) else {
        return Err(not_found("unknown_target", "unknown target"));
    };
    if !cleaner.supports_item_selection() {
        return Err(bad_request(
            "items_not_supported",
            "target does not support item selection",
        ));
    }
    let allowed_items = cleaner
        .selectable_items()
        .map_err(|_| http::error_response(WebError::Internal, false))?;
    let allowed: HashSet<&str> = allowed_items.iter().map(|i| i.id.as_str()).collect();
    for id in items {
        if !allowed.contains(id.as_str()) {
            return Err(bad_request("invalid_item", "invalid or unlisted item"));
        }
    }
    Ok(())
}

fn resolve_confirmations(
    target: &str,
    sub: Option<&str>,
    selected_items: Option<&[String]>,
    apfs_thin: Option<(u64, u32)>,
    deps: &WebDeps,
) -> Vec<ConfirmationRequirement> {
    let raw = if target == "apfs-snapshot" {
        if let Some((target_bytes, urgency)) = apfs_thin {
            let cleaner = crate::cleaners::apfs_snapshot::ApfsSnapshotCleaner::new(Box::new(
                crate::command::SystemCommandRunner,
            ))
            .with_mode(crate::cleaners::apfs_snapshot::SnapshotMode::Thin {
                target_bytes,
                urgency,
            });
            cleaner.web_confirmations(selected_items, sub)
        } else {
            let cleaners = (deps.list_cleaners)();
            cleaners
                .iter()
                .find(|c| c.name() == target)
                .map(|c| c.web_confirmations(selected_items, sub))
                .unwrap_or_default()
        }
    } else {
        let cleaners = (deps.list_cleaners)();
        cleaners
            .iter()
            .find(|c| c.name() == target)
            .map(|c| c.web_confirmations(selected_items, sub))
            .unwrap_or_default()
    };
    let mut seen = HashSet::with_capacity(raw.len());
    let mut deduped = Vec::with_capacity(raw.len());
    for req in raw {
        if seen.insert(req.id.clone()) {
            deduped.push(req);
        }
    }
    deduped
}

fn sanitize_skipped_path(path: &Path, home: &Path) -> String {
    if let Ok(rel) = path.strip_prefix(home) {
        if rel.as_os_str().is_empty() {
            return "~".to_string();
        }
        return format!("~/{}", rel.display());
    }
    if !home.as_os_str().is_empty() {
        if let (Ok(pc), Ok(hc)) = (std::fs::canonicalize(path), std::fs::canonicalize(home)) {
            if let Ok(rel) = pc.strip_prefix(&hc) {
                if rel.as_os_str().is_empty() {
                    return "~".to_string();
                }
                return format!("~/{}", rel.display());
            }
        }
    }
    let raw = path.to_string_lossy();
    let trimmed = raw.trim();
    if crate::cleaners::apfs_snapshot::is_valid_snapshot_date(trimmed) {
        return trimmed.to_string();
    }
    safe_display_name(path)
}

fn sanitize_reason_text(reason: &str, home: &Path) -> String {
    let mut text = reason.replace(['\n', '\r'], " ");
    let home_str = home.to_string_lossy();
    if !home_str.is_empty() {
        text = text.replace(home_str.as_ref(), "~");
        if let Ok(hc) = std::fs::canonicalize(home) {
            let hc_str = hc.to_string_lossy();
            if !hc_str.is_empty() {
                text = text.replace(hc_str.as_ref(), "~");
            }
        }
    }
    let sensitive_prefixes = [
        "/Users/",
        "/var/folders/",
        "/private/var/",
        "/private/tmp/",
        "/tmp/",
    ];
    let sanitized_words: Vec<String> = text
        .split_whitespace()
        .map(|word| {
            let trimmed_start = word.trim_start_matches(['"', '\'', '(']);
            let prefix_len = word.len() - trimmed_start.len();
            let leading = &word[..prefix_len];
            let trimmed_end = trimmed_start.trim_end_matches(['"', '\'', ')', ':', ',', '.']);
            let suffix_start = trimmed_end.len();
            let trailing = &trimmed_start[suffix_start..];
            if sensitive_prefixes
                .iter()
                .any(|p| trimmed_end.starts_with(p))
            {
                let base = safe_display_name(Path::new(trimmed_end));
                format!("{leading}{base}{trailing}")
            } else {
                word.to_string()
            }
        })
        .collect();
    sanitized_words.join(" ")
}

fn build_skipped_details(entries: &[SkippedEntry], home: &Path) -> Vec<SkippedDetail> {
    entries
        .iter()
        .map(|entry| {
            let path = sanitize_skipped_path(&entry.path, home);
            let (category, reason) = match &entry.reason {
                SkipCause::Delete(DeleteError::PermissionDenied(_)) => (
                    "permission_denied",
                    "アクセス権限が不足しています (SIP保護またはsudoが必要)".to_string(),
                ),
                SkipCause::Delete(DeleteError::Busy(_)) => (
                    "busy",
                    "ファイルまたはプロセスが使用中のためスキップしました".to_string(),
                ),
                SkipCause::Delete(DeleteError::TrashRefused(_)) => (
                    "trash_refused",
                    "ゴミ箱への移動が拒否されました".to_string(),
                ),
                SkipCause::Delete(DeleteError::Io(_)) => {
                    ("reason", "削除に失敗しました".to_string())
                }
                SkipCause::Reason(r) => ("reason", sanitize_reason_text(r, home)),
            };
            SkippedDetail {
                path,
                category: category.to_string(),
                reason,
            }
        })
        .collect()
}

fn extract_apfs_sudo_commands(entries: &[SkippedEntry]) -> Vec<String> {
    let dates: Vec<String> = entries
        .iter()
        .map(|entry| entry.path.to_string_lossy().into_owned())
        .collect();
    let raw = crate::cleaners::apfs_snapshot::sudo_commands(&dates);
    let mut seen = HashSet::with_capacity(raw.len());
    let mut out = Vec::with_capacity(raw.len());
    for cmd in raw {
        if seen.insert(cmd.clone()) {
            out.push(cmd);
        }
    }
    out
}

fn classify_error_summary(err: &anyhow::Error) -> ErrorSummary {
    for cause in err.chain() {
        if let Some(io_err) = cause.downcast_ref::<std::io::Error>() {
            match io_err.kind() {
                std::io::ErrorKind::PermissionDenied => {
                    return ErrorSummary {
                        category: "permission".to_string(),
                        message: "アクセス権限が不足しています".to_string(),
                        advice: Some(
                            "フルディスクアクセス権限を確認するか、必要な場合は sudo で実行してください"
                                .to_string(),
                        ),
                    };
                }
                std::io::ErrorKind::NotFound => {
                    return ErrorSummary {
                        category: "not_found".to_string(),
                        message: "関連ツールまたは対象パスが見つかりませんでした".to_string(),
                        advice: Some(
                            "対象のインストール状態やパスを確認し、再スキャンしてください"
                                .to_string(),
                        ),
                    };
                }
                _ => {}
            }
        }
        if let Some(del_err) = cause.downcast_ref::<DeleteError>() {
            match del_err {
                DeleteError::PermissionDenied(_) => {
                    return ErrorSummary {
                        category: "permission".to_string(),
                        message: "アクセス権限が不足しています".to_string(),
                        advice: Some(
                            "フルディスクアクセス権限を確認するか、必要な場合は sudo で実行してください"
                                .to_string(),
                        ),
                    };
                }
                DeleteError::TrashRefused(_) => {
                    return ErrorSummary {
                        category: "permission".to_string(),
                        message: "ゴミ箱への移動が拒否されました".to_string(),
                        advice: Some(
                            "アクセス権限や設定（永久削除モード）を確認してください".to_string(),
                        ),
                    };
                }
                DeleteError::Busy(_) | DeleteError::Io(_) => {}
            }
        }
    }
    let lower = err
        .chain()
        .map(|c| c.to_string())
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    if lower.contains("permission denied")
        || lower.contains("eacces")
        || lower.contains("eperm")
        || lower.contains("operation not permitted")
        || lower.contains("must be root")
    {
        return ErrorSummary {
            category: "permission".to_string(),
            message: "アクセス権限が不足しています".to_string(),
            advice: Some(
                "フルディスクアクセス権限を確認するか、必要な場合は sudo で実行してください"
                    .to_string(),
            ),
        };
    }
    if lower.contains("not found")
        || lower.contains("no such file or directory")
        || lower.contains("enoent")
    {
        return ErrorSummary {
            category: "not_found".to_string(),
            message: "関連ツールまたは対象パスが見つかりませんでした".to_string(),
            advice: Some(
                "対象のインストール状態やパスを確認し、再スキャンしてください".to_string(),
            ),
        };
    }
    ErrorSummary {
        category: "command_failed".to_string(),
        message: "クリーンアップ処理中にエラーが発生しました".to_string(),
        advice: Some(
            "Doctor 画面で状態を確認するか、再試行または手動手順をご確認ください".to_string(),
        ),
    }
}

/// Artifacts computed from a successful clean outcome. Single definition of
/// the skipped-details build and of the apfs-snapshot sudo special case,
/// shared by every consumer of a clean outcome.
struct CleanOkArtifacts {
    freed: u64,
    skipped: usize,
    skipped_details: Vec<SkippedDetail>,
    sudo_commands: Vec<String>,
}

fn clean_outcome_artifacts(target: &str, result: &CleanResult, home: &Path) -> CleanOkArtifacts {
    CleanOkArtifacts {
        freed: result.bytes_freed,
        skipped: result.skipped.len(),
        skipped_details: build_skipped_details(&result.skipped, home),
        sudo_commands: if target == "apfs-snapshot" {
            extract_apfs_sudo_commands(&result.skipped)
        } else {
            Vec::new()
        },
    }
}

/// What callers still need from a successful outcome once the owner has
/// updated the registry: the freed byte count and the skipped entry count.
struct CleanOkTotals {
    freed: u64,
    skipped: usize,
}

/// How the caller wants the job registry updated once a clean outcome is
/// known. Each variant mirrors one runner's exact finish call and event
/// sequence.
#[derive(Clone, Copy)]
enum CleanOutcomeMode<'a> {
    /// run_job: terminal clean; finish_with_details + one `done` event.
    Final,
    /// run_preview_job: finish_preview_with_details + `preview` and `done`.
    JobPreview {
        confirmations: &'a [ConfirmationRequirement],
    },
    /// run_batch item: set_preview_details + one `preview` event.
    BatchItemPreview {
        confirmations: &'a [ConfirmationRequirement],
    },
}

/// Single owner of everything that happens after a web clean outcome is
/// known: skipped details, the apfs-snapshot sudo special case, the job
/// registry transition, the emitted events and the error classification.
/// run_job, run_preview_job and run_batch all route through here so future
/// post-processing additions only need one edit.
///
/// `jobs` is the already-locked registry; `None` means the lock could not be
/// taken. Registry-backed steps are then skipped exactly like the original
/// per-site `if let Ok(mut jobs)` guards: run_job / run_preview_job stay
/// fully silent on failure, while run_batch still logs and classifies the
/// error and only skips the cancel of the submitted job.
fn finish_clean_outcome(
    jobs: Option<&mut JobRegistry>,
    job_id: u64,
    target: &str,
    outcome: &Result<CleanResult, anyhow::Error>,
    home: &Path,
    log_subject: &str,
    mode: CleanOutcomeMode<'_>,
) -> Result<CleanOkTotals, ErrorSummary> {
    let result = match outcome {
        Ok(result) => result,
        Err(e) => {
            let summary = classify_error_summary(e);
            let msg = summary.message.clone();
            match mode {
                CleanOutcomeMode::BatchItemPreview { .. } => {
                    eprintln!("[web] {log_subject} failed: {e:#}");
                    if let Some(jobs) = jobs {
                        let _ = jobs.cancel(job_id);
                    }
                }
                CleanOutcomeMode::Final => {
                    if let Some(jobs) = jobs {
                        eprintln!("[web] {log_subject} failed: {e:#}");
                        jobs.push_event(
                            job_id,
                            format_event("error", &format!("clean failed: {msg}")),
                        );
                        jobs.finish_with_details(
                            job_id,
                            0,
                            0,
                            false,
                            Vec::new(),
                            Some(summary.clone()),
                            Vec::new(),
                        );
                    }
                }
                CleanOutcomeMode::JobPreview { .. } => {
                    if let Some(jobs) = jobs {
                        eprintln!("[web] {log_subject} failed: {e:#}");
                        if jobs.fail_preview_with_summary(job_id, summary.clone()) {
                            jobs.push_event(
                                job_id,
                                format_event("error", &format!("preview failed: {msg}")),
                            );
                        }
                    }
                }
            }
            return Err(summary);
        }
    };
    let artifacts = clean_outcome_artifacts(target, result, home);
    if let Some(jobs) = jobs {
        match mode {
            CleanOutcomeMode::Final => {
                jobs.finish_with_details(
                    job_id,
                    artifacts.freed,
                    artifacts.skipped,
                    result.uses_trash,
                    artifacts.skipped_details,
                    None,
                    artifacts.sudo_commands,
                );
                jobs.push_event(
                    job_id,
                    format_event(
                        "done",
                        &format!(
                            "freed_bytes {} skipped {}",
                            artifacts.freed, artifacts.skipped
                        ),
                    ),
                );
            }
            CleanOutcomeMode::JobPreview { confirmations } => {
                if jobs.finish_preview_with_details(
                    job_id,
                    artifacts.freed,
                    artifacts.skipped,
                    confirmations.to_vec(),
                    artifacts.skipped_details,
                    artifacts.sudo_commands,
                ) {
                    jobs.push_event(
                        job_id,
                        format_event(
                            "preview",
                            &serde_json::json!({
                                "job_id": job_id,
                                "freed_bytes": artifacts.freed,
                                "skipped": artifacts.skipped,
                                "confirmations_required": confirmations,
                            })
                            .to_string(),
                        ),
                    );
                    jobs.push_event(
                        job_id,
                        format_event(
                            "done",
                            &serde_json::json!({
                                "job_id": job_id,
                                "state": "preview",
                                "freed_bytes": artifacts.freed,
                                "skipped": artifacts.skipped,
                            })
                            .to_string(),
                        ),
                    );
                }
            }
            CleanOutcomeMode::BatchItemPreview { confirmations } => {
                jobs.set_preview_details(
                    job_id,
                    artifacts.freed,
                    artifacts.skipped,
                    confirmations.to_vec(),
                    artifacts.skipped_details,
                    artifacts.sudo_commands,
                );
                jobs.push_event(
                    job_id,
                    format_event(
                        "preview",
                        &format!(
                            "freed_bytes {} skipped {}",
                            artifacts.freed, artifacts.skipped
                        ),
                    ),
                );
            }
        }
    }
    Ok(CleanOkTotals {
        freed: artifacts.freed,
        skipped: artifacts.skipped,
    })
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
    let sub: Option<String> = match value.get("sub") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => Some(s.clone()),
        Some(_) => return bad_request("invalid_body", "invalid body"),
    };
    let items = match parse_items_field(&value) {
        Ok(i) => i,
        Err(e) => return e,
    };
    let thin = match parse_thin_field(&target, &value) {
        Ok(t) => t,
        Err(e) => return e,
    };
    if let Err(resp) = ensure_mutually_exclusive_options(sub.as_deref(), items.as_deref(), thin) {
        return resp;
    }
    if let Err(resp) = validate_target_and_sub(&target, sub.as_deref(), &state.deps) {
        return resp;
    }
    if let Some(ref item_ids) = items {
        if let Err(resp) = validate_selected_items(&target, item_ids, &state.deps) {
            return resp;
        }
    }
    if let Err(resp) = ensure_not_serving_browser(
        req,
        &target,
        sub.as_deref(),
        items.as_deref(),
        &state.deps.home,
    ) {
        return resp;
    }
    match req_bool(&value, "dry_run") {
        Ok(true) => {}
        _ => return bad_request("invalid_body", "invalid body"),
    };
    let confirmations =
        resolve_confirmations(&target, sub.as_deref(), items.as_deref(), thin, &state.deps);
    let id = match lock_or_500(state.jobs.lock()) {
        Ok(mut jobs) => match jobs.submit_with_options(
            &target,
            sub.as_deref(),
            items.clone(),
            thin,
            confirmations.clone(),
        ) {
            Ok(id) => id,
            Err(e) => return http::error_response(e, false),
        },
        Err(e) => return e,
    };
    let reporter = crate::progress::DeepSuppressReporter;
    let params = WebCleanParams {
        sub,
        selected_items: items,
        approved_confirmations: Vec::new(),
        apfs_thin: thin,
    };
    let outcome = invoke_clean(&state.deps, &target, &params, true, &reporter);
    match outcome {
        Ok(result) => {
            let artifacts = clean_outcome_artifacts(&target, &result, &state.deps.home);
            let mut jobs = match lock_or_500(state.jobs.lock()) {
                Ok(g) => g,
                Err(e) => return e,
            };
            match jobs.get(id) {
                None => return not_found("unknown_job", "unknown job"),
                Some(view) if view.state != "preview" => return conflict("invalid_state"),
                _ => {}
            }
            jobs.set_preview_details(
                id,
                artifacts.freed,
                artifacts.skipped,
                confirmations.clone(),
                artifacts.skipped_details.clone(),
                artifacts.sudo_commands.clone(),
            );
            jobs.push_event(
                id,
                format_event(
                    "preview",
                    &format!(
                        "freed_bytes {} skipped {}",
                        artifacts.freed, artifacts.skipped
                    ),
                ),
            );
            http::json(
                202,
                &serde_json::json!({
                    "job_id": id,
                    "preview": {
                        "freed_bytes": artifacts.freed,
                        "skipped": artifacts.skipped,
                        "skipped_details": artifacts.skipped_details,
                        "confirmations_required": confirmations,
                        "sudo_commands": artifacts.sudo_commands,
                    }
                }),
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

fn parse_confirmed_warnings(req: &RawRequest) -> Result<Vec<String>, RawResponse> {
    if req.body.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(Vec::new());
    }
    let value = json_body(req)?;
    if !value.is_object() {
        return Err(bad_request("invalid_body", "invalid body"));
    }
    match value.get("confirmed_warnings") {
        None | Some(serde_json::Value::Null) => Ok(Vec::new()),
        Some(serde_json::Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for entry in arr {
                let Some(s) = entry.as_str() else {
                    return Err(bad_request("invalid_body", "invalid body"));
                };
                if s.is_empty() {
                    return Err(bad_request("invalid_body", "invalid body"));
                }
                out.push(s.to_string());
            }
            Ok(out)
        }
        Some(_) => Err(bad_request("invalid_body", "invalid body")),
    }
}

fn handle_jobs_confirm(req: &RawRequest, path: &str, state: &AppState) -> RawResponse {
    if state.deps.frozen {
        return conflict("frozen_mode");
    }
    let id = match job_id_from(path, "/confirm") {
        Some(id) => id,
        None => return not_found("unknown_job", "unknown job"),
    };
    let approved = match parse_confirmed_warnings(req) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let mut jobs = match lock_or_500(state.jobs.lock()) {
        Ok(g) => g,
        Err(e) => return e,
    };
    match jobs.confirm_with_warnings(id, approved) {
        Ok(()) => http::json(202, &serde_json::json!({"job_id": id})),
        Err(WebError::NotFound) => not_found("unknown_job", "unknown job"),
        Err(e) => http::error_response(e, false),
    }
}

/// Targets whose whole-clean run sweeps browser-family cache entries.
const BROWSER_FAMILY_CARRIER_TARGETS: &[&str] = &["hints", "library-caches", "app-support"];

fn serving_family_hits(
    family: crate::web::browser::BrowserFamily,
    target: &str,
    sub: Option<&str>,
    items: Option<&[String]>,
    home: &Path,
) -> bool {
    use crate::hint::apps::{browser_family_for_hint_name, browser_family_for_path};
    let family = family.as_str();
    if family == "unknown" {
        return false;
    }
    if let Some(sub) = sub {
        return browser_family_for_hint_name(sub) == Some(family);
    }
    if let Some(items) = items {
        return items.iter().any(|id| {
            browser_family_for_path(id) == Some(family)
                || browser_family_for_hint_name(id) == Some(family)
        });
    }
    if !BROWSER_FAMILY_CARRIER_TARGETS.contains(&target) {
        return false;
    }
    // Bare whole-cleaner job: approximate the run set statelessly. The
    // family counts as present iff its tables still claim an entry in the
    // target's item universe AND one of its cache roots exists on disk --
    // a handful of stat calls, never a selectable_items walk and no size
    // computation, so a root that only holds below-threshold debris still
    // refuses the job. The approximation is therefore wider than the true
    // run set (conservative: a false refusal beats touching the serving
    // browser's caches). Families without table entries (Safari, Firefox)
    // never reach this path; a root whose existence cannot be determined
    // (stat error) counts as present, the conservative side.
    bare_run_set_contains(family, target, home)
}

/// The bare-target run set approximation: where the family's cache roots
/// live for `target` and whether any of them exists. Roots come from the
/// existing tables, resolved against the same home the cleaners use:
/// hints maps the family over the KNOWN_ENTRIES display names (each entry
/// keeps its own base dir), library-caches / app-support take the path
/// suffix table's vendor root under the target's base dir.
///
/// Fail-closed: the guard only ever stats the classified family's own
/// roots, so a root whose existence cannot be determined (stat error)
/// counts as present and refuses the job, while a missing parent stays
/// `Ok(false)` (browser not installed) and passes.
fn bare_run_set_contains(family: &str, target: &str, home: &Path) -> bool {
    use crate::hint::apps::{browser_family_cache_root, browser_family_hint_roots};
    use crate::hint::BaseDir;
    let roots = match target {
        "hints" => browser_family_hint_roots(family),
        "library-caches" => browser_family_cache_root(family)
            .map(|root| vec![(BaseDir::Caches, root)])
            .unwrap_or_default(),
        "app-support" => browser_family_cache_root(family)
            .map(|root| vec![(BaseDir::AppSupport, root)])
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    roots.iter().any(|(base, root)| {
        crate::hint::base_path(home, *base)
            .join(root)
            .try_exists()
            .unwrap_or(true)
    })
}

fn ensure_not_serving_browser(
    req: &RawRequest,
    target: &str,
    sub: Option<&str>,
    items: Option<&[String]>,
    home: &Path,
) -> Result<(), RawResponse> {
    let family = crate::web::browser::classify_browser(&req.headers);
    if serving_family_hits(family, target, sub, items, home) {
        return Err(conflict("serving_browser"));
    }
    Ok(())
}

fn validate_target_and_sub(
    target: &str,
    sub: Option<&str>,
    deps: &WebDeps,
) -> Result<(), RawResponse> {
    if !crate::web::is_web_job_supported_target(target) {
        return Err(bad_request("unsupported_target", "unsupported target"));
    }
    if !deps.target_list.iter().any(|(n, _)| n == target) {
        return Err(not_found("unknown_target", "unknown target"));
    }
    if let Some(s) = sub {
        if !sub_is_valid(target, s, deps) {
            return Err(bad_request("unsupported_sub", "unsupported sub-target"));
        }
    }
    Ok(())
}

fn handle_jobs_preview(req: &RawRequest, state: &AppState) -> RawResponse {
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
    match opt_bool_field(&value, "dry_run") {
        Ok(Some(false)) => return bad_request("invalid_body", "invalid body"),
        Ok(_) => {}
        Err(e) => return e,
    }
    let sub: Option<String> = match value.get("sub") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => Some(s.clone()),
        Some(_) => return bad_request("invalid_body", "invalid body"),
    };
    let items = match parse_items_field(&value) {
        Ok(i) => i,
        Err(e) => return e,
    };
    let thin = match parse_thin_field(&target, &value) {
        Ok(t) => t,
        Err(e) => return e,
    };
    if let Err(resp) = ensure_mutually_exclusive_options(sub.as_deref(), items.as_deref(), thin) {
        return resp;
    }
    if let Err(resp) = validate_target_and_sub(&target, sub.as_deref(), &state.deps) {
        return resp;
    }
    if let Some(ref item_ids) = items {
        if let Err(resp) = validate_selected_items(&target, item_ids, &state.deps) {
            return resp;
        }
    }
    if let Err(resp) = ensure_not_serving_browser(
        req,
        &target,
        sub.as_deref(),
        items.as_deref(),
        &state.deps.home,
    ) {
        return resp;
    }
    let confirmations =
        resolve_confirmations(&target, sub.as_deref(), items.as_deref(), thin, &state.deps);
    let id = match lock_or_500(state.jobs.lock()) {
        Ok(mut jobs) => match jobs.submit_preview_with_options(
            &target,
            sub.as_deref(),
            items,
            thin,
            confirmations,
        ) {
            Ok(id) => {
                let mut collector = DigestCollector::new("preview", &target);
                let init = collector.record_init(&target, 1, Duration::ZERO);
                jobs.push_digest(id, init);
                id
            }
            Err(e) => return http::error_response(e, false),
        },
        Err(e) => return e,
    };
    http::json(
        202,
        &serde_json::json!({"job_id": id, "state": "previewing"}),
    )
}

pub fn run_preview_job(state: &AppState, id: u64) {
    let (target, params) = match state.jobs.lock() {
        Ok(jobs) => match jobs.clean_params(id) {
            Some(pair) => pair,
            None => return,
        },
        Err(_) => return,
    };
    let start = Instant::now();
    let collector = Mutex::new(DigestCollector::new("preview", &target));
    if let Ok(mut c) = collector.lock() {
        let _ = c.record_init(&target, 1, Duration::ZERO);
    }
    let outcome = run_with_heartbeat(
        state,
        &collector,
        start,
        |digest| {
            if let Ok(mut jobs) = state.jobs.lock() {
                jobs.push_digest(id, digest);
            }
        },
        || {
            let reporter = WebProgressReporter::new(state, id, &collector, start);
            invoke_clean(&state.deps, &target, &params, true, &reporter)
        },
    );
    let confirmations = resolve_confirmations(
        &target,
        params.sub.as_deref(),
        params.selected_items.as_deref(),
        params.apfs_thin,
        &state.deps,
    );
    let _ = finish_clean_outcome(
        state.jobs.lock().ok().as_deref_mut(),
        id,
        &target,
        &outcome,
        &state.deps.home,
        &format!("job {id} preview"),
        CleanOutcomeMode::JobPreview {
            confirmations: &confirmations,
        },
    );
}

fn parse_batch_items(value: &serde_json::Value) -> Result<Vec<BatchItemSpec>, RawResponse> {
    let raw_items = value
        .get("items")
        .or_else(|| value.get("targets"))
        .and_then(|v| v.as_array())
        .ok_or_else(|| bad_request("invalid_body", "invalid body"))?;
    if raw_items.is_empty() || raw_items.len() > 100 {
        return Err(bad_request("invalid_body", "invalid body"));
    }
    let mut specs = Vec::with_capacity(raw_items.len());
    for entry in raw_items {
        if let Some(s) = entry.as_str() {
            specs.push(BatchItemSpec {
                target: s.to_string(),
                sub: None,
                items: None,
                thin: None,
            });
        } else if let Some(obj) = entry.as_object() {
            let target = obj
                .get("target")
                .and_then(|v| v.as_str())
                .ok_or_else(|| bad_request("invalid_body", "invalid body"))?;
            let sub = match obj.get("sub") {
                None | Some(serde_json::Value::Null) => None,
                Some(serde_json::Value::String(s)) => Some(s.clone()),
                Some(_) => return Err(bad_request("invalid_body", "invalid body")),
            };
            let items = parse_items_field(entry)?;
            let thin = parse_thin_field(target, entry)?;
            ensure_mutually_exclusive_options(sub.as_deref(), items.as_deref(), thin)?;
            specs.push(BatchItemSpec {
                target: target.to_string(),
                sub,
                items,
                thin,
            });
        } else {
            return Err(bad_request("invalid_body", "invalid body"));
        }
    }
    Ok(specs)
}

fn handle_batches_create(req: &RawRequest, state: &AppState) -> RawResponse {
    if state.deps.frozen {
        return conflict("frozen_mode");
    }
    let value = match json_body(req) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let items = match parse_batch_items(&value) {
        Ok(items) => items,
        Err(e) => return e,
    };
    for item in &items {
        if let Err(resp) = validate_target_and_sub(&item.target, item.sub.as_deref(), &state.deps) {
            return resp;
        }
        if let Some(ref item_ids) = item.items {
            if let Err(resp) = validate_selected_items(&item.target, item_ids, &state.deps) {
                return resp;
            }
        }
        if let Err(resp) = ensure_not_serving_browser(
            req,
            &item.target,
            item.sub.as_deref(),
            item.items.as_deref(),
            &state.deps.home,
        ) {
            return resp;
        }
    }
    let first_target = items[0].target.clone();
    let count = items.len();
    let id = match lock_or_500(state.batches.lock()) {
        Ok(mut batches) => match batches.create(items) {
            Ok(id) => {
                let mut collector = DigestCollector::new("preview", &first_target);
                let init = collector.record_init(&first_target, count, Duration::ZERO);
                batches.push_digest(id, init);
                id
            }
            Err(e) => return http::error_response(e, false),
        },
        Err(e) => return e,
    };
    http::json(
        202,
        &serde_json::json!({"batch_id": id, "state": "previewing"}),
    )
}

fn handle_batches_get(path: &str, state: &AppState) -> RawResponse {
    let id = match batch_id_from(path, "") {
        Some(id) => id,
        None => return not_found("unknown_batch", "unknown batch"),
    };
    match lock_or_500(state.batches.lock()) {
        Ok(batches) => match batches.get(id) {
            Some(view) => http::json(200, &serde_json::json!({"batch": view})),
            None => not_found("unknown_batch", "unknown batch"),
        },
        Err(e) => e,
    }
}

fn handle_batches_events(path: &str, state: &AppState) -> RawResponse {
    let id = match batch_id_from(path, "/events") {
        Some(id) => id,
        None => return not_found("unknown_batch", "unknown batch"),
    };
    match lock_or_500(state.batches.lock()) {
        Ok(batches) => match batches.get(id) {
            Some(view) => {
                let body: String = view.events_tail.concat();
                http::text(200, body, "text/event-stream")
            }
            None => not_found("unknown_batch", "unknown batch"),
        },
        Err(e) => e,
    }
}

pub fn run_batch(state: &AppState, id: u64) {
    let items = match state.batches.lock() {
        Ok(batches) => match batches.items(id) {
            Some(items) => items,
            None => return,
        },
        Err(_) => return,
    };
    let total = items.len();
    let start = Instant::now();
    let first_target = items.first().map(|i| i.target.as_str()).unwrap_or("batch");
    let collector = Mutex::new(DigestCollector::new("preview", first_target));
    if let Ok(mut c) = collector.lock() {
        let _ = c.record_init(first_target, total, Duration::ZERO);
    }
    let mut cumulative_bytes: u64 = 0;
    let mut any_ok = false;

    run_with_heartbeat(
        state,
        &collector,
        start,
        |digest| {
            if let Ok(mut batches) = state.batches.lock() {
                batches.push_digest(id, digest);
            }
        },
        || {
            let reporter = BatchProgressReporter {
                state,
                batch_id: id,
                collector: &collector,
                start,
            };
            for (idx, item) in items.iter().enumerate() {
                if state.stop.load(Ordering::SeqCst) {
                    break;
                }
                let start_digest = collector.lock().ok().map(|mut c| {
                    c.set_target(&item.target, total);
                    c.set_progress(idx, total, cumulative_bytes);
                    c.force_digest(start.elapsed())
                });
                if let Some(d) = start_digest {
                    if let Ok(mut batches) = state.batches.lock() {
                        batches.push_digest(id, d);
                    }
                }
                let confirmations = resolve_confirmations(
                    &item.target,
                    item.sub.as_deref(),
                    item.items.as_deref(),
                    item.thin,
                    &state.deps,
                );
                let job_res = state.jobs.lock().ok().map(|mut jobs| {
                    jobs.submit_with_options(
                        &item.target,
                        item.sub.as_deref(),
                        item.items.clone(),
                        item.thin,
                        confirmations.clone(),
                    )
                });
                let item_result = match job_res {
                    Some(Ok(job_id)) => {
                        let params = WebCleanParams {
                            sub: item.sub.clone(),
                            selected_items: item.items.clone(),
                            approved_confirmations: Vec::new(),
                            apfs_thin: item.thin,
                        };
                        let outcome =
                            invoke_clean(&state.deps, &item.target, &params, true, &reporter);
                        match finish_clean_outcome(
                            state.jobs.lock().ok().as_deref_mut(),
                            job_id,
                            &item.target,
                            &outcome,
                            &state.deps.home,
                            &format!("batch {id} item {} preview", item.target),
                            CleanOutcomeMode::BatchItemPreview {
                                confirmations: &confirmations,
                            },
                        ) {
                            Ok(totals) => {
                                cumulative_bytes = cumulative_bytes.saturating_add(totals.freed);
                                any_ok = true;
                                BatchItemResult {
                                    target: item.target.clone(),
                                    sub: item.sub.clone(),
                                    job_id: Some(job_id),
                                    preview: Some(PreviewSummary {
                                        freed_bytes: totals.freed,
                                        skipped: totals.skipped,
                                        confirmations_required: confirmations,
                                    }),
                                    error: None,
                                    error_summary: None,
                                }
                            }
                            Err(summary) => BatchItemResult {
                                target: item.target.clone(),
                                sub: item.sub.clone(),
                                job_id: None,
                                preview: None,
                                error: Some(summary.message.clone()),
                                error_summary: Some(summary),
                            },
                        }
                    }
                    Some(Err(WebError::Conflict { code })) => BatchItemResult {
                        target: item.target.clone(),
                        sub: item.sub.clone(),
                        job_id: None,
                        preview: None,
                        error: Some(code.to_string()),
                        error_summary: None,
                    },
                    _ => BatchItemResult {
                        target: item.target.clone(),
                        sub: item.sub.clone(),
                        job_id: None,
                        preview: None,
                        error: Some("internal".to_string()),
                        error_summary: None,
                    },
                };
                if let Ok(mut batches) = state.batches.lock() {
                    batches.record_item(id, item_result);
                }
                let done_digest = collector.lock().ok().and_then(|mut c| {
                    c.record_snapshot_tick(
                        &item.target,
                        idx + 1,
                        total,
                        cumulative_bytes,
                        start.elapsed(),
                    )
                });
                if let Some(d) = done_digest {
                    if let Ok(mut batches) = state.batches.lock() {
                        batches.push_digest(id, d);
                    }
                }
            }
        },
    );

    if let Ok(mut batches) = state.batches.lock() {
        batches.finish(id, !any_ok && !items.is_empty());
    }
}

// WHY detached run: confirm only flips state, so the real clean borrows process-lifetime AppState here.
pub fn run_job(state: &AppState, id: u64) {
    let start = Instant::now();
    let collector = Mutex::new(DigestCollector::new("clean", ""));
    let (target, params) = match state.jobs.lock() {
        Ok(mut jobs) => {
            let (target, params) = match jobs.clean_params(id) {
                Some(pair) => pair,
                None => return,
            };
            jobs.push_event(id, format_event("started", "running"));
            if let Ok(mut c) = collector.lock() {
                let init = c.record_init(&target, 0, Duration::ZERO);
                jobs.push_digest(id, init);
            }
            (target, params)
        }
        Err(_) => return,
    };
    let outcome = run_with_heartbeat(
        state,
        &collector,
        start,
        |digest| {
            if let Ok(mut jobs) = state.jobs.lock() {
                jobs.push_digest(id, digest);
            }
        },
        || {
            let reporter = WebProgressReporter::new(state, id, &collector, start);
            invoke_clean(&state.deps, &target, &params, false, &reporter)
        },
    );
    let _ = finish_clean_outcome(
        state.jobs.lock().ok().as_deref_mut(),
        id,
        &target,
        &outcome,
        &state.deps.home,
        &format!("job {id} clean"),
        CleanOutcomeMode::Final,
    );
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

fn handle_session(req: &RawRequest) -> RawResponse {
    let family = crate::web::browser::classify_browser(&req.headers);
    http::json(
        200,
        &serde_json::json!({ "serving_browser": family.as_str() }),
    )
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
        (HttpMethod::Post, "/api/auth/resume") => handle_resume(req, state),
        (HttpMethod::Post, "/api/server/shutdown") => handle_server_shutdown(state),
        (HttpMethod::Get, "/api/session") => handle_session(req),
        (HttpMethod::Get, "/api/views/scan") => handle_views_scan(state),
        (HttpMethod::Get, "/api/views/scan/status") => handle_views_scan_status(state),
        (HttpMethod::Get, "/api/views/scan/events") => handle_views_scan_events(state),
        (HttpMethod::Post, "/api/views/scan/refresh") => {
            if let Ok(mut snapshot) = state.snapshot.lock() {
                snapshot.stale = true;
            }
            http::json(202, &serde_json::json!({"accepted": true}))
        }
        (HttpMethod::Get, "/api/views/targets") => handle_views_targets(state),
        (HttpMethod::Get, path) if target_items_name_from(path).is_some() => {
            handle_targets_items(path, state)
        }
        (HttpMethod::Get, "/api/views/history") => handle_views_history(state),
        (HttpMethod::Get, "/api/views/doctor") => handle_views_doctor(state),
        (HttpMethod::Get, "/api/views/explore-map") => handle_views_explore_map(),
        (HttpMethod::Post, "/api/explore/scan") => handle_explore_scan(req, state),
        (HttpMethod::Get, "/api/explore/events") => handle_explore_events(state),
        (HttpMethod::Get, "/api/explore/results") => handle_explore_results(state),
        (HttpMethod::Post, "/api/explore/clean") => handle_explore_clean(req, state),
        (HttpMethod::Post, "/api/explore/reveal") => handle_explore_reveal(req, state),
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
        (HttpMethod::Post, "/api/jobs/preview") => handle_jobs_preview(req, state),
        (HttpMethod::Post, "/api/batches") => handle_batches_create(req, state),
        (HttpMethod::Get, path)
            if path.starts_with("/api/batches/") && path.ends_with("/events") =>
        {
            handle_batches_events(path, state)
        }
        (HttpMethod::Get, path) if path.starts_with("/api/batches/") => {
            handle_batches_get(path, state)
        }
        (HttpMethod::Get, path) if path.starts_with("/api/jobs/") && path.ends_with("/events") => {
            handle_jobs_events(path, state)
        }
        (HttpMethod::Post, path)
            if path.starts_with("/api/jobs/") && path.ends_with("/confirm") =>
        {
            handle_jobs_confirm(req, path, state)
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
            clean_with_options: None,
            target_list: vec![("uv".to_string(), "Uv cache".to_string())],
            hint_runner: Arc::new(crate::test_helpers::MockRunner::new()),
            explore_runner: Arc::new(crate::test_helpers::MockRunner::new()),
            config_path: dir.path().join("config.toml"),
        }
    }

    fn test_state_with_deps(deps: WebDeps) -> AppState {
        let token = auth::generate_token();
        AppState {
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
            scan_progress: Mutex::new(crate::web::jobs::ScanStreamState::default()),
            explore: Mutex::new(crate::web::jobs::ExploreStreamState::default()),
            batches: Mutex::new(crate::web::jobs::BatchRegistry::default()),
            config_lock: Mutex::new(()),
            token,
            resume_secret: auth::generate_resume_secret(),
            stop: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    fn test_state_in(dir: &tempfile::TempDir) -> AppState {
        test_state_with_deps(test_deps_in(dir))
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

    fn request_with_headers(
        method: HttpMethod,
        path: &str,
        port: u16,
        token: &str,
        extra: &[(&str, &str)],
    ) -> RawRequest {
        let mut headers = vec![
            ("Host".to_string(), format!("127.0.0.1:{port}")),
            ("X-Sasurahime-Token".to_string(), token.to_string()),
        ];
        for (key, value) in extra {
            headers.push((key.to_string(), value.to_string()));
        }
        RawRequest {
            method,
            path: path.to_string(),
            query: String::new(),
            headers,
            body: Vec::new(),
            bound_port: port,
        }
    }

    #[test]
    fn session_reports_serving_browser_from_headers() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let token = state.token.hex();

        let req = request_with_headers(
            HttpMethod::Get,
            "/api/session",
            8471,
            &token,
            &[("Sec-CH-UA", "\"Chromium\";v=\"131\", \"Brave\";v=\"1.83\"")],
        );
        let resp = handle_api(&req, &state, 0);
        assert_eq!(resp.status, 200);
        let value: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(value["serving_browser"], "brave");

        let req = request_with_headers(HttpMethod::Get, "/api/session", 8471, &token, &[]);
        let resp = handle_api(&req, &state, 0);
        assert_eq!(resp.status, 200);
        let value: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(value["serving_browser"], "unknown");
    }

    #[test]
    fn jobs_reject_the_serving_browsers_caches() {
        let tmp = tempfile::TempDir::new().unwrap();
        // test_state_in の target_list は ["uv"] のみ: ガードはバリデーション
        // 通過後に置かれるため "hints" はそこで 404 になり 409 が観測できない。
        // jobs_create_with_valid_sub_previews と同じ型にはめ、hints を受理可能
        // にしてからガードを検証する。
        let mut deps = test_deps_in(&tmp);
        deps.target_list = vec![("hints".to_string(), "Known app hints".to_string())];
        deps.clean_by_name =
            Arc::new(|_, _, _, _| Ok(crate::cleaner::CleanResult::freed("hints", 0, false)));
        let state = test_state_with_deps(deps);
        let token = state.token.hex();
        let brave = [("Sec-CH-UA", "\"Brave\";v=\"1.83\"")];

        // 形状①: sub ジョブ
        let req = request_with_headers(HttpMethod::Post, "/api/jobs", 8471, &token, &brave);
        let mut req = req;
        req.body = br#"{"target":"hints","sub":"Brave Browser","dry_run":true}"#.to_vec();
        let resp = handle_api(&req, &state, 0);
        assert_eq!(resp.status, 409);
        assert!(String::from_utf8_lossy(&resp.body).contains("serving_browser"));

        // 形状③ (裸ターゲット) は実 run set 近似に移った:
        // bare_jobs_* の 2 テストが 409 / 成立の両側を pin する。

        // 接続中でないファミリーは通る
        let req = request_with_headers(HttpMethod::Post, "/api/jobs", 8471, &token, &brave);
        let mut req = req;
        req.body = br#"{"target":"hints","sub":"Google Chrome","dry_run":true}"#.to_vec();
        let resp = handle_api(&req, &state, 0);
        assert_ne!(resp.status, 409);

        // Unknown ヘッダでは何も拒否されない (fail-open)
        let req = post(
            "/api/jobs",
            br#"{"target":"hints","sub":"Brave Browser","dry_run":true}"#.to_vec(),
            8471,
            &token,
        );
        let resp = handle_api(&req, &state, 0);
        assert_ne!(resp.status, 409);
    }

    #[test]
    fn jobs_reject_the_serving_browsers_hint_items() {
        let tmp = tempfile::TempDir::new().unwrap();
        // 形状②の items ID は hints の selectable_items 由来の display_name 形:
        // ガードが items をパス形状としてしか見ないと "Brave Browser" が
        // 素通りする。検証を通すには実ファイルが閾値を超えて列挙される
        // 必要があるため、tests/web.rs と同じ 65 MB シードで temp HOME を
        // 用意する (tests/hints.rs の 80 MB 先例と同型)。
        let caches = tmp.path().join("Library/Caches");
        std::fs::create_dir_all(caches.join("BraveSoftware")).unwrap();
        std::fs::write(
            caches.join("BraveSoftware/data.bin"),
            vec![0u8; 65 * 1024 * 1024],
        )
        .unwrap();
        std::fs::create_dir_all(tmp.path().join("Library/Logs/DiagnosticReports")).unwrap();
        std::fs::write(
            tmp.path().join("Library/Logs/DiagnosticReports/data.bin"),
            vec![0u8; 2 * 1024 * 1024],
        )
        .unwrap();

        let mut deps = test_deps_in(&tmp);
        deps.target_list = vec![("hints".to_string(), "Known app hints".to_string())];
        deps.clean_by_name =
            Arc::new(|_, _, _, _| Ok(crate::cleaner::CleanResult::freed("hints", 0, false)));
        let home = tmp.path().to_path_buf();
        deps.list_cleaners = Arc::new(move || {
            vec![Box::new(crate::hint::KnownAppHintsCleaner::new(
                &home,
                Box::new(crate::test_helpers::MockRunner::new()),
            )) as Box<dyn crate::cleaner::Cleaner>]
        });
        let state = test_state_with_deps(deps);
        let token = state.token.hex();
        let brave = [("Sec-CH-UA", "\"Brave\";v=\"1.83\"")];

        // display_name 形 ID の items は serving browser 自身の行に届く
        let req = request_with_headers(HttpMethod::Post, "/api/jobs", 8471, &token, &brave);
        let mut req = req;
        req.body = br#"{"target":"hints","items":["Brave Browser"],"dry_run":true}"#.to_vec();
        let resp = handle_api(&req, &state, 0);
        assert_eq!(resp.status, 409);
        assert!(String::from_utf8_lossy(&resp.body).contains("serving_browser"));

        // ブラウザでない表示名 (同じ setup で列挙される行) は通る
        let req = request_with_headers(HttpMethod::Post, "/api/jobs", 8471, &token, &brave);
        let mut req = req;
        req.body = br#"{"target":"hints","items":["Diagnostic Reports"],"dry_run":true}"#.to_vec();
        let resp = handle_api(&req, &state, 0);
        assert!((200..300).contains(&resp.status));
    }

    fn bare_target_deps_in(dir: &tempfile::TempDir) -> WebDeps {
        // 裸ターゲットの 3 キャリアを検証可能にする target_list。
        let mut deps = test_deps_in(dir);
        deps.target_list = vec![
            ("hints".to_string(), "Known app hints".to_string()),
            ("library-caches".to_string(), "App caches".to_string()),
            ("app-support".to_string(), "App support".to_string()),
        ];
        deps.clean_by_name =
            Arc::new(|_, _, _, _| Ok(crate::cleaner::CleanResult::freed("hints", 0, false)));
        deps
    }

    #[test]
    fn bare_jobs_pass_when_the_serving_family_has_no_cache_root() {
        // PBI 02: 裸ターゲットはキャリア一括拒否ではなく実 run set の近似
        // で判定する。表にエントリのない Safari や、キャッシュルートが存在
        // しない Brave の裸ジョブは 409 にならない (誤 409 の修正)。
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_with_deps(bare_target_deps_in(&tmp));
        let token = state.token.hex();
        let safari = [(
            "User-Agent",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.4 Safari/605.1.15",
        )];
        let brave = [("Sec-CH-UA", "\"Brave\";v=\"1.83\"")];

        // Safari: hints の既知エントリに Safari ファミリーが無い -> 成立
        let req = request_with_headers(HttpMethod::Post, "/api/jobs", 8471, &token, &safari);
        let mut req = req;
        req.body = br#"{"target":"hints","dry_run":true}"#.to_vec();
        let resp = handle_api(&req, &state, 0);
        assert_ne!(resp.status, 409);

        // Brave: キャッシュルートが存在しない -> 裸 library-caches は成立
        // (修正前はキャリア一括で 409 だった誤拒否)
        let req = request_with_headers(HttpMethod::Post, "/api/jobs", 8471, &token, &brave);
        let mut req = req;
        req.body = br#"{"target":"library-caches","dry_run":true}"#.to_vec();
        let resp = handle_api(&req, &state, 0);
        assert_ne!(resp.status, 409);

        // Brave: 裸 hints もルートが無ければ成立
        let req = request_with_headers(HttpMethod::Post, "/api/jobs", 8471, &token, &brave);
        let mut req = req;
        req.body = br#"{"target":"hints","dry_run":true}"#.to_vec();
        let resp = handle_api(&req, &state, 0);
        assert_ne!(resp.status, 409);

        // Brave: 裸 app-support も同様に成立
        let req = request_with_headers(HttpMethod::Post, "/api/jobs", 8471, &token, &brave);
        let mut req = req;
        req.body = br#"{"target":"app-support","dry_run":true}"#.to_vec();
        let resp = handle_api(&req, &state, 0);
        assert_ne!(resp.status, 409);

        // Unknown ヘッダの裸ターゲットは何も拒否されない (fail-open)
        let req = post(
            "/api/jobs",
            br#"{"target":"hints","dry_run":true}"#.to_vec(),
            8471,
            &token,
        );
        let resp = handle_api(&req, &state, 0);
        assert_ne!(resp.status, 409);
    }

    #[test]
    fn bare_jobs_still_reject_when_the_serving_family_cache_root_exists() {
        let tmp = tempfile::TempDir::new().unwrap();
        // 存在確認は閾値を超える中身を要求しない: 空ディレクトリのシードで
        // ルートありとみなす (浅い近似の pin)。
        std::fs::create_dir_all(tmp.path().join("Library/Caches/BraveSoftware")).unwrap();
        std::fs::create_dir_all(tmp.path().join("Library/Application Support/BraveSoftware"))
            .unwrap();

        let state = test_state_with_deps(bare_target_deps_in(&tmp));
        let token = state.token.hex();
        let brave = [("Sec-CH-UA", "\"Brave\";v=\"1.83\"")];
        let chrome = [(
            "Sec-CH-UA",
            "\"Chromium\";v=\"131\", \"Google Chrome\";v=\"131\"",
        )];
        let safari = [(
            "User-Agent",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.4 Safari/605.1.15",
        )];

        // Brave: 裸 hints は既知エントリのルート (Caches/BraveSoftware) が
        // 存在するので 409
        let req = request_with_headers(HttpMethod::Post, "/api/jobs", 8471, &token, &brave);
        let mut req = req;
        req.body = br#"{"target":"hints","dry_run":true}"#.to_vec();
        let resp = handle_api(&req, &state, 0);
        assert_eq!(resp.status, 409);
        assert!(String::from_utf8_lossy(&resp.body).contains("serving_browser"));

        // Brave: 裸 library-caches も 409
        let req = request_with_headers(HttpMethod::Post, "/api/jobs", 8471, &token, &brave);
        let mut req = req;
        req.body = br#"{"target":"library-caches","dry_run":true}"#.to_vec();
        let resp = handle_api(&req, &state, 0);
        assert_eq!(resp.status, 409);

        // Brave: 裸 app-support も 409
        let req = request_with_headers(HttpMethod::Post, "/api/jobs", 8471, &token, &brave);
        let mut req = req;
        req.body = br#"{"target":"app-support","dry_run":true}"#.to_vec();
        let resp = handle_api(&req, &state, 0);
        assert_eq!(resp.status, 409);

        // Chrome: library-caches 側の Chrome ルート (Caches/Google) は無い
        // ので裸 library-caches は成立 (キャッシュ無しの誤 409 を防ぐ)
        let req = request_with_headers(HttpMethod::Post, "/api/jobs", 8471, &token, &chrome);
        let mut req = req;
        req.body = br#"{"target":"library-caches","dry_run":true}"#.to_vec();
        let resp = handle_api(&req, &state, 0);
        assert_ne!(resp.status, 409);

        // Safari: BraveSoftware が存在しても Safari は表に無いので成立
        let req = request_with_headers(HttpMethod::Post, "/api/jobs", 8471, &token, &safari);
        let mut req = req;
        req.body = br#"{"target":"hints","dry_run":true}"#.to_vec();
        let resp = handle_api(&req, &state, 0);
        assert_ne!(resp.status, 409);
    }

    #[test]
    fn bare_jobs_refuse_when_the_cache_root_cannot_be_determined() {
        // stat がエラーになるとき (ここでは基底ディレクトリの位置にファイル
        // があるので ENOTDIR) は「ルート無し」ではなく保守側の 409 に倒す:
        // 判定不能を素通りさせると、既知の危険なファミリーの裸ジョブが検査
        // をすり抜ける。存在しない親 (Ok(false)) は拒否にならない。
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("Library")).unwrap();
        std::fs::write(tmp.path().join("Library/Caches"), b"not a dir").unwrap();

        let state = test_state_with_deps(bare_target_deps_in(&tmp));
        let token = state.token.hex();
        let brave = [("Sec-CH-UA", "\"Brave\";v=\"1.83\"")];

        let req = request_with_headers(HttpMethod::Post, "/api/jobs", 8471, &token, &brave);
        let mut req = req;
        req.body = br#"{"target":"library-caches","dry_run":true}"#.to_vec();
        let resp = handle_api(&req, &state, 0);
        assert_eq!(resp.status, 409);
        assert!(String::from_utf8_lossy(&resp.body).contains("serving_browser"));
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
        let state = test_state_with_deps(deps);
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
        let state = test_state_with_deps(deps);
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
        let state = test_state_with_deps(deps);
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
        let state = Arc::new(test_state_with_deps(deps));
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
        let state = test_state_with_deps(deps);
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
        let state = test_state_with_deps(deps);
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
        let state = test_state_with_deps(deps);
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
        let state = test_state_with_deps(deps);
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
        let state = test_state_with_deps(deps);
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
        let state = test_state_with_deps(deps);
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
        let state = test_state_with_deps(deps);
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
        let state = test_state_with_deps(deps);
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
    fn failed_and_zero_byte_jobs_record_no_history() {
        // HOME pointed at a tempdir makes a (buggy) history write observable
        // instead of polluting the developer's real history. The swap is
        // serialized under TEST_LOCK because HOME is process-global, like the
        // batch.rs history probes. Two jobs run: one whose real clean fails,
        // one that frees zero bytes. Neither may reach the recording guard.
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let _lock = crate::context::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let _guard = crate::test_helpers::EnvGuard::set("HOME", &home.to_string_lossy());
        let history_path = home.join(".local/share/sasurahime/history.json");

        // Failed real clean: the preview succeeds, the terminal clean errors.
        let mut deps = test_deps_in(&tmp);
        deps.clean_by_name = Arc::new(|_, _, dry, _| {
            if dry {
                return Ok(crate::cleaner::CleanResult::freed("uv", 1, false));
            }
            anyhow::bail!("clean exploded")
        });
        let state = test_state_with_deps(deps);
        let hex = state.token.hex();
        let resp = handle_api(
            &post(
                "/api/jobs",
                br#"{"target":"uv","dry_run":true}"#.to_vec(),
                8471,
                &hex,
            ),
            &state,
            0,
        );
        assert_eq!(resp.status, 202);
        let id = serde_json::from_slice::<serde_json::Value>(&resp.body).unwrap()["job_id"]
            .as_u64()
            .unwrap();
        let resp = handle_api(
            &post(&format!("/api/jobs/{id}/confirm"), Vec::new(), 8471, &hex),
            &state,
            0,
        );
        assert_eq!(resp.status, 202);
        run_job(&state, id);
        let view = state.jobs.lock().unwrap().get(id).unwrap();
        assert_eq!(view.state, "done");
        assert!(!history_path.exists(), "a failed job must not be recorded");

        // Zero-byte real run: the owner's guard short-circuits before any I/O.
        let mut deps = test_deps_in(&tmp);
        deps.clean_by_name = Arc::new(|_, _, _, _| Ok(crate::cleaner::CleanResult::empty("uv")));
        let state = test_state_with_deps(deps);
        let hex = state.token.hex();
        let resp = handle_api(
            &post(
                "/api/jobs",
                br#"{"target":"uv","dry_run":true}"#.to_vec(),
                8471,
                &hex,
            ),
            &state,
            0,
        );
        assert_eq!(resp.status, 202);
        let id = serde_json::from_slice::<serde_json::Value>(&resp.body).unwrap()["job_id"]
            .as_u64()
            .unwrap();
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
        assert!(
            !history_path.exists(),
            "a zero-byte real run must not be recorded"
        );
    }

    #[test]
    fn explore_clean_records_the_owner_shaped_history_entry() {
        // HOME pointed at a tempdir makes the recording observable (the owner
        // resolves HOME itself), serialized under TEST_LOCK like the other
        // HOME-scoped probes. Pins the full content contract: cleaner name,
        // freed bytes, skipped count, trash flag and the owner's timestamp
        // format.
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("config.toml"), "trash_mode = false\n").unwrap();
        let unmanaged = tmp.path().join(".cache/huge-unmanaged");
        std::fs::create_dir_all(&unmanaged).unwrap();
        std::fs::write(unmanaged.join("blob.bin"), vec![b'h'; 4096]).unwrap();

        let home = tmp.path().canonicalize().unwrap();
        let _lock = crate::context::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let _guard = crate::test_helpers::EnvGuard::set("HOME", &home.to_string_lossy());
        let history_path = home.join(".local/share/sasurahime/history.json");

        let state = test_state_in(&tmp);
        let token = state.token.hex();
        assert_eq!(
            handle_api(
                &post(
                    "/api/explore/scan",
                    br#"{"preset":"caches"}"#.to_vec(),
                    8471,
                    &token,
                ),
                &state,
                0,
            )
            .status,
            202
        );
        run_explore_scan(&state);
        let clean = handle_api(
            &post(
                "/api/explore/clean",
                br#"{"paths":["~/.cache/huge-unmanaged"],"dry_run":false}"#.to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(clean.status, 200);
        let cv: serde_json::Value = serde_json::from_slice(&clean.body).unwrap();
        assert!(cv["freed_bytes"].as_u64().unwrap() >= 4096);
        assert_eq!(cv["skipped_count"], 0);
        assert_eq!(cv["uses_trash"], false);

        let text = std::fs::read_to_string(&history_path).expect("history recorded");
        let entries: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["cleaner"], "explore");
        assert_eq!(entries[0]["freed_bytes"], cv["freed_bytes"]);
        assert_eq!(entries[0]["skipped_count"], cv["skipped_count"]);
        assert_eq!(entries[0]["moved_to_trash"], cv["uses_trash"]);
        assert!(
            crate::history::is_rfc3339_local_offset_shape(
                entries[0]["timestamp"].as_str().expect("timestamp")
            ),
            "timestamp must be the owner's RFC3339 format: {}",
            entries[0]["timestamp"]
        );
    }

    #[test]
    fn explore_history_routes_through_the_single_recording_owner() {
        // The explore path must not hand-build HistoryEntry values or call
        // append_history directly: the recording guard — and with it the
        // zero-byte policy and the timestamp format — lives in one place,
        // batch::write_history_entry_if_needed -> history::write_history_entry.
        // The needles are assembled from pieces so this test's own source
        // cannot match them (the include_str! self-reference the batch.rs
        // source pins already dodge).
        let src = include_str!("api.rs");
        let append_call = concat!("append", "_history(");
        let hand_built = concat!("History", "Entry {");
        assert!(
            !src.contains(append_call),
            "api.rs must not call history::{append_call} directly; route through batch::write_history_entry_if_needed"
        );
        assert!(
            !src.contains(hand_built),
            "api.rs must not hand-build a HistoryEntry literal; route through batch::write_history_entry_if_needed"
        );
    }

    #[test]
    fn batch_item_preview_failure_keeps_the_stderr_subject_bytes() {
        // The batch preview failure line is greppable output with a
        // byte-parity contract: "[web] batch {id} item {target} preview
        // failed: ...". A past refactor dropped the "preview" segment
        // (restored in 2072fc2); pin the two source fragments so the shape
        // cannot drift again. The needles sit in finish_clean_outcome's
        // error branch and run_batch's subject, so a source pin is the only
        // layer that can hold them: no E2E target fails deterministically,
        // and the eprintln is not capturable in-process.
        let src = include_str!("api.rs");
        // As in the explore pin above, the needles are assembled from
        // pieces so this test's own source cannot match them.
        let subject = concat!("format!(\"batch {id} item {} prev", "iew\", item.target)");
        let log_line = concat!("\"[web] {log_subject} fail", "ed: {e:#}\"");
        assert!(
            src.contains(subject),
            "the batch preview failure subject must keep the 'preview' segment"
        );
        assert!(
            src.contains(log_line),
            "the failure log line must keep the [web] subject prefix"
        );
    }

    #[test]
    fn jobs_frozen_is_409() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.frozen = true;
        let state = test_state_with_deps(deps);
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

    #[test]
    fn exchange_sets_resume_cookie_header() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let code = state.exchange.lock().unwrap().mint(1000);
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
        let cookie = resp
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
            .map(|(_, v)| v.as_str())
            .expect("Set-Cookie header");
        assert!(cookie.contains(&format!(
            "{}={}",
            auth::RESUME_COOKIE_NAME,
            state.resume_secret.test_hex()
        )));
        assert!(cookie.contains("HttpOnly"));
        assert!(cookie.contains("SameSite=Strict"));
        assert!(cookie.contains("Path=/api/auth/resume"));
        assert!(!cookie.contains("Secure"));
        assert_ne!(state.resume_secret.test_hex(), state.token.test_hex());
    }

    #[test]
    fn resume_roundtrip_and_rejections() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let cookie = format!(
            "{}={}",
            auth::RESUME_COOKIE_NAME,
            state.resume_secret.test_hex()
        );
        let ok = RawRequest {
            method: HttpMethod::Post,
            path: "/api/auth/resume".to_string(),
            query: String::new(),
            headers: vec![
                ("Host".to_string(), "127.0.0.1:8471".to_string()),
                ("Origin".to_string(), "http://127.0.0.1:8471".to_string()),
                ("Cookie".to_string(), cookie.clone()),
                ("X-Sasurahime-Intent".to_string(), "resume".to_string()),
            ],
            body: Vec::new(),
            bound_port: 8471,
        };
        let resp = handle_api(&ok, &state, 0);
        assert_eq!(resp.status, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["token"], state.token.hex());

        let missing_intent = RawRequest {
            method: HttpMethod::Post,
            path: "/api/auth/resume".to_string(),
            query: String::new(),
            headers: vec![
                ("Host".to_string(), "127.0.0.1:8471".to_string()),
                ("Origin".to_string(), "http://127.0.0.1:8471".to_string()),
                ("Cookie".to_string(), cookie),
            ],
            body: Vec::new(),
            bound_port: 8471,
        };
        assert_eq!(handle_api(&missing_intent, &state, 0).status, 401);

        let wrong_cookie = RawRequest {
            method: HttpMethod::Post,
            path: "/api/auth/resume".to_string(),
            query: String::new(),
            headers: vec![
                ("Host".to_string(), "127.0.0.1:8471".to_string()),
                ("Origin".to_string(), "http://127.0.0.1:8471".to_string()),
                (
                    "Cookie".to_string(),
                    format!("{}={}", auth::RESUME_COOKIE_NAME, "0".repeat(64)),
                ),
                ("X-Sasurahime-Intent".to_string(), "resume".to_string()),
            ],
            body: Vec::new(),
            bound_port: 8471,
        };
        assert_eq!(handle_api(&wrong_cookie, &state, 0).status, 401);
    }

    #[test]
    fn server_shutdown_sets_stop_flag_including_frozen() {
        for frozen in [false, true] {
            let tmp = tempfile::TempDir::new().unwrap();
            let mut deps = test_deps_in(&tmp);
            deps.frozen = frozen;
            let state = test_state_with_deps(deps);
            let token = state.token.hex();
            let resp = handle_api(
                &post("/api/server/shutdown", Vec::new(), 8471, &token),
                &state,
                0,
            );
            assert_eq!(resp.status, 200);
            let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
            assert_eq!(v["shutting_down"], true);
            assert!(state.stop.load(std::sync::atomic::Ordering::SeqCst));
        }
    }

    #[test]
    fn web_progress_reporter_hides_full_os_paths_in_digest() {
        use crate::progress::ProgressReporter;
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let id = state.jobs.lock().unwrap().submit("logs", None).unwrap();
        let collector = Mutex::new(DigestCollector::new("clean", "logs"));
        let rep = WebProgressReporter::new(&state, id, &collector, Instant::now());
        rep.progress_init("/tmp/secret/logs", 2);
        rep.progress_tick(Path::new("/Users/alice/secret/old-1.log"), 1, 1024);
        rep.progress_tick(Path::new("/var/folders/xyz/old-2.log"), 2, 2048);

        let view = state.jobs.lock().unwrap().get(id).unwrap();
        let digest = view.latest_digest.expect("latest_digest");
        assert_eq!(digest.completed, 2);
        assert_eq!(digest.bytes_so_far, 3072);
        assert_eq!(digest.recent_items, vec!["old-1.log", "old-2.log"]);
        let serialized = serde_json::to_string(&digest).unwrap();
        for forbidden in ["/Users/alice", "/var/folders", "/tmp/secret"] {
            assert!(
                !serialized.contains(forbidden),
                "leaked path {forbidden} in {serialized}"
            );
        }
    }

    #[test]
    fn scan_status_and_events_routes_return_expected_shapes() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let token = state.token.hex();
        let resp = handle_api(&get("/api/views/scan/status", 8471, &token), &state, 0);
        assert_eq!(resp.status, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["scanning"], false);
        assert_eq!(v["stale"], true);
        assert!(v["digest"].is_null());

        refresh_snapshot_with_progress(&state, 42);
        let resp = handle_api(&get("/api/views/scan/status", 8471, &token), &state, 0);
        assert_eq!(resp.status, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["scanning"], false);
        assert_eq!(v["stale"], false);
        assert!(v["digest"].is_object());

        let ev = handle_api(&get("/api/views/scan/events", 8471, &token), &state, 0);
        assert_eq!(ev.status, 200);
        assert!(ev
            .headers
            .iter()
            .any(|(_, v)| v.contains("text/event-stream")));
        let body = String::from_utf8(ev.body).unwrap();
        assert!(body.contains("event: digest"));
        assert!(body.contains("event: done"));
    }

    #[test]
    fn jobs_preview_validates_frozen_target_sub_and_runs_async_preview() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.clean_by_name = Arc::new(|_, _, dry, rep| {
            assert!(dry);
            rep.progress_init("uv", 1);
            rep.progress_tick(Path::new("/tmp/secret/cache.bin"), 1, 512);
            Ok(crate::cleaner::CleanResult::freed("uv", 512, false))
        });
        let state = test_state_with_deps(deps);
        let token = state.token.hex();

        let bad_target = handle_api(
            &post(
                "/api/jobs/preview",
                br#"{"target":"all"}"#.to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(bad_target.status, 400);

        let resp = handle_api(
            &post(
                "/api/jobs/preview",
                br#"{"target":"uv"}"#.to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(resp.status, 202);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        let id = v["job_id"].as_u64().unwrap();
        assert_eq!(v["state"], "previewing");

        run_preview_job(&state, id);
        let view = state.jobs.lock().unwrap().get(id).unwrap();
        assert_eq!(view.state, "preview");
        assert_eq!(view.freed_bytes, 512);
        assert!(view
            .events_tail
            .iter()
            .any(|e| e.starts_with("event: preview")));
        assert!(view
            .events_tail
            .iter()
            .any(|e| e.starts_with("event: done")));
    }

    #[test]
    fn batches_validates_frozen_targets_and_runs_batch() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.clean_by_name =
            Arc::new(|_, _, _, _| Ok(crate::cleaner::CleanResult::freed("uv", 256, false)));
        let state = test_state_with_deps(deps);
        let token = state.token.hex();

        let empty = handle_api(
            &post("/api/batches", br#"{"items":[]}"#.to_vec(), 8471, &token),
            &state,
            0,
        );
        assert_eq!(empty.status, 400);

        let unknown = handle_api(
            &post(
                "/api/batches",
                br#"{"items":[{"target":"nope"}]}"#.to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(unknown.status, 404);

        let resp = handle_api(
            &post(
                "/api/batches",
                br#"{"items":[{"target":"uv"}]}"#.to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(resp.status, 202);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        let id = v["batch_id"].as_u64().unwrap();
        assert_eq!(v["state"], "previewing");

        run_batch(&state, id);
        let get_resp = handle_api(&get(&format!("/api/batches/{id}"), 8471, &token), &state, 0);
        assert_eq!(get_resp.status, 200);
        let bv: serde_json::Value = serde_json::from_slice(&get_resp.body).unwrap();
        assert_eq!(bv["batch"]["state"], "ready");
        assert_eq!(bv["batch"]["results"][0]["preview"]["freed_bytes"], 256);
    }

    #[test]
    fn batch_progress_reporter_preserves_completed_and_monotonic_bytes() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.target_list
            .push(("brew".to_string(), "Brew".to_string()));
        deps.clean_by_name = Arc::new(|target, _, _, rep| {
            rep.progress_init(target, 1);
            std::thread::sleep(Duration::from_millis(270));
            rep.progress_tick(Path::new("/tmp/secret/item.cache"), 1, 100);
            let name = if target == "uv" { "uv" } else { "brew" };
            Ok(crate::cleaner::CleanResult::freed(name, 200, false))
        });
        let state = test_state_with_deps(deps);
        let token = state.token.hex();
        let resp = handle_api(
            &post(
                "/api/batches",
                br#"{"items":[{"target":"uv"},{"target":"brew"}]}"#.to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(resp.status, 202);
        let id = serde_json::from_slice::<serde_json::Value>(&resp.body).unwrap()["batch_id"]
            .as_u64()
            .unwrap();

        run_batch(&state, id);

        let view = state.batches.lock().unwrap().get(id).unwrap();
        let digests: Vec<ProgressDigest> = view
            .events_tail
            .iter()
            .filter_map(|frame| {
                let data = frame
                    .strip_prefix("event: digest\ndata: ")?
                    .trim_end_matches("\n\n");
                serde_json::from_str::<ProgressDigest>(data).ok()
            })
            .collect();
        assert!(digests.len() >= 3, "expected >= 3 digests, got {digests:?}");
        for w in digests.windows(2) {
            assert!(
                w[1].completed >= w[0].completed,
                "completed regressed from {} to {}: {digests:?}",
                w[0].completed,
                w[1].completed
            );
            assert!(
                w[1].bytes_so_far >= w[0].bytes_so_far,
                "bytes_so_far regressed from {} to {}: {digests:?}",
                w[0].bytes_so_far,
                w[1].bytes_so_far
            );
            assert!(w[1].seq > w[0].seq);
        }
        assert_eq!(digests.last().unwrap().completed, 2);
    }

    #[test]
    fn run_preview_job_does_not_emit_error_when_cancelled() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.clean_by_name = Arc::new(|_, _, _, _| Err(anyhow::anyhow!("cancelled upstream")));
        let state = test_state_with_deps(deps);
        let id = state
            .jobs
            .lock()
            .unwrap()
            .submit_preview("uv", None)
            .unwrap();
        state.jobs.lock().unwrap().cancel(id).unwrap();

        run_preview_job(&state, id);
        let view = state.jobs.lock().unwrap().get(id).unwrap();
        assert_eq!(view.state, "cancelled");
        assert!(
            !view
                .events_tail
                .iter()
                .any(|e| e.starts_with("event: error")),
            "cancelled job should not get spurious error event: {:?}",
            view.events_tail
        );
    }

    struct StubSelectableCleaner {
        items: Vec<crate::cleaner::SelectableItem>,
        confirmations: Vec<ConfirmationRequirement>,
    }

    impl crate::cleaner::Cleaner for StubSelectableCleaner {
        fn name(&self) -> &'static str {
            "library-caches"
        }
        fn detect(&self) -> crate::cleaner::ScanResult {
            crate::cleaner::ScanResult::new(
                "library-caches",
                crate::cleaner::ScanStatus::Pruneable(1024),
            )
        }
        fn supports_item_selection(&self) -> bool {
            true
        }
        fn selectable_items(&self) -> anyhow::Result<Vec<crate::cleaner::SelectableItem>> {
            Ok(self.items.clone())
        }
        fn web_confirmations(
            &self,
            _selected_items: Option<&[String]>,
            _sub: Option<&str>,
        ) -> Vec<ConfirmationRequirement> {
            self.confirmations.clone()
        }
        fn clean(
            &self,
            _dry_run: bool,
            _reporter: &dyn crate::progress::ProgressReporter,
            _opts: &crate::cleaner::CleanOptions,
        ) -> anyhow::Result<crate::cleaner::CleanResult> {
            Ok(crate::cleaner::CleanResult::empty("library-caches"))
        }
    }

    struct StubPlainCleaner;

    impl crate::cleaner::Cleaner for StubPlainCleaner {
        fn name(&self) -> &'static str {
            "uv"
        }
        fn detect(&self) -> crate::cleaner::ScanResult {
            crate::cleaner::ScanResult::new("uv", crate::cleaner::ScanStatus::Clean)
        }
        fn clean(
            &self,
            _dry_run: bool,
            _reporter: &dyn crate::progress::ProgressReporter,
            _opts: &crate::cleaner::CleanOptions,
        ) -> anyhow::Result<crate::cleaner::CleanResult> {
            Ok(crate::cleaner::CleanResult::empty("uv"))
        }
    }

    #[test]
    fn targets_items_endpoint_respects_support_unknown_and_frozen() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.frozen = true;
        deps.target_list = vec![
            ("uv".to_string(), "Uv cache".to_string()),
            ("library-caches".to_string(), "App caches".to_string()),
        ];
        deps.list_cleaners = Arc::new(|| {
            vec![
                Box::new(StubPlainCleaner),
                Box::new(StubSelectableCleaner {
                    items: vec![crate::cleaner::SelectableItem {
                        id: "com.example.foo".to_string(),
                        label: "Example Foo".to_string(),
                        detail: Some("com.example.foo".to_string()),
                        size_bytes: Some(4096),
                        default_selected: false,
                        running: false,
                        warning: None,
                    }],
                    confirmations: Vec::new(),
                }),
            ]
        });
        let state = test_state_with_deps(deps);
        let token = state.token.hex();

        let ok = handle_api(
            &get("/api/targets/library-caches/items", 8471, &token),
            &state,
            0,
        );
        assert_eq!(ok.status, 200);
        let v: serde_json::Value = serde_json::from_slice(&ok.body).unwrap();
        assert_eq!(v["target"], "library-caches");
        assert_eq!(v["supports_items"], true);
        assert_eq!(v["items"][0]["id"], "com.example.foo");

        let plain = handle_api(&get("/api/targets/uv/items", 8471, &token), &state, 0);
        assert_eq!(plain.status, 400);
        let pv: serde_json::Value = serde_json::from_slice(&plain.body).unwrap();
        assert_eq!(pv["error"]["code"], "items_not_supported");

        let all_resp = handle_api(&get("/api/targets/all/items", 8471, &token), &state, 0);
        assert_eq!(all_resp.status, 400);
        let av: serde_json::Value = serde_json::from_slice(&all_resp.body).unwrap();
        assert_eq!(av["error"]["code"], "unsupported_target");

        let unknown = handle_api(&get("/api/targets/nope/items", 8471, &token), &state, 0);
        assert_eq!(unknown.status, 404);
        let uv: serde_json::Value = serde_json::from_slice(&unknown.body).unwrap();
        assert_eq!(uv["error"]["code"], "unknown_target");
    }

    #[test]
    fn jobs_create_validates_items_allowlist_and_deduplicates_order() {
        let tmp = tempfile::TempDir::new().unwrap();
        let captured: Arc<Mutex<Vec<Option<Vec<String>>>>> = Arc::new(Mutex::new(Vec::new()));
        let cap = Arc::clone(&captured);
        let mut deps = test_deps_in(&tmp);
        deps.target_list = vec![
            ("uv".to_string(), "Uv cache".to_string()),
            ("library-caches".to_string(), "App caches".to_string()),
            ("hints".to_string(), "Hints".to_string()),
        ];
        deps.list_cleaners = Arc::new(|| {
            vec![
                Box::new(StubPlainCleaner),
                Box::new(StubSelectableCleaner {
                    items: vec![
                        crate::cleaner::SelectableItem {
                            id: "item-a".to_string(),
                            label: "A".to_string(),
                            detail: None,
                            size_bytes: Some(100),
                            default_selected: false,
                            running: false,
                            warning: None,
                        },
                        crate::cleaner::SelectableItem {
                            id: "item-b".to_string(),
                            label: "B".to_string(),
                            detail: None,
                            size_bytes: Some(200),
                            default_selected: false,
                            running: false,
                            warning: None,
                        },
                    ],
                    confirmations: Vec::new(),
                }),
            ]
        });
        deps.clean_with_options = Some(Arc::new(move |_, params, _, _| {
            cap.lock().unwrap().push(params.selected_items.clone());
            Ok(crate::cleaner::CleanResult::freed(
                "library-caches",
                200,
                false,
            ))
        }));
        let state = test_state_with_deps(deps);
        let token = state.token.hex();

        // Empty array -> 400 invalid_body
        let empty = handle_api(
            &post(
                "/api/jobs",
                br#"{"target":"library-caches","items":[],"dry_run":true}"#.to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(empty.status, 400);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&empty.body).unwrap()["error"]["code"],
            "invalid_body"
        );

        // Non-string element -> 400 invalid_body
        let bad_elem = handle_api(
            &post(
                "/api/jobs",
                br#"{"target":"library-caches","items":[123],"dry_run":true}"#.to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(bad_elem.status, 400);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bad_elem.body).unwrap()["error"]["code"],
            "invalid_body"
        );

        // > 500 items -> 400 invalid_body
        let many: Vec<String> = (0..501).map(|i| format!("item-{i}")).collect();
        let many_body = serde_json::json!({
            "target": "library-caches",
            "items": many,
            "dry_run": true,
        });
        let too_many = handle_api(
            &post(
                "/api/jobs",
                serde_json::to_vec(&many_body).unwrap(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(too_many.status, 400);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&too_many.body).unwrap()["error"]["code"],
            "invalid_body"
        );

        // sub + items -> 400 invalid_body
        let both = handle_api(
            &post(
                "/api/jobs",
                br#"{"target":"hints","sub":"Microsoft Edge","items":["Microsoft Edge"],"dry_run":true}"#.to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(both.status, 400);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&both.body).unwrap()["error"]["code"],
            "invalid_body"
        );

        // Non-selectable target -> 400 items_not_supported
        let not_sup = handle_api(
            &post(
                "/api/jobs",
                br#"{"target":"uv","items":["anything"],"dry_run":true}"#.to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(not_sup.status, 400);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&not_sup.body).unwrap()["error"]["code"],
            "items_not_supported"
        );

        // Traversal / unknown item -> 400 invalid_item
        for bad in ["../etc", "/etc/passwd", "not-listed"] {
            let body = serde_json::json!({
                "target": "library-caches",
                "items": [bad],
                "dry_run": true,
            });
            let r = handle_api(
                &post(
                    "/api/jobs",
                    serde_json::to_vec(&body).unwrap(),
                    8471,
                    &token,
                ),
                &state,
                0,
            );
            assert_eq!(r.status, 400, "item {bad}");
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&r.body).unwrap()["error"]["code"],
                "invalid_item",
                "item {bad}"
            );
        }

        // Valid items with duplicates preserve first-seen order
        let ok = handle_api(
            &post(
                "/api/jobs",
                br#"{"target":"library-caches","items":["item-b","item-a","item-b"],"dry_run":true}"#.to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(ok.status, 202);
        let calls = captured.lock().unwrap();
        assert_eq!(
            calls[0],
            Some(vec!["item-b".to_string(), "item-a".to_string()])
        );
    }

    #[test]
    fn thin_validation_and_confirmation_gate_enforced() {
        let tmp = tempfile::TempDir::new().unwrap();
        #[allow(clippy::type_complexity)]
        let captured: Arc<Mutex<Vec<(Option<(u64, u32)>, Vec<String>, bool)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let cap = Arc::clone(&captured);
        let mut deps = test_deps_in(&tmp);
        deps.target_list = vec![
            ("uv".to_string(), "Uv".to_string()),
            ("apfs-snapshot".to_string(), "APFS".to_string()),
        ];
        deps.clean_with_options = Some(Arc::new(move |_, params, dry, _| {
            cap.lock().unwrap().push((
                params.apfs_thin,
                params.approved_confirmations.clone(),
                dry,
            ));
            Ok(crate::cleaner::CleanResult::empty("apfs-snapshot"))
        }));
        let state = test_state_with_deps(deps);
        let token = state.token.hex();

        // Reject thin on non-apfs target, invalid size, invalid urgency
        for bad in [
            br#"{"target":"uv","thin":{"size":"1GB","urgency":3},"dry_run":true}"#.as_slice(),
            br#"{"target":"apfs-snapshot","thin":{"size":"0GB","urgency":3},"dry_run":true}"#
                .as_slice(),
            br#"{"target":"apfs-snapshot","thin":{"size":"1GB","urgency":5},"dry_run":true}"#
                .as_slice(),
        ] {
            let r = handle_api(&post("/api/jobs", bad.to_vec(), 8471, &token), &state, 0);
            assert_eq!(r.status, 400);
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&r.body).unwrap()["error"]["code"],
                "invalid_body"
            );
        }

        // Valid urgency 4 thin preview populates confirmations_required
        let resp = handle_api(
            &post(
                "/api/jobs",
                br#"{"target":"apfs-snapshot","thin":{"size":"1GB","urgency":4},"dry_run":true}"#
                    .to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(resp.status, 202);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        let id = v["job_id"].as_u64().unwrap();
        assert_eq!(
            v["preview"]["confirmations_required"][0]["id"],
            "apfs_snapshot_urgency_4"
        );

        // Confirm without confirmed_warnings -> 400 confirmation_required and stays preview
        let deny = handle_api(
            &post(&format!("/api/jobs/{id}/confirm"), Vec::new(), 8471, &token),
            &state,
            0,
        );
        assert_eq!(deny.status, 400);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&deny.body).unwrap()["error"]["code"],
            "confirmation_required"
        );
        assert_eq!(state.jobs.lock().unwrap().get(id).unwrap().state, "preview");

        // Confirm with malformed JSON -> 400 invalid_body
        let bad_json = handle_api(
            &post(
                &format!("/api/jobs/{id}/confirm"),
                b"not-json".to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(bad_json.status, 400);

        // Confirm with matching confirmed_warnings -> 202 and run_job forwards approved IDs
        let allow = handle_api(
            &post(
                &format!("/api/jobs/{id}/confirm"),
                br#"{"confirmed_warnings":["apfs_snapshot_urgency_4"]}"#.to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(allow.status, 202);
        run_job(&state, id);

        let calls = captured.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], (Some((1_000_000_000, 4)), vec![], true));
        assert_eq!(
            calls[1],
            (
                Some((1_000_000_000, 4)),
                vec!["apfs_snapshot_urgency_4".to_string()],
                false
            )
        );
    }

    #[test]
    fn preview_and_batches_forward_thin_confirmations_and_reject_invalid_items() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.target_list = vec![
            ("uv".to_string(), "Uv".to_string()),
            ("apfs-snapshot".to_string(), "APFS".to_string()),
        ];
        deps.list_cleaners = Arc::new(|| vec![Box::new(StubPlainCleaner)]);
        deps.clean_with_options = Some(Arc::new(|_, _, _, _| {
            Ok(crate::cleaner::CleanResult::empty("apfs-snapshot"))
        }));
        let state = test_state_with_deps(deps);
        let token = state.token.hex();

        let p_resp = handle_api(
            &post(
                "/api/jobs/preview",
                br#"{"target":"apfs-snapshot","thin":{"size":"500MB","urgency":4}}"#.to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(p_resp.status, 202);
        let pid = serde_json::from_slice::<serde_json::Value>(&p_resp.body).unwrap()["job_id"]
            .as_u64()
            .unwrap();
        run_preview_job(&state, pid);
        let view = state.jobs.lock().unwrap().get(pid).unwrap();
        assert_eq!(view.state, "preview");
        assert_eq!(view.confirmations_required[0].id, "apfs_snapshot_urgency_4");

        // Batch rejects items on unsupported cleaner
        let bad_batch = handle_api(
            &post(
                "/api/batches",
                br#"{"items":[{"target":"uv","items":["foo"]}]}"#.to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(bad_batch.status, 400);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bad_batch.body).unwrap()["error"]["code"],
            "items_not_supported"
        );

        // Batch with apfs-snapshot thin urgency 4 populates preview confirmations_required
        let b_resp = handle_api(
            &post(
                "/api/batches",
                br#"{"items":[{"target":"apfs-snapshot","thin":{"size":"1GB","urgency":4}}]}"#
                    .to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(b_resp.status, 202);
        let bid = serde_json::from_slice::<serde_json::Value>(&b_resp.body).unwrap()["batch_id"]
            .as_u64()
            .unwrap();
        run_batch(&state, bid);
        let bv = state.batches.lock().unwrap().get(bid).unwrap();
        assert_eq!(bv.state, "ready");
        let confs = &bv.results[0]
            .preview
            .as_ref()
            .unwrap()
            .confirmations_required;
        assert_eq!(confs[0].id, "apfs_snapshot_urgency_4");
    }

    #[test]
    fn skipped_details_and_sudo_commands_and_error_summary_sanitize_and_classify() {
        let home = Path::new("/Users/alice");
        assert_eq!(
            sanitize_skipped_path(Path::new("/Users/alice/Library/Caches/com.foo"), home),
            "~/Library/Caches/com.foo"
        );
        assert_eq!(
            sanitize_skipped_path(Path::new("2026-05-10-120000"), home),
            "2026-05-10-120000"
        );
        assert_eq!(
            sanitize_skipped_path(Path::new("/var/folders/ab/cdef/T/secret.bin"), home),
            "secret.bin"
        );

        let entries = vec![
            SkippedEntry {
                path: PathBuf::from("/Users/alice/Library/Caches/locked"),
                reason: SkipCause::Delete(DeleteError::PermissionDenied(std::io::Error::from(
                    std::io::ErrorKind::PermissionDenied,
                ))),
            },
            SkippedEntry {
                path: PathBuf::from("/Users/alice/Library/Caches/busy"),
                reason: SkipCause::Delete(DeleteError::Busy(std::io::Error::from(
                    std::io::ErrorKind::WouldBlock,
                ))),
            },
            SkippedEntry {
                path: PathBuf::from("/Users/alice/Library/Caches/trash"),
                reason: SkipCause::Delete(DeleteError::TrashRefused("refused".to_string())),
            },
            SkippedEntry {
                path: PathBuf::from("/tmp/secret/io"),
                reason: SkipCause::Delete(DeleteError::Io(std::io::Error::other("io"))),
            },
            SkippedEntry {
                path: PathBuf::from("2026-05-10-120000"),
                reason: SkipCause::Reason(
                    "blocked by /Users/bob/app and /var/folders/xx/yy/T/file.tmp".to_string(),
                ),
            },
        ];
        let details = build_skipped_details(&entries, home);
        assert_eq!(details[0].path, "~/Library/Caches/locked");
        assert_eq!(details[0].category, "permission_denied");
        assert_eq!(details[1].category, "busy");
        assert_eq!(details[2].category, "trash_refused");
        assert_eq!(details[3].path, "io");
        assert_eq!(details[3].category, "reason");
        assert_eq!(details[4].path, "2026-05-10-120000");
        assert!(!details[4].reason.contains("/Users/bob"));
        assert!(!details[4].reason.contains("/var/folders"));
        assert!(details[4].reason.contains("file.tmp"));

        let sudo_entries = vec![
            SkippedEntry {
                path: PathBuf::from("2026-05-10-120000"),
                reason: SkipCause::Reason("must be root".to_string()),
            },
            SkippedEntry {
                path: PathBuf::from("2026-05-10-120000"),
                reason: SkipCause::Reason("duplicate".to_string()),
            },
            SkippedEntry {
                path: PathBuf::from("2026-05-10-120000; rm -rf /"),
                reason: SkipCause::Reason("injected".to_string()),
            },
        ];
        assert_eq!(
            extract_apfs_sudo_commands(&sudo_entries),
            vec!["sudo tmutil deletelocalsnapshots 2026-05-10-120000"]
        );

        let perm_err = anyhow::Error::new(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "/var/folders/secret/key",
        ));
        let perm_sum = classify_error_summary(&perm_err);
        assert_eq!(perm_sum.category, "permission");
        assert!(!perm_sum.message.contains("/var/folders"));

        let nf_err = anyhow::Error::new(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "/tmp/missing_tool",
        ));
        let nf_sum = classify_error_summary(&nf_err);
        assert_eq!(nf_sum.category, "not_found");
        assert!(!nf_sum.message.contains("/tmp"));

        let other_err = anyhow::anyhow!("panic at /Users/alice/.env SECRET_KEY=123");
        let other_sum = classify_error_summary(&other_err);
        assert_eq!(other_sum.category, "command_failed");
        assert!(!other_sum.message.contains("SECRET_KEY"));
        assert!(!other_sum.message.contains("/Users/alice"));
    }

    #[test]
    fn run_job_exposes_sudo_commands_and_error_summary_via_jobs_get() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.target_list = vec![
            ("apfs-snapshot".to_string(), "APFS".to_string()),
            ("uv".to_string(), "Uv".to_string()),
        ];
        deps.clean_with_options = Some(Arc::new(|target, _, dry, _| {
            if dry {
                return Ok(crate::cleaner::CleanResult::empty("uv"));
            }
            if target == "apfs-snapshot" {
                return Ok(crate::cleaner::CleanResult {
                    name: "apfs-snapshot",
                    bytes_freed: 0,
                    uses_trash: false,
                    skipped: vec![SkippedEntry {
                        path: PathBuf::from("2026-05-10-120000"),
                        reason: SkipCause::Reason("must be root".to_string()),
                    }],
                });
            }
            Err(anyhow::Error::new(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "/var/folders/secret/path",
            )))
        }));
        let state = test_state_with_deps(deps);
        let token = state.token.hex();

        let snap_id = state
            .jobs
            .lock()
            .unwrap()
            .submit("apfs-snapshot", None)
            .unwrap();
        state.jobs.lock().unwrap().confirm(snap_id).unwrap();
        run_job(&state, snap_id);
        let snap_resp = handle_api(
            &get(&format!("/api/jobs/{snap_id}"), 8471, &token),
            &state,
            0,
        );
        let sv: serde_json::Value = serde_json::from_slice(&snap_resp.body).unwrap();
        assert_eq!(
            sv["job"]["sudo_commands"][0],
            "sudo tmutil deletelocalsnapshots 2026-05-10-120000"
        );
        assert_eq!(sv["job"]["skipped_details"][0]["path"], "2026-05-10-120000");

        let uv_id = state.jobs.lock().unwrap().submit("uv", None).unwrap();
        state.jobs.lock().unwrap().confirm(uv_id).unwrap();
        run_job(&state, uv_id);
        let uv_resp = handle_api(&get(&format!("/api/jobs/{uv_id}"), 8471, &token), &state, 0);
        let uv: serde_json::Value = serde_json::from_slice(&uv_resp.body).unwrap();
        assert_eq!(uv["job"]["error_summary"]["category"], "permission");
        let serialized = serde_json::to_string(&uv["job"]).unwrap();
        assert!(!serialized.contains("/var/folders"));
    }

    struct RecordingExploreRunner {
        status: i32,
        fail: bool,
        calls: Mutex<Vec<(String, Vec<String>)>>,
    }

    impl RecordingExploreRunner {
        fn ok() -> Self {
            Self {
                status: 0,
                fail: false,
                calls: Mutex::new(Vec::new()),
            }
        }

        fn failing_exit(status: i32) -> Self {
            Self {
                status,
                fail: false,
                calls: Mutex::new(Vec::new()),
            }
        }
    }

    impl crate::command::CommandRunner for RecordingExploreRunner {
        fn run(&self, program: &str, args: &[&str]) -> anyhow::Result<std::process::Output> {
            self.calls.lock().unwrap().push((
                program.to_string(),
                args.iter().map(|s| s.to_string()).collect(),
            ));
            if self.fail {
                anyhow::bail!("spawn failure");
            }
            use std::os::unix::process::ExitStatusExt as _;
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(self.status << 8),
                stdout: Vec::new(),
                stderr: Vec::new(),
            })
        }

        fn exists(&self, program: &str) -> bool {
            program == "open"
        }
    }

    #[test]
    fn explore_scan_validates_presets_rejects_concurrent_run_and_allows_frozen() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.frozen = true;
        let state = test_state_with_deps(deps);
        let token = state.token.hex();

        let bad = handle_api(
            &post(
                "/api/explore/scan",
                br#"{"preset":"unknown"}"#.to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(bad.status, 400);
        let bad_v: serde_json::Value = serde_json::from_slice(&bad.body).unwrap();
        assert_eq!(bad_v["error"]["code"], "invalid_body");

        // Empty body defaults to "default" and is allowed in --frozen
        let ok = handle_api(
            &post("/api/explore/scan", Vec::new(), 8471, &token),
            &state,
            0,
        );
        assert_eq!(ok.status, 202);
        let ok_v: serde_json::Value = serde_json::from_slice(&ok.body).unwrap();
        assert_eq!(ok_v["accepted"], true);
        assert_eq!(ok_v["preset"], "default");

        // Concurrent scan is rejected with 409 already_running
        let conflict_resp = handle_api(
            &post(
                "/api/explore/scan",
                br#"{"preset":"caches"}"#.to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(conflict_resp.status, 409);
        let cv: serde_json::Value = serde_json::from_slice(&conflict_resp.body).unwrap();
        assert_eq!(cv["error"]["code"], "already_running");

        run_explore_scan(&state);
        let res = handle_api(&get("/api/explore/results", 8471, &token), &state, 0);
        assert_eq!(res.status, 200);
        let rv: serde_json::Value = serde_json::from_slice(&res.body).unwrap();
        assert_eq!(rv["active"], false);
        assert_eq!(rv["preset"], "default");
        assert!(rv["computed_at_secs"].as_u64().is_some());
    }

    #[test]
    fn explore_scan_results_and_events_sort_by_size_and_hide_raw_home_paths() {
        let tmp = tempfile::TempDir::new().unwrap();
        let caches = tmp.path().join(".cache");
        let uv_dir = caches.join("uv");
        let small_unmanaged = caches.join("small-unmanaged");
        let huge_unmanaged = caches.join("huge-unmanaged");
        std::fs::create_dir_all(&uv_dir).unwrap();
        std::fs::create_dir_all(&small_unmanaged).unwrap();
        std::fs::create_dir_all(&huge_unmanaged).unwrap();
        std::fs::write(uv_dir.join("pkg.bin"), vec![b'a'; 2048]).unwrap();
        std::fs::write(small_unmanaged.join("s.bin"), vec![b'b'; 512]).unwrap();
        std::fs::write(huge_unmanaged.join("h.bin"), vec![b'c'; 8192]).unwrap();

        let state = test_state_in(&tmp);
        let token = state.token.hex();

        let resp = handle_api(
            &post(
                "/api/explore/scan",
                br#"{"preset":"caches"}"#.to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(resp.status, 202);
        run_explore_scan(&state);

        let ev_resp = handle_api(&get("/api/explore/events", 8471, &token), &state, 0);
        assert_eq!(ev_resp.status, 200);
        let ev_text = String::from_utf8_lossy(&ev_resp.body);
        assert!(ev_text.contains("event: digest"), "{ev_text}");
        assert!(ev_text.contains("event: done"), "{ev_text}");
        assert!(
            !ev_text.contains("/var/folders") && !ev_text.contains("/tmp/"),
            "SSE events must not leak raw temp paths: {ev_text}"
        );

        let res_resp = handle_api(&get("/api/explore/results", 8471, &token), &state, 0);
        assert_eq!(res_resp.status, 200);
        let res_text = String::from_utf8_lossy(&res_resp.body);
        assert!(
            !res_text.contains("/var/folders") && !res_text.contains("/tmp/"),
            "results JSON must not leak raw temp paths: {res_text}"
        );
        let rv: serde_json::Value = serde_json::from_slice(&res_resp.body).unwrap();
        assert_eq!(rv["managed"].as_array().unwrap().len(), 1);
        assert_eq!(rv["managed"][0]["display_path"], "~/.cache/uv");
        assert_eq!(rv["managed"][0]["managed_target"], "uv");

        let unmanaged = rv["unmanaged"].as_array().unwrap();
        assert_eq!(unmanaged.len(), 2);
        assert_eq!(unmanaged[0]["display_path"], "~/.cache/huge-unmanaged");
        assert_eq!(unmanaged[1]["display_path"], "~/.cache/small-unmanaged");
        assert!(
            unmanaged[0]["size_bytes"].as_u64().unwrap()
                >= unmanaged[1]["size_bytes"].as_u64().unwrap()
        );
        assert!(unmanaged[0]["managed_target"].is_null());
    }

    #[test]
    fn explore_clean_enforces_frozen_allowlist_and_safety_guards() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("config.toml"), "trash_mode = false\n").unwrap();
        // History recording routes through the owner, which resolves HOME
        // itself. Point HOME at this tempdir (serialized under TEST_LOCK:
        // process-global) so the /api/views/history assertion below observes
        // the entry the clean wrote.
        let home = tmp.path().canonicalize().unwrap();
        let _lock = crate::context::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let _guard = crate::test_helpers::EnvGuard::set("HOME", &home.to_string_lossy());
        let caches = tmp.path().join(".cache");
        let uv_dir = caches.join("uv");
        let huge_unmanaged = caches.join("huge-unmanaged");
        let secret_dir = tmp.path().join("Documents/secret");
        std::fs::create_dir_all(&uv_dir).unwrap();
        std::fs::create_dir_all(&huge_unmanaged).unwrap();
        std::fs::create_dir_all(&secret_dir).unwrap();
        std::fs::write(uv_dir.join("pkg.bin"), vec![b'u'; 1024]).unwrap();
        std::fs::write(huge_unmanaged.join("blob.bin"), vec![b'h'; 4096]).unwrap();
        std::fs::write(secret_dir.join("keep.txt"), b"important").unwrap();
        std::os::unix::fs::symlink(&secret_dir, caches.join("evil-link")).unwrap();

        // 1) --frozen rejects clean with 409 frozen_mode
        let mut frozen_deps = test_deps_in(&tmp);
        frozen_deps.frozen = true;
        let frozen_state = test_state_with_deps(frozen_deps);
        let frozen_token = frozen_state.token.hex();
        let frozen_resp = handle_api(
            &post(
                "/api/explore/clean",
                br#"{"paths":["~/.cache/huge-unmanaged"],"dry_run":false}"#.to_vec(),
                8471,
                &frozen_token,
            ),
            &frozen_state,
            0,
        );
        assert_eq!(frozen_resp.status, 409);
        let fv: serde_json::Value = serde_json::from_slice(&frozen_resp.body).unwrap();
        assert_eq!(fv["error"]["code"], "frozen_mode");

        // 2) Normal mode scan + unsafe path rejections
        let state = test_state_in(&tmp);
        let token = state.token.hex();
        assert_eq!(
            handle_api(
                &post(
                    "/api/explore/scan",
                    br#"{"preset":"caches"}"#.to_vec(),
                    8471,
                    &token,
                ),
                &state,
                0,
            )
            .status,
            202
        );
        run_explore_scan(&state);

        let home_str = tmp.path().to_string_lossy().to_string();
        for bad_path in [
            "../etc".to_string(),
            "/System".to_string(),
            "/".to_string(),
            "~".to_string(),
            "~/".to_string(),
            home_str,
            "/tmp/outside".to_string(),
            "~/.cache/evil-link".to_string(),
            "~/.cache/uv".to_string(),
        ] {
            let body = serde_json::json!({"paths": [bad_path], "dry_run": false});
            let r = handle_api(
                &post(
                    "/api/explore/clean",
                    serde_json::to_vec(&body).unwrap(),
                    8471,
                    &token,
                ),
                &state,
                0,
            );
            assert_eq!(
                r.status,
                400,
                "expected 400 for {bad_path}: {}",
                String::from_utf8_lossy(&r.body)
            );
            let rv: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
            assert_eq!(rv["error"]["code"], "unsafe_path", "for {bad_path}");
        }

        // Unexplored safe path -> 400 not_found
        let nf = handle_api(
            &post(
                "/api/explore/clean",
                br#"{"paths":["~/.cache/not-scanned"],"dry_run":false}"#.to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(nf.status, 400);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&nf.body).unwrap()["error"]["code"],
            "not_found"
        );

        // 3) dry_run: true previews without deleting
        let preview = handle_api(
            &post(
                "/api/explore/clean",
                br#"{"paths":["~/.cache/huge-unmanaged"],"dry_run":true}"#.to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(preview.status, 200);
        let pv: serde_json::Value = serde_json::from_slice(&preview.body).unwrap();
        assert_eq!(pv["dry_run"], true);
        assert!(pv["total_bytes"].as_u64().unwrap() >= 4096);
        assert_eq!(pv["items"][0]["display_path"], "~/.cache/huge-unmanaged");
        assert!(huge_unmanaged.exists());

        // 4) dry_run: false deletes unmanaged, preserves managed & symlink target, records history
        let clean = handle_api(
            &post(
                "/api/explore/clean",
                br#"{"paths":["~/.cache/huge-unmanaged"],"dry_run":false}"#.to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(clean.status, 200);
        let cv: serde_json::Value = serde_json::from_slice(&clean.body).unwrap();
        assert_eq!(cv["dry_run"], false);
        assert!(cv["freed_bytes"].as_u64().unwrap() >= 4096);
        assert_eq!(cv["uses_trash"], false);
        assert_eq!(cv["skipped_count"], 0);
        assert_eq!(
            cv["cleaned_paths"],
            serde_json::json!(["~/.cache/huge-unmanaged"])
        );
        assert!(!huge_unmanaged.exists());
        assert!(uv_dir.exists());
        assert!(secret_dir.join("keep.txt").exists());

        // Removed from latest results & recorded in state.deps.home history
        let res_after = handle_api(&get("/api/explore/results", 8471, &token), &state, 0);
        let ra: serde_json::Value = serde_json::from_slice(&res_after.body).unwrap();
        assert!(ra["unmanaged"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["display_path"] != "~/.cache/huge-unmanaged"));

        let hist_resp = handle_api(&get("/api/views/history", 8471, &token), &state, 0);
        assert_eq!(hist_resp.status, 200);
        let hv: serde_json::Value = serde_json::from_slice(&hist_resp.body).unwrap();
        let entries = hv["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["cleaner"], "explore");
        assert_eq!(entries[0]["freed_bytes"], cv["freed_bytes"]);
        assert_eq!(entries[0]["moved_to_trash"], false);
    }

    #[test]
    fn explore_clean_permission_denied_sanitizes_skipped_details() {
        use std::os::unix::fs::PermissionsExt as _;

        struct RestorePerms(PathBuf);
        impl Drop for RestorePerms {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
            }
        }

        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("config.toml"), "trash_mode = false\n").unwrap();
        let locked = tmp.path().join(".cache/locked-unmanaged");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(locked.join("child.bin"), vec![b'x'; 1024]).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
        let _restore = RestorePerms(locked.clone());

        let state = test_state_in(&tmp);
        let token = state.token.hex();
        assert_eq!(
            handle_api(
                &post(
                    "/api/explore/scan",
                    br#"{"preset":"caches"}"#.to_vec(),
                    8471,
                    &token,
                ),
                &state,
                0,
            )
            .status,
            202
        );
        run_explore_scan(&state);

        let clean = handle_api(
            &post(
                "/api/explore/clean",
                br#"{"paths":["~/.cache/locked-unmanaged"],"dry_run":false}"#.to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(clean.status, 200);
        let raw_text = String::from_utf8_lossy(&clean.body);
        assert!(
            !raw_text.contains("/var/folders") && !raw_text.contains("/tmp/"),
            "clean response leaked raw temp path: {raw_text}"
        );
        let cv: serde_json::Value = serde_json::from_slice(&clean.body).unwrap();
        assert_eq!(cv["skipped_count"], 1);
        assert_eq!(
            cv["skipped_details"][0]["path"],
            "~/.cache/locked-unmanaged"
        );
        assert_eq!(cv["skipped_details"][0]["category"], "permission_denied");
    }

    #[test]
    fn explore_reveal_uses_explore_runner_allows_frozen_and_rejects_unsafe() {
        let tmp = tempfile::TempDir::new().unwrap();
        let caches = tmp.path().join(".cache");
        let uv_dir = caches.join("uv");
        let unmanaged = caches.join("mystery-dir");
        std::fs::create_dir_all(&uv_dir).unwrap();
        std::fs::create_dir_all(&unmanaged).unwrap();
        std::fs::write(uv_dir.join("pkg.bin"), vec![b'u'; 512]).unwrap();
        std::fs::write(unmanaged.join("blob.bin"), vec![b'm'; 512]).unwrap();

        let runner = Arc::new(RecordingExploreRunner::ok());
        let mut deps = test_deps_in(&tmp);
        deps.frozen = true;
        deps.explore_runner = runner.clone();
        let state = test_state_with_deps(deps);
        let token = state.token.hex();

        assert_eq!(
            handle_api(
                &post(
                    "/api/explore/scan",
                    br#"{"preset":"caches"}"#.to_vec(),
                    8471,
                    &token,
                ),
                &state,
                0,
            )
            .status,
            202
        );
        run_explore_scan(&state);

        // Allowed in --frozen for both managed and unmanaged explored entries
        let r1 = handle_api(
            &post(
                "/api/explore/reveal",
                br#"{"path":"~/.cache/uv"}"#.to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(r1.status, 200);
        let v1: serde_json::Value = serde_json::from_slice(&r1.body).unwrap();
        assert_eq!(v1["revealed"], true);
        assert_eq!(v1["path"], "~/.cache/uv");

        let r2 = handle_api(
            &post(
                "/api/explore/reveal",
                br#"{"path":"~/.cache/mystery-dir"}"#.to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(r2.status, 200);

        let calls = runner.calls.lock().unwrap().clone();
        assert_eq!(
            calls,
            vec![
                (
                    "open".to_string(),
                    vec!["-R".to_string(), uv_dir.to_string_lossy().to_string()],
                ),
                (
                    "open".to_string(),
                    vec!["-R".to_string(), unmanaged.to_string_lossy().to_string()],
                ),
            ]
        );

        // Unsafe paths -> 400 unsafe_path
        for bad_path in ["../etc", "/System", "/", "~"] {
            let body = serde_json::json!({"path": bad_path});
            let r = handle_api(
                &post(
                    "/api/explore/reveal",
                    serde_json::to_vec(&body).unwrap(),
                    8471,
                    &token,
                ),
                &state,
                0,
            );
            assert_eq!(r.status, 400);
            let rv: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
            assert_eq!(rv["error"]["code"], "unsafe_path");
        }

        // Unexplored safe path -> 404 not_found
        let nf = handle_api(
            &post(
                "/api/explore/reveal",
                br#"{"path":"~/.cache/not-found"}"#.to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(nf.status, 404);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&nf.body).unwrap()["error"]["code"],
            "not_found"
        );

        // Non-zero exit from explore_runner -> 500 internal (redacted)
        let mut bad_deps = test_deps_in(&tmp);
        bad_deps.explore_runner = Arc::new(RecordingExploreRunner::failing_exit(1));
        let bad_state = test_state_with_deps(bad_deps);
        let bad_token = bad_state.token.hex();
        assert_eq!(
            handle_api(
                &post(
                    "/api/explore/scan",
                    br#"{"preset":"caches"}"#.to_vec(),
                    8471,
                    &bad_token,
                ),
                &bad_state,
                0,
            )
            .status,
            202
        );
        run_explore_scan(&bad_state);
        let err_resp = handle_api(
            &post(
                "/api/explore/reveal",
                br#"{"path":"~/.cache/mystery-dir"}"#.to_vec(),
                8471,
                &bad_token,
            ),
            &bad_state,
            0,
        );
        assert_eq!(err_resp.status, 500);
    }
}
