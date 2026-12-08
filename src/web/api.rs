//! JSON API router plus the request-validation helpers shared by the api
//! submodules. Domain owners: `reporters` (progress + heartbeat),
//! `snapshot` (build/export), `explore`, `jobs` (HTTP handlers +
//! validation), `runners` (execution engines), `config_store` (TOML).

use std::collections::BTreeMap;

use crate::web::http::{self, HttpMethod, RawRequest, RawResponse, WebError};
use crate::web::AppState;

mod config_store;
mod explore;
mod jobs;
mod reporters;
mod runners;
mod snapshot;
#[cfg(test)]
pub(crate) mod test_support;

pub use super::jobs::format_event;
// GUI parity seam: the confirmation gate must resolve requirements through
// the same helper the web flow uses (see jobs.rs `confirmation_requirements`).
pub use explore::run_explore_scan;
// GUI parity seam (explore view): the GUI `explore_clean` command resolves
// its requested paths and executes its deletions through the SAME helpers
// web `handle_explore_clean` uses — one deletion path, no GUI-only rm.
pub use explore::{
    explore_clean_delete_items, explore_clean_execute, explore_clean_preview,
    explore_clean_safety_check, match_explore_clean_items, resolve_explore_candidate_path,
    to_explore_item_views, ExploreCleanExecuted, ExploreCleanMatchError, ExploreUnsafePath,
};
pub use jobs::{confirmation_requirements, preview_approvals};
pub use runners::{run_batch, run_job, run_preview_job};
pub use snapshot::refresh_snapshot;
pub use snapshot::refresh_snapshot_with_progress;
// GUI parity seam: the GUI set_config command must save through the SAME
// validation and file-write path as web PUT /api/config (no duplicated
// rules) — see config_store::apply_config_patch.
pub use config_store::{apply_config_patch, config_version, ConfigPatch, ConfigPatchError};

use config_store::{handle_config_put, handle_views_config};
use explore::{
    handle_explore_clean, handle_explore_events, handle_explore_results, handle_explore_reveal,
    handle_explore_scan,
};
use jobs::{
    handle_batches_create, handle_batches_events, handle_batches_get, handle_jobs_cancel,
    handle_jobs_confirm, handle_jobs_create, handle_jobs_events, handle_jobs_get,
    handle_jobs_preview, handle_targets_items,
};
use snapshot::{handle_export_csv, handle_export_html, handle_export_json};
use snapshot::{snapshot_array, snapshot_items, snapshot_size_map};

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
    use crate::web::api::test_support::*;
    use crate::web::auth;
    use std::sync::Arc;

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
    fn explore_item_views_carry_parent_size() {
        let home = std::path::PathBuf::from("/Users/test");
        let entries = vec![crate::explorer::ExploreEntry {
            path: home.join(".local/share/bigtool/logs"),
            size: 100,
            managed: None,
            parent_size: Some(200),
        }];
        let views = crate::web::api::to_explore_item_views(entries, &home);
        assert_eq!(views[0].parent_size_bytes, Some(200));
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
}
