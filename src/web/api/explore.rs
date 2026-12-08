//! Explore scan/clean/reveal handlers and the explore scan engine.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, UNIX_EPOCH};

use super::config_store::fresh_config;
use super::jobs::build_skipped_details;
use super::reporters::run_with_heartbeat;
use super::{bad_request, conflict, json_body, lock_or_500, not_found, req_bool, req_str};
use crate::web::http::{self, RawRequest, RawResponse, WebError};
use crate::web::jobs::{
    safe_display_name, DigestCollector, ExploreCleanPreviewItem, ExploreItemView,
};
use crate::web::AppState;

fn current_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// GUI parity seam: the explore scan's view mapping — the GUI returns the
/// same item shape (`display_path` / `abs_path` / `size_bytes` /
/// `managed_target`) the web explore results JSON carries.
pub fn to_explore_item_views(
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
            parent_size_bytes: entry.parent_size,
        })
        .collect()
}

/// GUI parity seam: the one unsafe-path gate for explore clean/reveal — the
/// GUI resolves the requested item through this exact check, never a weaker
/// local one.
pub fn resolve_explore_candidate_path(raw: &str, home: &Path) -> Result<PathBuf, RawResponse> {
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

pub(super) fn handle_explore_scan(req: &RawRequest, state: &AppState) -> RawResponse {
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

pub(super) fn handle_explore_events(state: &AppState) -> RawResponse {
    match lock_or_500(state.explore.lock()) {
        Ok(ex) => {
            let body: String = ex.events.iter().cloned().collect();
            http::text(200, body, "text/event-stream")
        }
        Err(e) => e,
    }
}

pub(super) fn handle_explore_results(state: &AppState) -> RawResponse {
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

// ---------------------------------------------------------------------------
// The shared explore-clean deletion path (web `handle_explore_clean` and the
// GUI `explore_clean` command). Each helper is a verbatim extraction from the
// handler so web behavior is unchanged; the GUI composes them in the same
// order and owns NO deletion logic of its own.
// ---------------------------------------------------------------------------

/// Why the shared matcher refused a requested path. Web maps both variants
/// onto its 400 responses; the GUI formats the same refusals in Japanese.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExploreCleanMatchError {
    /// Managed paths are cleaned through their dedicated target only.
    ManagedPathMustUseTarget,
    /// Only paths present in the latest scan results may be deleted.
    NotInLatestResults,
}

/// The pure "which requested items are deletable" decision, shared by web and
/// GUI: a managed result (by display or absolute path) is refused, and
/// anything not in the latest unmanaged results is refused. Extraction of the
/// matching loop that lived inside `handle_explore_clean`'s state lock.
pub fn match_explore_clean_items(
    managed: &[ExploreItemView],
    unmanaged: &[ExploreItemView],
    requested: &[(String, PathBuf)],
) -> Result<Vec<ExploreItemView>, ExploreCleanMatchError> {
    let mut items = Vec::with_capacity(requested.len());
    for (raw, candidate) in requested {
        if managed
            .iter()
            .any(|m| &m.display_path == raw || &m.abs_path == candidate)
        {
            return Err(ExploreCleanMatchError::ManagedPathMustUseTarget);
        }
        let Some(found) = unmanaged
            .iter()
            .find(|u| &u.display_path == raw || &u.abs_path == candidate)
        else {
            return Err(ExploreCleanMatchError::NotInLatestResults);
        };
        items.push(found.clone());
    }
    Ok(items)
}

/// The shared path-safety refusal (web maps it to 400 `unsafe_path`; the GUI
/// formats its own Japanese message for the same case).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExploreUnsafePath;

/// The safety re-check the handler runs over the matched items right before
/// any deletion or preview: home itself, unsafe delete targets and
/// symlink-escaping paths are refused. Verbatim extraction of the handler's
/// safety loop (canonical-home handling included).
pub fn explore_clean_safety_check(
    home: &Path,
    items: &[ExploreItemView],
) -> Result<(), ExploreUnsafePath> {
    let home_canon = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    for item in items {
        let scope_base = if item.abs_path.starts_with(home) {
            home
        } else {
            &home_canon
        };
        if item.abs_path == home
            || item.abs_path == home_canon
            || !crate::safety::is_safe_delete_target(&item.abs_path)
            || matches!(
                crate::safety::symlink_scope(scope_base, &item.abs_path),
                crate::safety::SymlinkScope::Rejected
            )
        {
            return Err(ExploreUnsafePath);
        }
    }
    Ok(())
}

/// The dry-run branch of the shared path: per-item sizes without deleting
/// anything. Verbatim extraction of the handler's preview computation.
pub fn explore_clean_preview(matched: &[ExploreItemView]) -> (u64, Vec<ExploreCleanPreviewItem>) {
    let mut total_bytes: u64 = 0;
    let mut items_out = Vec::with_capacity(matched.len());
    for item in matched {
        let size = crate::format::dir_size(&item.abs_path);
        total_bytes = total_bytes.saturating_add(size);
        items_out.push(ExploreCleanPreviewItem {
            display_path: item.display_path.clone(),
            size_bytes: size,
        });
    }
    (total_bytes, items_out)
}

/// The deletion branch's per-item `(path, size)` pairs — the byte counts the
/// ledger reports as freed. Verbatim extraction of the handler's `delete_items`
/// computation; the caller keeps it OUTSIDE the progress/heartbeat scope so
/// the sizing walk emits nothing new.
pub fn explore_clean_delete_items(matched: &[ExploreItemView]) -> Vec<(PathBuf, u64)> {
    matched
        .iter()
        .map(|item| {
            let size = crate::format::dir_size(&item.abs_path);
            (item.abs_path.clone(), size)
        })
        .collect()
}

/// What the shared deletion branch produced, in the exact shape the web
/// handler forwards into its JSON response (the GUI maps the same fields onto
/// its DTO).
pub struct ExploreCleanExecuted {
    pub freed_bytes: u64,
    pub uses_trash: bool,
    pub removal: crate::cleaner::Removal,
    pub skipped: Vec<crate::cleaner::SkippedEntry>,
    pub skipped_details: Vec<crate::web::jobs::SkippedDetail>,
    /// Display paths of the entries actually deleted (skips excluded).
    pub cleaned_display_paths: Vec<String>,
    /// Absolute paths of the deleted entries — both surfaces drop them from
    /// their stored latest results (web `remove_unmanaged_paths`).
    pub removed_abs_paths: HashSet<PathBuf>,
}

/// The one deletion branch shared by web and GUI: the ledger run through
/// `trash::delete_ledger` + `trash::seam_delete`, the sanitized skipped
/// details, and the owner-shaped history entry
/// (`batch::write_history_entry_if_needed` — never a local `append_history`).
/// Verbatim extraction of the handler's deletion tail; `reporter` is the
/// caller's progress sink (web: digest collector, GUI: Tauri events), and the
/// resolved `trash_mode` arrives as an argument so uses_trash and the actual
/// deletion can never disagree.
pub fn explore_clean_execute(
    home: &Path,
    matched: &[ExploreItemView],
    delete_items: &[(PathBuf, u64)],
    trash_mode: crate::trash::TrashMode,
    reporter: &dyn crate::progress::ProgressReporter,
) -> ExploreCleanExecuted {
    let runner = crate::command::SystemCommandRunner;
    let clean_result = crate::trash::delete_ledger(
        "explore",
        reporter,
        delete_items,
        crate::trash::seam_delete(&runner, trash_mode),
    );

    let skipped_details = build_skipped_details(&clean_result.skipped, home);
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
    let removed_abs_paths: HashSet<PathBuf> = matched
        .iter()
        .filter(|item| !skipped_set.contains(&item.abs_path))
        .map(|item| item.abs_path.clone())
        .collect();
    let cleaned_display_paths: Vec<String> = matched
        .iter()
        .filter(|item| removed_abs_paths.contains(&item.abs_path))
        .map(|item| item.display_path.clone())
        .collect();

    ExploreCleanExecuted {
        freed_bytes: clean_result.bytes_freed,
        uses_trash: clean_result.uses_trash,
        removal: clean_result.removal,
        skipped: clean_result.skipped,
        skipped_details,
        cleaned_display_paths,
        removed_abs_paths,
    }
}

/// The deletion-phase progress sink of the web explore clean: delete_ledger's
/// init/tick calls are recorded into the same collector the scoped heartbeat
/// feeds, so SSE consumers see throttled digests while the deletion runs.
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
        let maybe_digest = self
            .collector
            .lock()
            .ok()
            .and_then(|mut c| c.record_tick(&name, current, size_bytes, self.start.elapsed()));
        if let Some(d) = maybe_digest {
            if let Ok(mut ex) = self.state.explore.lock() {
                ex.push_digest(d);
            }
        }
    }
    fn progress_finish(&self) {}
}

