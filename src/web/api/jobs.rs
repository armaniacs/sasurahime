//! Job and batch HTTP handlers plus their validation and result-detail
//! helpers. Execution engines live in `runners`.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use super::runners::clean_outcome_artifacts;
use super::{
    bad_request, batch_id_from, conflict, job_id_from, json_body, lock_or_500, not_found,
    opt_bool_field, req_bool, req_str, target_items_name_from,
};
use crate::cleaner::{Cleaner, ConfirmationRequirement, DeleteError, SkipCause, SkippedEntry};
use crate::web::http::{self, RawRequest, RawResponse, WebError};
use crate::web::jobs::{
    format_event, safe_display_name, BatchItemSpec, DigestCollector, ErrorSummary, SkippedDetail,
};
use crate::web::{invoke_clean, AppState, WebCleanParams, WebDeps};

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

pub(super) fn handle_targets_items(path: &str, state: &AppState) -> RawResponse {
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

/// The deps-free core of [`resolve_confirmations`] — `pub` (re-exported in
/// `api.rs`) so the GUI command layer asks the exact same question the web
/// asks: which confirmations must be approved before a real clean may run.
/// The confirmation gate is a seam-parity contract (web refuses with
/// `confirmation_required`, the GUI must refuse with the same decision), so
/// the requirement resolution is owned once here; a GUI-side copy would
/// drift the moment a cleaner grows a mode-dependent requirement.
pub fn confirmation_requirements(
    cleaners: &[Box<dyn Cleaner>],
    target: &str,
    sub: Option<&str>,
    selected_items: Option<&[String]>,
    apfs_thin: Option<(u64, u32)>,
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
            cleaners
                .iter()
                .find(|c| c.name() == target)
                .map(|c| c.web_confirmations(selected_items, sub))
                .unwrap_or_default()
        }
    } else {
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

/// The app-quit approvals a preview assumes for its dry run. A real run is
/// only accepted once every requirement is approved, so a plan that skipped
/// the running apps would under-report what that run deletes. Never feed this
/// to a real run: those carry only what the user approved.
pub fn preview_approvals(requirements: &[ConfirmationRequirement]) -> Vec<String> {
    requirements
        .iter()
        .map(|r| &r.id)
        .filter(|id| id.starts_with("app_support_quit:") || id.starts_with("hints_quit:"))
        .cloned()
        .collect()
}

pub(super) fn resolve_confirmations(
    target: &str,
    sub: Option<&str>,
    selected_items: Option<&[String]>,
    apfs_thin: Option<(u64, u32)>,
    deps: &WebDeps,
) -> Vec<ConfirmationRequirement> {
    let cleaners = (deps.list_cleaners)();
    confirmation_requirements(&cleaners, target, sub, selected_items, apfs_thin)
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

pub(super) fn build_skipped_details(entries: &[SkippedEntry], home: &Path) -> Vec<SkippedDetail> {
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
                SkipCause::Reason(r) | SkipCause::Planned(r) => {
                    ("reason", sanitize_reason_text(r, home))
                }
            };
            SkippedDetail {
                path,
                category: category.to_string(),
                reason,
            }
        })
        .collect()
}

pub(super) fn extract_apfs_sudo_commands(entries: &[SkippedEntry]) -> Vec<String> {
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

pub(super) fn classify_error_summary(err: &anyhow::Error) -> ErrorSummary {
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

pub(super) fn handle_jobs_create(req: &RawRequest, state: &AppState) -> RawResponse {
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
        approved_confirmations: preview_approvals(&confirmations),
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

pub(super) fn handle_jobs_confirm(req: &RawRequest, path: &str, state: &AppState) -> RawResponse {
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

pub(super) fn handle_jobs_preview(req: &RawRequest, state: &AppState) -> RawResponse {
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

pub(super) fn handle_batches_create(req: &RawRequest, state: &AppState) -> RawResponse {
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

pub(super) fn handle_batches_get(path: &str, state: &AppState) -> RawResponse {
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

pub(super) fn handle_batches_events(path: &str, state: &AppState) -> RawResponse {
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

pub(super) fn handle_jobs_cancel(path: &str, state: &AppState) -> RawResponse {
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

pub(super) fn handle_jobs_get(path: &str, state: &AppState) -> RawResponse {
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

pub(super) fn handle_jobs_events(path: &str, state: &AppState) -> RawResponse {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::api::handle_api;
    use crate::web::api::run_batch;
    use crate::web::api::run_job;
    use crate::web::api::run_preview_job;
    use crate::web::api::test_support::*;
    use crate::web::http::HttpMethod;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::Mutex;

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

    /// Every pgrep succeeds (the app is running); programs are recorded.
    struct RunningAppRunner(Arc<std::sync::Mutex<Vec<String>>>);

    impl crate::command::CommandRunner for RunningAppRunner {
        fn run(&self, program: &str, _args: &[&str]) -> anyhow::Result<std::process::Output> {
            self.0.lock().unwrap().push(program.to_string());
            Ok(std::process::Output {
                status: Default::default(),
                stdout: Vec::new(),
                stderr: Vec::new(),
            })
        }
        fn exists(&self, _: &str) -> bool {
            true
        }
    }

    #[test]
    fn previews_of_a_selected_running_app_plan_its_bytes_without_quitting() {
        use crate::cleaner::{CleanOptions, Cleaner};
        let tmp = tempfile::TempDir::new().unwrap();
        let cache = tmp.path().join("Library/Application Support/Slack/Cache");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(cache.join("a.bin"), vec![0u8; 4096]).unwrap();
        let expected = crate::format::dir_size(&cache);

        let calls: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        let home = tmp.path().to_path_buf();
        let recorded = Arc::clone(&calls);
        let build = move || {
            crate::cleaners::app_support::AppSupportCleaner::new(
                &home,
                Box::new(RunningAppRunner(Arc::clone(&recorded))),
            )
            .with_min_app_bytes(0)
        };
        let mut deps = test_deps_in(&tmp);
        deps.target_list = vec![("app-support".to_string(), "App support".to_string())];
        let list = build.clone();
        deps.list_cleaners = Arc::new(move || vec![Box::new(list()) as Box<dyn Cleaner>]);
        deps.clean_with_options = Some(Arc::new(move |_, params, dry, rep| {
            assert!(dry, "only previews run here");
            let opts = CleanOptions {
                selected_items: params.selected_items.clone(),
                approved_confirmations: params.approved_confirmations.clone(),
                ..Default::default()
            };
            build().clean(dry, rep, &opts)
        }));
        let state = test_state_with_deps(deps);
        let token = state.token.hex();
        let items = vec!["Slack/Cache".to_string()];

        let body = br#"{"target":"app-support","items":["Slack/Cache"],"dry_run":true}"#.to_vec();
        let resp = handle_api(&post("/api/jobs", body, 8471, &token), &state, 0);
        assert_eq!(resp.status, 202);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["preview"]["freed_bytes"], expected);
        assert_eq!(v["preview"]["skipped"], 0);
        assert_eq!(
            v["preview"]["confirmations_required"][0]["id"],
            "app_support_quit:Slack"
        );

        let id = state
            .jobs
            .lock()
            .unwrap()
            .submit_preview_with_options("app-support", None, Some(items.clone()), None, vec![])
            .unwrap();
        crate::web::api::run_preview_job(&state, id);
        let view = state.jobs.lock().unwrap().get(id).unwrap();
        assert_eq!(view.freed_bytes, expected);

        let batch = state
            .batches
            .lock()
            .unwrap()
            .create(vec![crate::web::jobs::BatchItemSpec {
                target: "app-support".to_string(),
                sub: None,
                items: Some(items),
                thin: None,
            }])
            .unwrap();
        crate::web::api::run_batch(&state, batch);
        let view = state.batches.lock().unwrap().get(batch).unwrap();
        let preview = view.results[0].preview.as_ref().expect("item preview");
        assert_eq!(preview.freed_bytes, expected);
        assert_eq!(preview.skipped, 0);
        assert_eq!(preview.confirmations_required.len(), 1);

        assert!(cache.join("a.bin").exists());
        let calls = calls.lock().unwrap();
        assert!(calls.iter().all(|p| p == "pgrep"), "{calls:?}");
    }

    #[test]
    fn preview_approvals_assume_only_app_quits() {
        let req = |id: &str| crate::cleaner::ConfirmationRequirement {
            id: id.to_string(),
            target: String::new(),
            title: String::new(),
            message: String::new(),
        };
        let reqs = [
            req("app_support_quit:Slack"),
            req("hints_quit:Microsoft Edge"),
            req("colima_full_delete"),
            req("xcode_running"),
            req("apfs_snapshot_urgency_4"),
        ];
        assert_eq!(
            super::preview_approvals(&reqs),
            ["app_support_quit:Slack", "hints_quit:Microsoft Edge"]
        );
    }

    #[test]
    fn jobs_create_with_valid_sub_previews() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.target_list = vec![("hints".to_string(), "Known app hints".to_string())];
        deps.clean_by_name = Arc::new(|_name, _sub, dry, _rep| {
            assert!(dry, "a preview rides the dry-run seam");
            Ok(crate::cleaner::CleanResult::freed("hints", 512, false))
        });
        let state = test_state_with_deps(deps);
        let token = state.token.hex();
        let body = br#"{"target":"hints","sub":"Microsoft Edge","dry_run":true}"#.to_vec();
        let resp = handle_api(&post("/api/jobs", body, 8471, &token), &state, 0);
        assert_eq!(resp.status, 202);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert!(v["job_id"].as_u64().is_some());
        assert!(
            v["preview"]["freed_bytes"].as_u64().unwrap_or(0) > 0,
            "a computable cleaner's preview reports the planned bytes: {v}"
        );
    }

    #[test]
    fn jobs_preview_reports_the_not_computed_zero_signal() {
        // A tool-delegated cleaner keeps CleanResult::empty, and its 0 flows
        // through unchanged for the wizard to word as "no estimate".
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.target_list = vec![("hints".to_string(), "Known app hints".to_string())];
        deps.clean_by_name = Arc::new(|_, _, _, _| Ok(crate::cleaner::CleanResult::empty("hints")));
        let state = test_state_with_deps(deps);
        let token = state.token.hex();
        let body = br#"{"target":"hints","sub":"Microsoft Edge","dry_run":true}"#.to_vec();
        let resp = handle_api(&post("/api/jobs", body, 8471, &token), &state, 0);
        assert_eq!(resp.status, 202);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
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
}