pub(super) fn handle_explore_clean(req: &RawRequest, state: &AppState) -> RawResponse {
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
        // Shared matcher (the GUI `explore_clean` command resolves its
        // requests through the same function): managed paths must be cleaned
        // via their dedicated target and only latest-result paths qualify.
        let items = match match_explore_clean_items(&ex.managed, &ex.unmanaged, &requested) {
            Ok(items) => items,
            Err(ExploreCleanMatchError::ManagedPathMustUseTarget) => {
                return bad_request(
                    "unsafe_path",
                    "managed paths must be cleaned via their dedicated target",
                );
            }
            Err(ExploreCleanMatchError::NotInLatestResults) => {
                return bad_request("not_found", "path not in latest explore results");
            }
        };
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

    // Shared safety re-check (the GUI runs the same check before its preview).
    if explore_clean_safety_check(&state.deps.home, &matched).is_err() {
        return bad_request("unsafe_path", "unsafe path");
    }

    if dry_run {
        // Shared dry-run preview: sizes only, nothing is deleted.
        let (total_bytes, items_out) = explore_clean_preview(&matched);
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
    // Sizing stays outside the heartbeat scope exactly as before: the walk
    // emits nothing and the SSE digest sequence is unchanged.
    let delete_items = explore_clean_delete_items(&matched);
    let start = Instant::now();
    let collector = Mutex::new(DigestCollector::new("clean", "explore"));
    let reporter = ExploreCleanReporter {
        state,
        collector: &collector,
        start,
    };
    let executed = run_with_heartbeat(
        state,
        &collector,
        start,
        |digest| {
            if let Ok(mut ex) = state.explore.lock() {
                ex.push_digest(digest);
            }
        },
        || {
            explore_clean_execute(
                &state.deps.home,
                &matched,
                &delete_items,
                trash_mode,
                &reporter,
            )
        },
    );

    if let Ok(mut ex) = state.explore.lock() {
        ex.remove_unmanaged_paths(&executed.removed_abs_paths);
        ex.clean_active = false;
    }

    http::json(
        200,
        &serde_json::json!({
            "dry_run": false,
            "freed_bytes": executed.freed_bytes,
            "uses_trash": executed.uses_trash,
            "removal": executed.removal,
            "skipped_count": executed.skipped.len(),
            "skipped_details": executed.skipped_details,
            "cleaned_paths": executed.cleaned_display_paths,
        }),
    )
}

pub(super) fn handle_explore_reveal(req: &RawRequest, state: &AppState) -> RawResponse {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::api::handle_api;
    use crate::web::api::test_support::*;
    use std::sync::Arc;

    #[test]
    fn explore_clean_execute_refuses_trash_moves_through_the_shared_path() {
        // The GUI `explore_clean` command runs THIS function (the shared
        // deletion branch), so its trash handling is pinned here with the
        // existing test-only backend override: a refusing trash backend must
        // surface as a skipped entry with the trash_refused category — the
        // item stays on disk, uses_trash stays false and nothing is freed.
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let dir = home.join(".cache/doomed");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("blob.bin"), vec![b'x'; 512]).unwrap();
        let matched = vec![ExploreItemView {
            display_path: "~/.cache/doomed".to_string(),
            abs_path: dir.clone(),
            size_bytes: 512,
            managed_target: None,
            parent_size_bytes: None,
        }];
        let delete_items = explore_clean_delete_items(&matched);
        let reporter = crate::progress::DeepSuppressReporter;
        let _guard = crate::trash::TrashBackendOverrideGuard::set();
        let executed = explore_clean_execute(
            &home,
            &matched,
            &delete_items,
            crate::trash::TrashMode::Trash,
            &reporter,
        );
        assert!(dir.exists(), "a refused trash move must keep the item");
        assert_eq!(executed.freed_bytes, 0);
        assert!(!executed.uses_trash);
        assert_eq!(executed.skipped.len(), 1);
        assert_eq!(executed.cleaned_display_paths, Vec::<String>::new());
        assert!(executed.removed_abs_paths.is_empty());
        assert_eq!(executed.skipped_details.len(), 1);
        assert_eq!(executed.skipped_details[0].category, "trash_refused");
        assert_eq!(executed.skipped_details[0].path, "~/.cache/doomed");
    }

    #[test]
    fn match_explore_clean_items_refuses_managed_and_unscanned_paths() {
        // The shared matcher's two refusals, pinned directly: a managed
        // result is never deletable here (its dedicated target is), and a
        // path outside the latest results is refused. Matching accepts both
        // the display path and the absolute path as the identifier.
        let managed = vec![ExploreItemView {
            display_path: "~/.cache/uv".to_string(),
            abs_path: PathBuf::from("/Users/u/.cache/uv"),
            size_bytes: 10,
            managed_target: Some("uv".to_string()),
            parent_size_bytes: None,
        }];
        let unmanaged = vec![ExploreItemView {
            display_path: "~/.cache/mystery".to_string(),
            abs_path: PathBuf::from("/Users/u/.cache/mystery"),
            size_bytes: 20,
            managed_target: None,
            parent_size_bytes: None,
        }];
        assert_eq!(
            match_explore_clean_items(
                &managed,
                &unmanaged,
                &[(
                    "~/.cache/mystery".to_string(),
                    unmanaged[0].abs_path.clone()
                )]
            )
            .unwrap(),
            unmanaged
        );
        assert_eq!(
            match_explore_clean_items(
                &managed,
                &unmanaged,
                &[(
                    "~/.cache/uv".to_string(),
                    PathBuf::from("/Users/u/.cache/uv")
                )]
            )
            .unwrap_err(),
            ExploreCleanMatchError::ManagedPathMustUseTarget
        );
        assert_eq!(
            match_explore_clean_items(
                &managed,
                &unmanaged,
                &[(
                    "~/.cache/elsewhere".to_string(),
                    PathBuf::from("/Users/u/.cache/elsewhere")
                )]
            )
            .unwrap_err(),
            ExploreCleanMatchError::NotInLatestResults
        );
        // The managed refusal also fires for the absolute-path identifier.
        assert_eq!(
            match_explore_clean_items(
                &managed,
                &unmanaged,
                &[("~/.cache/uv".to_string(), managed[0].abs_path.clone())]
            )
            .unwrap_err(),
            ExploreCleanMatchError::ManagedPathMustUseTarget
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
        let src = include_str!("explore.rs");
        let append_call = concat!("append", "_history(");
        let hand_built = concat!("History", "Entry {");
        assert!(
            !src.contains(append_call),
            "explore.rs must not call history::{append_call} directly; route through batch::write_history_entry_if_needed"
        );
        assert!(
            !src.contains(hand_built),
            "explore.rs must not hand-build a HistoryEntry literal; route through batch::write_history_entry_if_needed"
        );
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
