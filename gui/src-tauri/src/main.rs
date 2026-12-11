//! sasurahime GUI — a thin Tauri IPC translation layer.
//!
//! This binary owns NO deletion path of its own: every scan/clean goes
//! through the same registry seams the CLI and the web flow use
//! (`registry::clean_by_name_with_thin`, `scanner::build_scan_json_document`,
//! `config::Config` re-loaded from the file on every run). The command
//! bodies stay thin; the testable logic (DTO construction, trash-mode
//! resolution, option mapping, error formatting) lives in plain free
//! functions below, unit-tested in `mod tests` without an AppHandle.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use sasurahime::cleaner::{
    CancelClassified, CleanResult, Cleaner, ConfirmationRequirement, SelectableItem,
};
use sasurahime::config::Config;
use sasurahime::progress::ProgressReporter;
use sasurahime::registry::{all_cleaners, clean_by_name_with_thin, ALL_TARGETS};
use sasurahime::scanner::build_scan_json_document_with_progress;
// GUI parity seam: config saves go through the SAME validation and file
// write path as web PUT /api/config (no duplicated rules), and the history
// view reads the library's history module directly.
use sasurahime::history::{compute_stats, default_history_dir, load_history};
use sasurahime::web::api::{
    apply_config_patch, config_version, explore_clean_delete_items, explore_clean_execute,
    explore_clean_preview, explore_clean_safety_check, match_explore_clean_items,
    preview_approvals, resolve_explore_candidate_path, to_explore_item_views, ConfigPatch,
    ConfigPatchError, ExploreCleanMatchError,
};
// GUI parity seam (explore view): the scan ticks flow through the SAME
// throttling collector web's SSE stream uses, and the stored results keep the
// web `ExploreStreamState`'s item shape (managed/unmanaged + latest-only
// refusals).
use sasurahime::cleaner::Removal;
use sasurahime::skip_report::describe_skip;
use sasurahime::web::jobs::{DigestCollector, ExploreItemView, ProgressDigest, SkippedDetail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Emitter, State};

/// The one Tauri progress event, shared by scan / preview / clean / explore.
const PROGRESS_EVENT: &str = "sasurahime://progress";
const STAGE_SCAN: &str = "scan";
const STAGE_PREVIEW: &str = "preview";
const STAGE_CLEAN: &str = "clean";
const STAGE_EXPLORE: &str = "explore";

/// The refusal while an explore scan or explore deletion is running (web
/// `conflict("already_running")`).
const EXPLORE_BUSY_MESSAGE: &str = "探索または削除が実行中です。完了してから再度実行してください。";

/// Per-process state captured once at startup. The config itself is NOT
/// pinned: every command re-reads the file (the web flow convention), and
/// `startup_config` is only the fallback for an unparsable file.
struct GuiState {
    home: PathBuf,
    config_path: PathBuf,
    startup_config: Config,
    /// Latest explore scan results + active flags — the web
    /// `ExploreStreamState`'s role: "not in latest results" refusals and the
    /// post-deletion removal are decided against THIS state.
    explore: std::sync::Arc<std::sync::Mutex<ExploreState>>,
}

/// The explore view's latest scan results (the web `ExploreStreamState`
/// fields the GUI needs; no SSE ring buffer — the IPC command returns the
/// finished result directly and progress rides `sasurahime://progress`).
#[derive(Default)]
struct ExploreState {
    active: bool,
    clean_active: bool,
    preset: String,
    computed_at_secs: Option<u64>,
    managed: Vec<ExploreItemView>,
    unmanaged: Vec<ExploreItemView>,
}

impl ExploreState {
    /// Drops the deleted items from the stored latest results (web
    /// `remove_unmanaged_paths`): a later request for a deleted path is a
    /// "not in latest results" refusal, not a silent re-delete attempt.
    fn remove_unmanaged_paths(&mut self, removed_abs_paths: &std::collections::HashSet<PathBuf>) {
        self.unmanaged
            .retain(|item| !removed_abs_paths.contains(&item.abs_path));
    }
}

// ---------------------------------------------------------------------------
// DTOs (GUI side, camelCase over IPC; core types stay untouched)
// ---------------------------------------------------------------------------

/// One row of `list_targets`: ALL_TARGETS + the cleaner's risk/availability.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TargetInfo {
    name: String,
    description: String,
    risk: &'static str,
    available: bool,
}

/// The APFS thin parameters as the frontend sends them (`apfsThin`).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApfsThinParams {
    target_bytes: u64,
    urgency: u32,
}

/// One skipped entry of a clean/preview result.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SkippedDto {
    path: String,
    reason: String,
    advice: Option<String>,
    detail: Option<String>,
    /// A dry run's prediction: nothing was attempted, so it is no failure.
    planned: bool,
}

/// One pending confirmation requirement of a preview. Web parity: the web
/// preview job stores its `confirmations_required` and the frontend renders
/// them before the user can confirm a run; the GUI preview DTO carries the
/// same list so the user sees WHY a clean is refused.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ConfirmationDto {
    id: String,
    target: String,
    title: String,
    message: String,
}

/// One row of the preview's selectable-item checklist (web's item drawer).
/// A verbatim mapping of the seam's `SelectableItem` — note that item ids
/// live in the CLEANER's own item namespace (`old-a.log`, `DerivedData`,
/// `Library/Caches/Foo`), which is a DIFFERENT namespace from the
/// confirmation ids (`colima_full_delete`, `app_support_quit:Slack`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SelectableItemDto {
    id: String,
    label: String,
    detail: Option<String>,
    size_bytes: Option<u64>,
    default_selected: bool,
    running: bool,
    warning: Option<String>,
}

/// The seam's `CleanResult`, translated for the frontend. `dryRun` tells the
/// preview/clean cases apart without a second field on the JS side.
/// `confirmations` is the preview path's pending requirements and
/// `selectableItems` its item checklist (both empty on the clean path — the
/// command-side gate already refused unapproved runs, and the run replays
/// the selection the preview was made with).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CleanResultDto {
    name: String,
    bytes_freed: u64,
    /// The deletion mode the row shows. Clean path: the seam's own record of
    /// what actually happened (authoritative). Preview path: the mode the
    /// run WOULD use, per-call resolved (`display_uses_trash`) — the dry-run
    /// result's own value is hardcoded `false` and would mislabel every
    /// preview 「完全削除」.
    uses_trash: bool,
    removal: Removal,
    dry_run: bool,
    skipped: Vec<SkippedDto>,
    confirmations: Vec<ConfirmationDto>,
    selectable_items: Vec<SelectableItemDto>,
}

/// The `sasurahime://progress` event payload. `stage` discriminates
/// scan / preview / clean; `message` is the human-facing line (built by the
/// library's `tick_message`, file names only — no absolute OS paths).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProgressPayload {
    stage: &'static str,
    message: String,
    current: usize,
    total: usize,
    size_bytes: u64,
}

/// The config values the settings form edits, plus the file identity the
/// form needs (path for the reveal button, version for the save guard).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ConfigDto {
    config_path: String,
    /// The file's content-hash version, carried as a STRING over IPC: the
    /// u64 FNV hash can exceed 2^53 and a JS number would round it, which
    /// would break the echo-back version guard in `set_config`.
    config_version: String,
    trash_mode: bool,
    suppress: bool,
    deep_suppress: bool,
    logs_keep_days: u32,
    exclude: Vec<String>,
}

/// The explicit-save patch the settings form sends. `logs_keep_days` stays
/// i64 so a negative / over-u32 number arrives HERE as data (rejected with
/// the Japanese range message) instead of as an English serde type error.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ConfigPatchDto {
    config_version: Option<String>,
    trash_mode: Option<bool>,
    suppress: Option<bool>,
    deep_suppress: Option<bool>,
    logs_keep_days: Option<i64>,
    exclude: Option<Vec<String>>,
}

/// One row of the history view. Same data the web historyView renders,
/// assembled on the GUI side from the library's `history` module.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct HistoryEntryDto {
    timestamp: String,
    cleaner: String,
    freed_bytes: u64,
    skipped_count: usize,
    moved_to_trash: bool,
}

/// The history view payload: totals over the whole file plus the entries
/// (newest first, exactly as `load_history` sorts them).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct HistoryDto {
    total_freed: u64,
    run_count: usize,
    entries: Vec<HistoryEntryDto>,
}

/// One row of the explore results. Unlike the web JSON (which skips
/// `abs_path`), the GUI row carries the absolute path too: the Finder button
/// opens it through the existing `reveal_in_finder` command.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExploreItemDto {
    display_path: String,
    abs_path: String,
    size_bytes: u64,
    managed_target: Option<String>,
    parent_size_bytes: Option<u64>,
}

/// The finished explore scan: both sections (the engine's size-desc order)
/// plus the preset that produced them and when it ran (探索日時).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExploreResultsDto {
    preset: String,
    computed_at_secs: u64,
    managed: Vec<ExploreItemDto>,
    unmanaged: Vec<ExploreItemDto>,
}

/// One row of the dry-run preview (sizes only, nothing deleted).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExploreCleanPreviewItemDto {
    display_path: String,
    size_bytes: u64,
}

/// The dry-run branch of the explore clean: the 2-stage confirm's first
/// stage. Nothing is deleted on this path (the shared seam's preview).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExploreCleanPreviewDto {
    dry_run: bool,
    total_bytes: u64,
    items: Vec<ExploreCleanPreviewItemDto>,
}

/// The execution branch of the explore clean. `skipped_details` is the
/// shared path's `SkippedDetail` (path / category / reason) as-is.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExploreCleanResultDto {
    dry_run: bool,
    freed_bytes: u64,
    uses_trash: bool,
    removal: Removal,
    skipped_count: usize,
    skipped_details: Vec<SkippedDetail>,
    cleaned_paths: Vec<String>,
}

// ---------------------------------------------------------------------------
// Testable core: DTO -> core mapping, trash-mode resolution, error formatting
// ---------------------------------------------------------------------------

/// Loads the config from the file, falling back to the startup copy when it
/// cannot be parsed. A MISSING file is `Ok(defaults)` by the library
/// contract, not an error (the web flow's per-call reload convention).
fn load_config_for_run(config_path: &Path, fallback: &Config) -> Config {
    Config::load_from_path(config_path).unwrap_or_else(|_| fallback.clone())
}

/// Resolves the deletion mode from a loaded config: `trash_mode = false`
/// pins Permanent, the default (and any truthy value) stays Trash.
/// Same rule as the web flow — the GUI has no --permanent flag.
fn resolve_trash_mode(config: &Config) -> sasurahime::trash::TrashMode {
    if config.trash_mode {
        sasurahime::trash::TrashMode::Trash
    } else {
        sasurahime::trash::TrashMode::Permanent
    }
}

/// Builds the seam's `CleanOptions` from the IPC DTOs: trash mode follows
/// the freshly loaded config, `selected_items` / `approved_confirmations`
/// pass through untouched (an empty selection stays an empty selection).
fn build_clean_options(
    config: &Config,
    selected_items: Option<Vec<String>>,
    approved_confirmations: Vec<String>,
) -> sasurahime::cleaner::CleanOptions {
    sasurahime::cleaner::CleanOptions {
        trash_mode: resolve_trash_mode(config),
        selected_items,
        approved_confirmations,
        ..Default::default()
    }
}

/// Maps the IPC thin params onto the seam's `(target_bytes, urgency)` tuple,
/// `None` staying `None` (whole-snapshot mode).
fn apfs_thin_to_core(params: Option<ApfsThinParams>) -> Option<(u64, u32)> {
    params.map(|p| (p.target_bytes, p.urgency))
}

/// Builds the target list the scan view renders: every web-supported
/// ALL_TARGETS row with its cleaner's risk label and availability. The
/// CLI-special flows (`caches` / `trash` / `all`) never appear — the GUI runs
/// individual targets only, exactly like the web job list.
fn collect_target_infos(home: &Path, config: &Config) -> Vec<TargetInfo> {
    let cleaners = all_cleaners(home, config);
    ALL_TARGETS
        .iter()
        .filter(|(name, _)| sasurahime::web::is_web_job_supported_target(name))
        .map(|(name, description)| {
            let (risk, available) = match cleaners.iter().find(|c| c.name() == *name) {
                Some(c) => (c.risk().label(), c.is_available()),
                None => ("unknown", false),
            };
            TargetInfo {
                name: (*name).to_string(),
                description: (*description).to_string(),
                risk,
                available,
            }
        })
        .collect()
}

/// The confirmation-gate refusal (web parity with `confirm_with_warnings`
/// → 400 `confirmation_required`): a real clean whose required
/// confirmations are not approved is refused BEFORE the seam runs, with the
/// same wording the web frontend receives. A dedicated type so
/// [`format_gui_error`] passes the wording through verbatim instead of
/// prefixing 「エラー: 」.
#[derive(Debug)]
struct ConfirmationGateRefusal {
    missing_titles: Vec<String>,
}

impl std::fmt::Display for ConfirmationGateRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "確認が必要です: {}", self.missing_titles.join("、"))
    }
}

impl std::error::Error for ConfirmationGateRefusal {}

/// The one gate decision, mirroring web's `confirm_with_warnings`
/// (src/web/jobs.rs): a requirement counts as missing when its id is not in
/// the approved list, and the refusal names the missing titles.
fn unapproved_titles(requirements: &[ConfirmationRequirement], approved: &[String]) -> Vec<String> {
    requirements
        .iter()
        .filter(|req| !approved.iter().any(|a| a == &req.id))
        .map(|req| req.title.clone())
        .collect()
}

/// The deps-free core of the requirement resolution — the SAME helper the
/// web flow uses, over an already-built cleaner list (the preview path builds
/// `all_cleaners` once for both this and the selectable-item checklist).
fn required_confirmations_with(
    cleaners: &[Box<dyn Cleaner>],
    name: &str,
    sub: Option<&str>,
    selected_items: Option<&[String]>,
    apfs_thin: Option<(u64, u32)>,
) -> Vec<ConfirmationRequirement> {
    sasurahime::web::api::confirmation_requirements(cleaners, name, sub, selected_items, apfs_thin)
}

/// The required confirmations for one target run, resolved by the SAME
/// helper the web flow uses (`web::api::confirmation_requirements` over the
/// standard `all_cleaners` construction). The gate is a seam-parity
/// contract, so the resolution is owned once in the library — never copied
/// here.
fn required_confirmations(
    home: &Path,
    config: &Config,
    name: &str,
    sub: Option<&str>,
    selected_items: Option<&[String]>,
    apfs_thin: Option<(u64, u32)>,
) -> Vec<ConfirmationRequirement> {
    let cleaners = all_cleaners(home, config);
    required_confirmations_with(&cleaners, name, sub, selected_items, apfs_thin)
}

/// The target's selectable items for the preview checklist: the SAME source
/// web's `GET /api/targets/:name/items` serves (the cleaner's own
/// `selectable_items()`, gated by `supports_item_selection`). An enumeration
/// error degrades to an empty list instead of failing the preview: web's
/// preview path never walks items either (its /items endpoint 500s alone),
/// so a broken item walk must not take the whole preview down — the
/// checklist just does not render.
fn selectable_items_for(cleaners: &[Box<dyn Cleaner>], name: &str) -> Vec<SelectableItem> {
    cleaners
        .iter()
        .find(|c| c.name() == name)
        .filter(|c| c.supports_item_selection())
        .map(|c| c.selectable_items().unwrap_or_default())
        .unwrap_or_default()
}

/// The dry run's options: the app-quit approvals the real run will require
/// are assumed ([`preview_approvals`]), so the plan includes running apps.
fn preview_options(
    cleaners: &[Box<dyn Cleaner>],
    config: &Config,
    name: &str,
    sub: Option<&str>,
    selected_items: Option<Vec<String>>,
    apfs_thin: Option<(u64, u32)>,
) -> sasurahime::cleaner::CleanOptions {
    let requirements =
        required_confirmations_with(cleaners, name, sub, selected_items.as_deref(), apfs_thin);
    build_clean_options(config, selected_items, preview_approvals(&requirements))
}

/// Runs one target through the shared registry seam. This is the whole clean
/// path of the GUI: config already re-read per call by the command body,
/// options mapped, everything else (spinner-free progress, `CleanCancelled`,
/// the history guard) is the seam's own behavior. `dry_run = true` is the
/// preview path — the seam honours it and no deletion can happen.
///
/// The confirmation gate (web parity): a real clean (`dry_run = false`)
/// whose required confirmations are not approved is refused HERE, before
/// the seam runs — the same decision web's `confirm_with_warnings` makes
/// (400 `confirmation_required`). The preview path is never gated: the
/// preview is how the user LEARNS the requirements, also web parity.
#[allow(clippy::too_many_arguments)]
fn execute_clean(
    home: &Path,
    config: &Config,
    name: &str,
    sub: Option<&str>,
    selected_items: Option<Vec<String>>,
    apfs_thin: Option<(u64, u32)>,
    dry_run: bool,
    approved_confirmations: Vec<String>,
    reporter: &dyn ProgressReporter,
) -> anyhow::Result<CleanResult> {
    if !dry_run {
        let requirements = required_confirmations(
            home,
            config,
            name,
            sub,
            selected_items.as_deref(),
            apfs_thin,
        );
        let missing = unapproved_titles(&requirements, &approved_confirmations);
        if !missing.is_empty() {
            return Err(anyhow::Error::new(ConfirmationGateRefusal {
                missing_titles: missing,
            }));
        }
    }
    let opts = if dry_run {
        preview_options(
            &all_cleaners(home, config),
            config,
            name,
            sub,
            selected_items,
            apfs_thin,
        )
    } else {
        build_clean_options(config, selected_items, approved_confirmations)
    };
    clean_by_name_with_thin(home, config, name, sub, apfs_thin, dry_run, reporter, &opts)
}

/// Translates a seam error into the user-facing message. Cancellation is a
/// neutral notice, unknown-target/unknown-sub spellings get Japanese hints,
/// everything else passes the underlying message through.
fn format_gui_error(err: &anyhow::Error) -> String {
    if err.is_user_cancelled() {
        return "取り消されました。".to_string();
    }
    if err.downcast_ref::<ConfirmationGateRefusal>().is_some() {
        // The gate refusal IS the user-facing wording: the exact message
        // web's 400 `confirmation_required` carries (「確認が必要です: …」).
        return format!("{err:#}");
    }
    let msg = format!("{err:#}");
    if msg.contains("unknown clean target") {
        return "不明な対象です。スキャンを更新してからやり直してください。".to_string();
    }
    if msg.contains("unknown xcode subcategory") {
        return "不明な Xcode サブカテゴリです (derived-data / archives)。".to_string();
    }
    if msg.contains("unknown hints sub-target") {
        return "不明な hints サブターゲットです。スキャン結果のヒント名を確認してください。"
            .to_string();
    }
    format!("エラー: {msg}")
}

/// Maps a seam `ConfirmationRequirement` onto the IPC DTO.
fn to_confirmation_dto(req: &ConfirmationRequirement) -> ConfirmationDto {
    ConfirmationDto {
        id: req.id.clone(),
        target: req.target.clone(),
        title: req.title.clone(),
        message: req.message.clone(),
    }
}

/// Maps a seam `SelectableItem` onto the IPC DTO (camelCase over IPC; core
/// types stay untouched).
fn to_selectable_item_dto(item: &SelectableItem) -> SelectableItemDto {
    SelectableItemDto {
        id: item.id.clone(),
        label: item.label.clone(),
        detail: item.detail.clone(),
        size_bytes: item.size_bytes,
        default_selected: item.default_selected,
        running: item.running,
        warning: item.warning.clone(),
    }
}

/// The `uses_trash` a DTO shows. WHY two sources: a REAL clean's value is
/// the seam's own record of what actually happened (authoritative — the
/// seam contract pins `uses_trash` to the actual deletion), while a
/// PREVIEW's value must NOT come from the result: the CLI-era dry-run
/// convention returns `CleanResult::empty()`, whose `uses_trash` is
/// hardcoded `false` (src/cleaner.rs), which rendered 「完全削除」 for every
/// preview regardless of the trash-mode setting (smoke-test bug). The
/// preview therefore shows the mode the run WOULD use, resolved from the
/// same freshly-loaded config the run resolves (`resolve_trash_mode`,
/// per-call reload) — never a config-file mutation, never a faked result.
fn display_uses_trash(result: &CleanResult, dry_run: bool, config: &Config) -> bool {
    if dry_run {
        resolve_trash_mode(config) == sasurahime::trash::TrashMode::Trash
    } else {
        result.uses_trash
    }
}

/// Maps a seam `CleanResult` onto the IPC DTO. `confirmations` and
/// `selectable_items` are the preview path's pending requirements and item
/// checklist (web parity: what the web preview job surfaces); the clean path
/// passes empty lists. `config` is the freshly-loaded config the run used —
/// it decides the preview's `uses_trash` (see `display_uses_trash`).
fn to_dto(
    result: &CleanResult,
    dry_run: bool,
    config: &Config,
    confirmations: Vec<ConfirmationDto>,
    selectable_items: Vec<SelectableItemDto>,
) -> CleanResultDto {
    CleanResultDto {
        name: result.name.to_string(),
        bytes_freed: result.bytes_freed,
        uses_trash: display_uses_trash(result, dry_run, config),
        removal: result.removal,
        dry_run,
        skipped: result
            .skipped
            .iter()
            .map(|s| {
                let report = describe_skip(&s.reason, &s.path);
                SkippedDto {
                    path: s.path.display().to_string(),
                    reason: report.reason,
                    advice: report.advice,
                    detail: report.detail,
                    planned: s.reason.is_planned(),
                }
            })
            .collect(),
        confirmations,
        selectable_items,
    }
}

/// The progress-init event payload: announces the label and the total.
fn progress_init_payload(stage: &'static str, label: &str, total: usize) -> ProgressPayload {
    ProgressPayload {
        stage,
        message: format!("{label}: 開始"),
        current: 0,
        total,
        size_bytes: 0,
    }
}

/// The progress-tick event payload. The message comes from the library's
/// `tick_message` (file name + count + size, no absolute paths).
fn progress_tick_payload(
    stage: &'static str,
    label: &str,
    path: &Path,
    current: usize,
    total: usize,
    size_bytes: u64,
) -> ProgressPayload {
    ProgressPayload {
        stage,
        message: sasurahime::progress::tick_message(label, path, current, total, size_bytes),
        current,
        total,
        size_bytes,
    }
}

/// Scan-stage tick message with elapsed time. The base wording reuses the
/// library's `tick_message` (file name + count + size, no absolute paths);
/// the GUI appends its own elapsed readout so the other stages
/// (preview/clean/explore) keep their existing messages byte-identical.
fn scan_tick_message(
    label: &str,
    name: &str,
    done: usize,
    total: usize,
    size_bytes: u64,
    elapsed: std::time::Duration,
) -> String {
    format!(
        "{}・経過 {}秒",
        sasurahime::progress::tick_message(
            label,
            std::path::Path::new(name),
            done,
            total,
            size_bytes
        ),
        elapsed.as_secs()
    )
}

/// The progress-finish event payload.
fn progress_finish_payload(stage: &'static str, label: &str, total: usize) -> ProgressPayload {
    ProgressPayload {
        stage,
        message: format!("{label}: 完了"),
        current: total,
        total,
        size_bytes: 0,
    }
}

// ---------------------------------------------------------------------------
// Testable core: config view (shared web write path) and history view
// ---------------------------------------------------------------------------

/// Maps a `Config` onto the settings-form DTO. The form's first installment
/// covers trash mode / suppress / deep_suppress / logs_keep_days / exclude;
/// custom targets, per_cleaner and policy stay file-managed (the reveal
/// button opens config.toml).
fn to_config_dto(config: &Config, config_path: &Path) -> ConfigDto {
    ConfigDto {
        config_path: config_path.display().to_string(),
        config_version: config_version(config_path).to_string(),
        trash_mode: config.trash_mode,
        suppress: config.suppress,
        deep_suppress: config.deep_suppress,
        logs_keep_days: config.logs_keep_days,
        exclude: config.exclude.clone(),
    }
}

/// The logs_keep_days boundary: the shared path validates 1..=3650, but a
/// negative / over-u32 number from the number input must already fail HERE
/// with the same Japanese message (an i64 DTO field cannot express it as a
/// serde type error).
fn logs_keep_days_from_dto(value: Option<i64>) -> Result<Option<u32>, String> {
    match value {
        None => Ok(None),
        Some(n) => match u32::try_from(n) {
            Ok(v) => Ok(Some(v)),
            Err(_) => Err("ログ保持日数は 1〜3650 の範囲で指定してください。".to_string()),
        },
    }
}

/// Maps the IPC patch DTO onto the shared `ConfigPatch` — the web
/// `config_store` write path's input type. Policy fields are not form-ized
/// (first installment), so they always stay `None` = untouched.
fn config_patch_from_dto(dto: &ConfigPatchDto) -> Result<ConfigPatch, String> {
    Ok(ConfigPatch {
        trash_mode: dto.trash_mode,
        suppress: dto.suppress,
        deep_suppress: dto.deep_suppress,
        logs_keep_days: logs_keep_days_from_dto(dto.logs_keep_days)?,
        policy_older_than_days: None,
        policy_larger_than_mb: None,
        policy_include_manual: None,
        exclude: dto.exclude.clone(),
    })
}

/// Maps the shared write-path errors onto the user-facing Japanese
/// messages. The field-specific messages name the form field, not the
/// internal key.
fn format_config_patch_error(err: &ConfigPatchError) -> String {
    match err {
        ConfigPatchError::InvalidValue { field: "logs_keep_days" } => {
            "ログ保持日数は 1〜3650 の範囲で指定してください。".to_string()
        }
        ConfigPatchError::InvalidValue { field: "exclude" } => {
            "除外リストの値が不正です。空の項目・1024 文字を超える項目・制御文字は指定できず、最大 100 件までです。"
                .to_string()
        }
        ConfigPatchError::InvalidValue { field } => format!("設定値が不正です: {field}"),
        ConfigPatchError::VersionConflict => {
            "設定ファイルがほかの操作で更新されています。再読み込みしてから保存してください。".to_string()
        }
        ConfigPatchError::Uneditable => {
            "除外リストが複数行にわたって書かれているため、GUI からは編集できません。config.toml を直接編集してください。"
                .to_string()
        }
        ConfigPatchError::Io => "設定ファイルの書き込みに失敗しました。".to_string(),
    }
}

/// Saves the settings patch through the shared web write path and returns
/// the freshly re-read config (web parity: the caller sees exactly what the
/// next per-call-reload clean will see). The version guard uses the version
/// the form was filled from; a stale form is refused, never overwritten.
fn save_config_patch(config_path: &Path, dto: &ConfigPatchDto) -> Result<Config, String> {
    let patch = config_patch_from_dto(dto)?;
    let expected_version = match &dto.config_version {
        None => None,
        Some(text) => match text.parse::<u64>() {
            Ok(v) => Some(v),
            // Unparsable version text means the form is not trustworthy:
            // the reload flow (same as a conflict) fixes it.
            Err(_) => {
                return Err(format_config_patch_error(
                    &ConfigPatchError::VersionConflict,
                ))
            }
        },
    };
    apply_config_patch(&patch, config_path, expected_version)
        .map_err(|e| format_config_patch_error(&e))?;
    Config::load_from_path(config_path)
        .map_err(|e| format!("設定は保存されましたが、再読み込みに失敗しました: {e:#}"))
}

/// Builds the history DTO straight from the library's `load_history` +
/// `compute_stats` — the same data source the web historyView consumes.
/// Read-only: history writes stay owned by the clean seam; the file's own
/// cap (1000 entries) bounds the payload.
fn to_history_dto(home: &Path) -> HistoryDto {
    let history_path = default_history_dir(home).join("history.json");
    let entries = load_history(&history_path);
    let summary = compute_stats(&entries);
    HistoryDto {
        total_freed: summary.total_freed,
        run_count: summary.run_count,
        entries: summary
            .entries
            .iter()
            .map(|e| HistoryEntryDto {
                timestamp: e.timestamp.clone(),
                cleaner: e.cleaner.clone(),
                freed_bytes: e.freed_bytes,
                skipped_count: e.skipped_count,
                moved_to_trash: e.moved_to_trash,
            })
            .collect(),
    }
}

// ---------------------------------------------------------------------------
// Testable core: explore view (preset scan + individual deletion, the shared
// web seam — the GUI owns NO scan or deletion logic of its own)
// ---------------------------------------------------------------------------

/// Unix seconds for the 探索日時 readout (web's `current_unix_secs`).
fn current_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The preset gate for `explore_scan`: a known preset maps to the SAME root
/// list web `preset_roots` returns, an unknown one is refused — a GUI preset
/// id can never widen the scan scope.
fn explore_roots_for_preset(home: &Path, preset: &str) -> Result<Vec<PathBuf>, String> {
    sasurahime::explorer::preset_roots(home, preset)
        .ok_or_else(|| "探索ルートの指定が不正です。".to_string())
}

fn to_explore_item_dto(item: &ExploreItemView) -> ExploreItemDto {
    ExploreItemDto {
        display_path: item.display_path.clone(),
        abs_path: item.abs_path.display().to_string(),
        size_bytes: item.size_bytes,
        managed_target: item.managed_target.clone(),
        parent_size_bytes: item.parent_size_bytes,
    }
}

fn to_explore_results_dto(
    preset: &str,
    computed_at_secs: u64,
    managed: &[ExploreItemView],
    unmanaged: &[ExploreItemView],
) -> ExploreResultsDto {
    ExploreResultsDto {
        preset: preset.to_string(),
        computed_at_secs,
        managed: managed.iter().map(to_explore_item_dto).collect(),
        unmanaged: unmanaged.iter().map(to_explore_item_dto).collect(),
    }
}

/// The `explore_clean` request paths through the web handler's parse rules:
/// 1..=200 entries, each a non-empty string ≤4096 chars, each resolved
/// through the shared unsafe-path gate (`resolve_explore_candidate_path`),
/// deduped by the resolved candidate.
fn resolve_explore_clean_request(
    home: &Path,
    paths: &[String],
) -> Result<Vec<(String, PathBuf)>, String> {
    if paths.is_empty() || paths.len() > 200 {
        return Err("削除するパスを 1 件以上 200 件以内で指定してください。".to_string());
    }
    let mut seen = std::collections::HashSet::with_capacity(paths.len());
    let mut requested = Vec::with_capacity(paths.len());
    for raw in paths {
        if raw.is_empty() || raw.len() > 4096 {
            return Err("削除できないパスが含まれています。".to_string());
        }
        let candidate = resolve_explore_candidate_path(raw, home)
            .map_err(|_| format!("削除できないパスです: {raw}"))?;
        if seen.insert(candidate.clone()) {
            requested.push((raw.clone(), candidate));
        }
    }
    Ok(requested)
}

/// The shared matcher's refusals in the GUI's Japanese (web maps them onto
/// its 400 `unsafe_path` / 404 `not_found` responses).
fn format_explore_match_error(err: ExploreCleanMatchError) -> String {
    match err {
        ExploreCleanMatchError::ManagedPathMustUseTarget => {
            "管理対象のディレクトリはスキャンタブから削除してください。".to_string()
        }
        ExploreCleanMatchError::NotInLatestResults => {
            "最新の探索結果に含まれないパスです。探索し直してから削除してください。".to_string()
        }
    }
}

/// What the explore clean produced, before DTO mapping: the preview or the
/// execution branch of the shared path (which one is known from the
/// command's own `dry_run` argument — the shared sync fn never crosses it).
#[derive(Debug)]
struct ExploreCleanOutcome {
    total_bytes: u64,
    preview_items: Vec<(String, u64)>,
    freed_bytes: u64,
    uses_trash: bool,
    removal: Removal,
    skipped_count: usize,
    skipped_details: Vec<SkippedDetail>,
    cleaned_paths: Vec<String>,
}

/// The GUI's explore clean — the SAME path web `handle_explore_clean` runs,
/// composed from the shared seam helpers: resolve (unsafe-path gate) → match
/// against the latest results (managed refusal / not-found) → safety
/// re-check → dry-run preview | deletion via `explore_clean_execute` (the
/// ledger + the history recording owner). No deletion logic lives here; the
/// post-deletion removal applies to the SAME state web's handler mutates.
/// `reporter` is the caller's progress sink (command: Tauri emitter, tests:
/// the library's silent reporter).
fn explore_clean_sync(
    home: &Path,
    trash_mode: sasurahime::trash::TrashMode,
    explore: &std::sync::Mutex<ExploreState>,
    paths: &[String],
    dry_run: bool,
    reporter: &dyn sasurahime::progress::ProgressReporter,
) -> Result<ExploreCleanOutcome, String> {
    let requested = resolve_explore_clean_request(home, paths)?;
    let matched = {
        let mut ex = explore
            .lock()
            .map_err(|_| "探索の状態を取得できませんでした。".to_string())?;
        if ex.active || ex.clean_active {
            return Err(EXPLORE_BUSY_MESSAGE.to_string());
        }
        let items = match match_explore_clean_items(&ex.managed, &ex.unmanaged, &requested) {
            Ok(items) => items,
            Err(e) => return Err(format_explore_match_error(e)),
        };
        if !dry_run {
            ex.clean_active = true;
        }
        items
    };
    // The clean_active flag resets on every exit path (web's CleanActiveGuard).
    struct CleanActiveGuard<'a>(&'a std::sync::Mutex<ExploreState>, bool);
    impl Drop for CleanActiveGuard<'_> {
        fn drop(&mut self) {
            if self.1 {
                if let Ok(mut ex) = self.0.lock() {
                    ex.clean_active = false;
                }
            }
        }
    }
    let _guard = CleanActiveGuard(explore, !dry_run);

    // The safety re-check both web branches run BEFORE previewing/deleting.
    if explore_clean_safety_check(home, &matched).is_err() {
        return Err("安全でないパスが含まれるため削除を中止しました。".to_string());
    }

    if dry_run {
        // Preview: sizes only, nothing is deleted (dry_run transparency).
        let (total_bytes, items) = explore_clean_preview(&matched);
        return Ok(ExploreCleanOutcome {
            total_bytes,
            preview_items: items
                .into_iter()
                .map(|i| (i.display_path, i.size_bytes))
                .collect(),
            freed_bytes: 0,
            uses_trash: false,
            removal: Removal::Nothing,
            skipped_count: 0,
            skipped_details: Vec::new(),
            cleaned_paths: Vec::new(),
        });
    }

    // Sizing stays outside the reporter scope (web convention): the walk
    // emits nothing, so the digest sequence only covers the deletions.
    let delete_items = explore_clean_delete_items(&matched);
    let executed = explore_clean_execute(home, &matched, &delete_items, trash_mode, reporter);
    if let Ok(mut ex) = explore.lock() {
        ex.remove_unmanaged_paths(&executed.removed_abs_paths);
    }
    Ok(ExploreCleanOutcome {
        total_bytes: 0,
        preview_items: Vec::new(),
        freed_bytes: executed.freed_bytes,
        uses_trash: executed.uses_trash,
        removal: executed.removal,
        skipped_count: executed.skipped.len(),
        skipped_details: executed.skipped_details,
        cleaned_paths: executed.cleaned_display_paths,
    })
}

/// The explore digest (throttled by the shared `DigestCollector`) as a
/// progress event: its `summary` is the Japanese line web renders
/// (「探索中: …」 while scanning, 「… を掃除中 …」 while deleting).
fn progress_digest_payload(stage: &'static str, digest: &ProgressDigest) -> ProgressPayload {
    ProgressPayload {
        stage,
        message: digest.summary.clone(),
        current: digest.completed,
        total: digest.total,
        size_bytes: digest.bytes_so_far,
    }
}

/// The deletion-phase progress sink of the GUI explore clean: `delete_ledger`'s
/// init/tick calls go through the shared `DigestCollector` (phase "clean",
/// target "explore" — web's own explore-clean collector), so the IPC events
/// carry the same throttled Japanese lines web's SSE stream does. Best-effort
/// emits (a closed window must not abort a running clean).
struct ExploreCleanGuiReporter {
    app: AppHandle,
    collector: std::sync::Mutex<DigestCollector>,
    start: std::time::Instant,
}

impl sasurahime::progress::ProgressReporter for ExploreCleanGuiReporter {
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
            let _ = self
                .app
                .emit(PROGRESS_EVENT, progress_digest_payload(STAGE_EXPLORE, &d));
        }
    }

    fn progress_tick(&self, path: &Path, current: usize, size_bytes: u64) {
        let name = sasurahime::web::jobs::safe_display_name(path);
        let maybe = self
            .collector
            .lock()
            .ok()
            .and_then(|mut c| c.record_tick(&name, current, size_bytes, self.start.elapsed()));
        if let Some(d) = maybe {
            let _ = self
                .app
                .emit(PROGRESS_EVENT, progress_digest_payload(STAGE_EXPLORE, &d));
        }
    }

    fn progress_finish(&self) {}
}

// ---------------------------------------------------------------------------
// ProgressReporter impl: Tauri event emit version
// ---------------------------------------------------------------------------

struct ProgressRunState {
    label: String,
    total: usize,
}

/// Emits the library's progress calls as `sasurahime://progress` events.
/// `show_spinner() => false` so the seam skips the SharedSpinner and feeds
/// this reporter directly; every emit is best-effort (`let _ =`) because a
/// closed window must not abort a running clean. `AppHandle` is Clone+Send,
/// so this reporter moves into `spawn_blocking` closures safely.
struct TauriProgressReporter {
    app: AppHandle,
    stage: &'static str,
    run: std::sync::Mutex<ProgressRunState>,
}

impl TauriProgressReporter {
    fn new(app: AppHandle, stage: &'static str) -> Self {
        Self {
            app,
            stage,
            run: std::sync::Mutex::new(ProgressRunState {
                label: String::new(),
                total: 0,
            }),
        }
    }

    fn run_snapshot(&self) -> (String, usize) {
        self.run
            .lock()
            .map(|run| (run.label.clone(), run.total))
            .unwrap_or_default()
    }

    fn emit(&self, payload: ProgressPayload) {
        let _ = self.app.emit(PROGRESS_EVENT, payload);
    }
}

impl ProgressReporter for TauriProgressReporter {
    fn show_spinner(&self) -> bool {
        false
    }

    fn progress_init(&self, label: &str, total: usize) {
        if let Ok(mut run) = self.run.lock() {
            run.label = label.to_string();
            run.total = total;
        }
        self.emit(progress_init_payload(self.stage, label, total));
    }

    fn progress_tick(&self, path: &Path, current: usize, size_bytes: u64) {
        let (label, total) = self.run_snapshot();
        self.emit(progress_tick_payload(
            self.stage, &label, path, current, total, size_bytes,
        ));
    }

    fn progress_finish(&self) {
        let (label, total) = self.run_snapshot();
        self.emit(progress_finish_payload(self.stage, &label, total));
    }
}

// ---------------------------------------------------------------------------
// IPC commands (thin: extract owned state, run the core on spawn_blocking)
// ---------------------------------------------------------------------------

#[tauri::command]
fn get_app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[tauri::command]
async fn list_targets(state: State<'_, GuiState>) -> Result<Vec<TargetInfo>, String> {
    let home = state.home.clone();
    let config_path = state.config_path.clone();
    let fallback = state.startup_config.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let config = load_config_for_run(&config_path, &fallback);
        collect_target_infos(&home, &config)
    })
    .await
    .map_err(|e| format!("ターゲット一覧の取得に失敗しました: {e}"))
}

/// Scan: read-only, never deletes. The document comes from the PBI-02 seam
/// (`build_scan_json_document`) — the exact `scan --json` bytes.
#[tauri::command]
async fn run_scan(app: AppHandle, state: State<'_, GuiState>) -> Result<String, String> {
    let home = state.home.clone();
    let config_path = state.config_path.clone();
    let fallback = state.startup_config.clone();
    let app2 = app.clone();
    let reporter = TauriProgressReporter::new(app, STAGE_SCAN);
    let scan_started = std::time::Instant::now();
    tauri::async_runtime::spawn_blocking(move || {
        let config = load_config_for_run(&config_path, &fallback);
        let cleaners = all_cleaners(&home, &config);
        reporter.progress_init("スキャン", cleaners.len());
        // Tick per finished cleaner so long runs narrate themselves; the
        // document bytes stay identical to `scan --json` (pinned).
        let document =
            build_scan_json_document_with_progress(&cleaners, &home, |name, done, total, bytes| {
                let _ = app2.emit(
                    PROGRESS_EVENT,
                    ProgressPayload {
                        stage: STAGE_SCAN,
                        message: scan_tick_message(
                            "スキャン",
                            name,
                            done,
                            total,
                            bytes,
                            scan_started.elapsed(),
                        ),
                        current: done,
                        total,
                        size_bytes: bytes,
                    },
                );
            });
        reporter.progress_finish();
        Ok(document)
    })
    .await
    .map_err(|e| format!("スキャンが失敗しました: {e}"))?
}

/// Dry-run preview of one target. This command carries ONLY the dry-run
/// path: `execute_clean` receives `dry_run = true` and the seam guarantees
/// no deletion. The frontend sends no approvals on the preview path.
#[tauri::command]
async fn preview_target(
    app: AppHandle,
    state: State<'_, GuiState>,
    name: String,
    sub: Option<String>,
    selected_items: Option<Vec<String>>,
    apfs_thin: Option<ApfsThinParams>,
) -> Result<CleanResultDto, String> {
    run_clean_command(
        app,
        &state,
        name,
        sub,
        selected_items,
        apfs_thin,
        true,
        Vec::new(),
    )
    .await
}

/// The real clean of one target. Requires the frontend's confirmed
/// preview gate; trash mode follows the freshly re-read config.
#[tauri::command]
async fn clean_target(
    app: AppHandle,
    state: State<'_, GuiState>,
    name: String,
    sub: Option<String>,
    selected_items: Option<Vec<String>>,
    apfs_thin: Option<ApfsThinParams>,
    approved_confirmations: Vec<String>,
) -> Result<CleanResultDto, String> {
    run_clean_command(
        app,
        &state,
        name,
        sub,
        selected_items,
        apfs_thin,
        false,
        approved_confirmations,
    )
    .await
}

/// The shared preview/clean command body: owned state out of `State`, the
/// run on `spawn_blocking`, the result mapped to a DTO or a localized error.
/// The config file is re-read per call (the web flow convention) and fed to
/// both the confirmation gate inside `execute_clean` and the preview DTO's
/// pending-requirements lookup.
#[allow(clippy::too_many_arguments)]
async fn run_clean_command(
    app: AppHandle,
    state: &State<'_, GuiState>,
    name: String,
    sub: Option<String>,
    selected_items: Option<Vec<String>>,
    apfs_thin: Option<ApfsThinParams>,
    dry_run: bool,
    approved_confirmations: Vec<String>,
) -> Result<CleanResultDto, String> {
    let home = state.home.clone();
    let config_path = state.config_path.clone();
    let fallback = state.startup_config.clone();
    let stage = if dry_run { STAGE_PREVIEW } else { STAGE_CLEAN };
    let reporter = TauriProgressReporter::new(app, stage);
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        let config = load_config_for_run(&config_path, &fallback);
        let thin = apfs_thin_to_core(apfs_thin);
        let result = execute_clean(
            &home,
            &config,
            &name,
            sub.as_deref(),
            selected_items.clone(),
            thin,
            dry_run,
            approved_confirmations,
            &reporter,
        )?;
        // Web parity: the PREVIEW response surfaces the pending confirmation
        // requirements AND the selectable-item checklist (web item-drawer
        // parity), both resolved against the SAME cleaner list the web flow
        // builds; a real clean already passed the command-side gate in
        // `execute_clean`, so its DTO carries neither.
        let (confirmations, selectable_items) = if dry_run {
            let cleaners = all_cleaners(&home, &config);
            (
                required_confirmations_with(
                    &cleaners,
                    &name,
                    sub.as_deref(),
                    selected_items.as_deref(),
                    thin,
                )
                .iter()
                .map(to_confirmation_dto)
                .collect(),
                selectable_items_for(&cleaners, &name)
                    .iter()
                    .map(to_selectable_item_dto)
                    .collect(),
            )
        } else {
            (Vec::new(), Vec::new())
        };
        Ok((result, config, confirmations, selectable_items))
    })
    .await
    .map_err(|e| format_gui_error(&anyhow::anyhow!(e)))?;
    outcome
        .map(|(result, config, confirmations, selectable_items)| {
            to_dto(&result, dry_run, &config, confirmations, selectable_items)
        })
        .map_err(|e| format_gui_error(&e))
}

/// The current settings for the form. Read-only: a MISSING config file is
/// the library contract's defaults (`Config::load_from_path`), the same
/// per-call reload convention every other command follows.
#[tauri::command]
async fn get_config(state: State<'_, GuiState>) -> Result<ConfigDto, String> {
    let config_path = state.config_path.clone();
    let fallback = state.startup_config.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let config = load_config_for_run(&config_path, &fallback);
        to_config_dto(&config, &config_path)
    })
    .await
    .map_err(|e| format!("設定の取得に失敗しました: {e}"))
}

/// The explicit save of the settings form. Validation and the file write
/// are the web `config_store`'s own path (`apply_config_patch`), the version
/// guard rejects a stale form, and the response carries the freshly
/// re-read config. A rejected save never touches the file.
#[tauri::command]
async fn set_config(
    state: State<'_, GuiState>,
    patch: ConfigPatchDto,
) -> Result<ConfigDto, String> {
    let config_path = state.config_path.clone();
    let save_path = config_path.clone();
    tauri::async_runtime::spawn_blocking(move || save_config_patch(&save_path, &patch))
        .await
        .map_err(|e| format!("設定の保存に失敗しました: {e}"))?
        .map(|config| to_config_dto(&config, &config_path))
}

/// The history view payload: the real `history.json` (newest first) plus
/// totals. Read-only — the GUI never appends history itself.
#[tauri::command]
async fn get_history(state: State<'_, GuiState>) -> Result<HistoryDto, String> {
    let home = state.home.clone();
    tauri::async_runtime::spawn_blocking(move || to_history_dto(&home))
        .await
        .map_err(|e| format!("履歴の取得に失敗しました: {e}"))
}

/// The explore scan: preset → roots through the web gate (`preset_roots` —
/// unknown presets are refused, never widened), then the SAME engine web's
/// `run_explore_scan` runs, with the per-entry ticks throttled through the
/// shared `DigestCollector` and emitted as `sasurahime://progress` events
/// (stage "explore"). Read-only: scanning never deletes anything.
#[tauri::command]
async fn explore_scan(
    app: AppHandle,
    state: State<'_, GuiState>,
    preset: String,
) -> Result<ExploreResultsDto, String> {
    let home = state.home.clone();
    let explore = state.explore.clone();
    {
        let mut ex = explore
            .lock()
            .map_err(|_| "探索の状態を取得できませんでした。".to_string())?;
        if ex.active || ex.clean_active {
            return Err(EXPLORE_BUSY_MESSAGE.to_string());
        }
        // The preset gate BEFORE flipping active: an unknown preset never
        // wedges the view into "running".
        explore_roots_for_preset(&home, &preset)?;
        ex.active = true;
        ex.preset = preset.clone();
        ex.computed_at_secs = None;
    }
    let preset_label = preset.clone();
    let joined = tauri::async_runtime::spawn_blocking(move || {
        let start = std::time::Instant::now();
        let roots = explore_roots_for_preset(&home, &preset_label)?;
        let opts = sasurahime::explorer::ExploreOptions {
            roots,
            top: None,
            dry_run: false,
        };
        let mut collector = DigestCollector::new("explore", &preset_label);
        let init = collector.record_init(&preset_label, 0, std::time::Duration::ZERO);
        let _ = app.emit(
            PROGRESS_EVENT,
            progress_digest_payload(STAGE_EXPLORE, &init),
        );
        let (managed_raw, unmanaged_raw) = sasurahime::explorer::explore_results_with_progress(
            &home,
            &opts,
            |path, _size, completed, total, total_bytes| {
                let name = sasurahime::web::jobs::safe_display_name(path);
                let maybe = collector.record_snapshot_tick(
                    &name,
                    completed,
                    total,
                    total_bytes,
                    start.elapsed(),
                );
                if let Some(digest) = maybe {
                    let _ = app.emit(
                        PROGRESS_EVENT,
                        progress_digest_payload(STAGE_EXPLORE, &digest),
                    );
                }
            },
        );
        Ok((
            to_explore_item_views(managed_raw, &home),
            to_explore_item_views(unmanaged_raw, &home),
        ))
    })
    .await
    .map_err(|e| format!("探索が失敗しました: {e}"))?;

    let (managed, unmanaged) = match joined {
        Ok(pair) => pair,
        Err(e) => {
            // A failed (panicked) run must never leave the view "active".
            if let Ok(mut ex) = explore.lock() {
                ex.active = false;
            }
            return Err(e);
        }
    };
    let computed_at_secs = current_unix_secs();
    if let Ok(mut ex) = explore.lock() {
        ex.managed = managed.clone();
        ex.unmanaged = unmanaged.clone();
        ex.computed_at_secs = Some(computed_at_secs);
        ex.active = false;
    }
    Ok(to_explore_results_dto(
        &preset,
        computed_at_secs,
        &managed,
        &unmanaged,
    ))
}

/// The shared dry-run/execute command body: owned state out of `State`, the
/// shared seam on `spawn_blocking`, and trash mode resolved from the freshly
/// re-read config (web `fresh_config` convention) so a settings change takes
/// effect on the next deletion without a restart.
async fn run_explore_clean_command(
    app: AppHandle,
    state: &State<'_, GuiState>,
    paths: Vec<String>,
    dry_run: bool,
) -> Result<ExploreCleanOutcome, String> {
    let home = state.home.clone();
    let config_path = state.config_path.clone();
    let fallback = state.startup_config.clone();
    let explore = state.explore.clone();
    let reporter = ExploreCleanGuiReporter {
        app,
        collector: std::sync::Mutex::new(DigestCollector::new("clean", "explore")),
        start: std::time::Instant::now(),
    };
    tauri::async_runtime::spawn_blocking(move || {
        let config = load_config_for_run(&config_path, &fallback);
        let trash_mode = resolve_trash_mode(&config);
        explore_clean_sync(&home, trash_mode, &explore, &paths, dry_run, &reporter)
    })
    .await
    .map_err(|e| format!("探索の削除が失敗しました: {e}"))?
}

/// The 2-stage confirm's first stage: sizes only, nothing deleted.
#[tauri::command]
async fn explore_dry_run(
    app: AppHandle,
    state: State<'_, GuiState>,
    paths: Vec<String>,
) -> Result<ExploreCleanPreviewDto, String> {
    let outcome = run_explore_clean_command(app, &state, paths, true).await?;
    Ok(ExploreCleanPreviewDto {
        dry_run: true,
        total_bytes: outcome.total_bytes,
        items: outcome
            .preview_items
            .into_iter()
            .map(|(display_path, size_bytes)| ExploreCleanPreviewItemDto {
                display_path,
                size_bytes,
            })
            .collect(),
    })
}

/// The real deletion of explore results. The frontend's confirmed preview
/// gate is the ONLY caller; trash mode follows the freshly re-read config.
#[tauri::command]
async fn explore_clean(
    app: AppHandle,
    state: State<'_, GuiState>,
    paths: Vec<String>,
) -> Result<ExploreCleanResultDto, String> {
    let outcome = run_explore_clean_command(app, &state, paths, false).await?;
    Ok(ExploreCleanResultDto {
        dry_run: false,
        freed_bytes: outcome.freed_bytes,
        uses_trash: outcome.uses_trash,
        removal: outcome.removal,
        skipped_count: outcome.skipped_count,
        skipped_details: outcome.skipped_details,
        cleaned_paths: outcome.cleaned_paths,
    })
}

/// Reveals a path in the OS file manager (Finder on macOS). The Windows
/// branch is prepared in the skill's default shape; Linux is an explicit
/// error, not a silent no-op.
#[tauri::command]
fn reveal_in_finder(path: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .args(["-R", path])
            .spawn()
            .map_err(|e| format!("Finder を開けませんでした: {e}"))?;
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer")
            .args(["/select,", path])
            .spawn()
            .map_err(|e| format!("エクスプローラーを開けませんでした: {e}"))?;
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = path;
        Err("reveal_in_finder is only supported on macOS and Windows".to_string())
    }
}

/// Directories appended to a minimal PATH when missing (`$HOME` entries are
/// expanded against the real home). A Finder/launchd .app launch starts with
/// `/usr/bin:/bin:/usr/sbin:/sbin` only, so the external-tool lookups behind
/// `SystemCommandRunner::exists` (uv/brew/colima/go/...) would report 未導入
/// and refuse cleans for tools that ARE installed — a silent CLI/web parity
/// break for desktop launches that a shell-launched smoke test never sees.
const LAUNCHD_PATH_ADDITIONS: &[&str] = &[
    "/opt/homebrew/bin",
    "/opt/homebrew/sbin",
    "/usr/local/bin",
    "/usr/local/sbin",
    "$HOME/.cargo/bin",
    "$HOME/.local/bin",
];

/// Appends the missing standard dev-tool locations to `path` ($HOME entries
/// expanded against `home`): existing entries keep their order and their
/// duplicates, only absent additions are appended once, and an empty PATH
/// becomes the additions alone. Pure so the rules are unit-testable.
fn augment_path(path: &str, home: &Path, additions: &[&str]) -> String {
    let home_str = home.to_string_lossy();
    let mut entries: Vec<String> = if path.is_empty() {
        Vec::new()
    } else {
        path.split(':').map(str::to_string).collect()
    };
    for addition in additions {
        let dir = addition.replace("$HOME", home_str.as_ref());
        if !entries.iter().any(|e| e == &dir) {
            entries.push(dir);
        }
    }
    entries.join(":")
}

fn main() {
    let home = sasurahime::config::resolved_home_dir().expect("cannot determine HOME directory");
    // WHY (launchd's minimal PATH): a Finder/launchd .app launch gives this
    // process `/usr/bin:/bin:/usr/sbin:/sbin` only, so tool lookups
    // (`SystemCommandRunner::exists` → uv/brew/colima/go/...) report 未導入
    // and cleans get refused even for installed tools. Appending the
    // missing standard locations once at startup, before any command
    // handling runs, restores parity with the terminal-launched CLI/web
    // (same lookups, same results) — it adds no deletion path of its own.
    // Existing entries are never removed or reordered (see `augment_path`).
    // macOS only: the ':' separator is the macOS PATH convention (Windows
    // support stays a prepared shape, and its separator would differ).
    #[cfg(target_os = "macos")]
    {
        let path = std::env::var("PATH").unwrap_or_default();
        let augmented = augment_path(&path, &home, LAUNCHD_PATH_ADDITIONS);
        if augmented != path {
            std::env::set_var("PATH", augmented);
        }
    }
    let config_path = home.join(".config/sasurahime/config.toml");
    let startup_config = Config::load_from_path(&config_path).unwrap_or_else(|_| Config::default());
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(GuiState {
            home,
            config_path,
            startup_config,
            explore: std::sync::Arc::new(std::sync::Mutex::new(ExploreState::default())),
        })
        .invoke_handler(tauri::generate_handler![
            get_app_version,
            list_targets,
            run_scan,
            preview_target,
            clean_target,
            get_config,
            set_config,
            get_history,
            explore_scan,
            explore_dry_run,
            explore_clean,
            reveal_in_finder
        ])
        .run(tauri::generate_context!())
        .expect("error while running sasurahime GUI");
}

#[cfg(test)]
mod tests {
    use super::*;
    use sasurahime::cleaner::{CleanResult, SkipCause, SkippedEntry};
    use std::fs;

    fn temp_config(contents: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let path = dir.path().join("config.toml");
        fs::write(&path, contents).expect("write config");
        (dir, path)
    }

    // --- trash-mode resolution (the web flow convention: per-call reload) ---

    #[test]
    fn resolve_trash_mode_defaults_to_trash() {
        let mode = resolve_trash_mode(&Config::default());
        assert_eq!(mode, sasurahime::trash::TrashMode::Trash);
    }

    #[test]
    fn resolve_trash_mode_rereads_the_file_on_every_call() {
        // The pin for "config を呼び出し毎に読み直す": the same path flips
        // the resolved mode between two loads, so a GUI settings change
        // (future PBI) takes effect on the next run without a restart.
        let (_dir, path) = temp_config("trash_mode = true\n");
        let fallback = Config::default();
        assert_eq!(
            resolve_trash_mode(&load_config_for_run(&path, &fallback)),
            sasurahime::trash::TrashMode::Trash
        );
        fs::write(&path, "trash_mode = false\n").expect("rewrite config");
        assert_eq!(
            resolve_trash_mode(&load_config_for_run(&path, &fallback)),
            sasurahime::trash::TrashMode::Permanent
        );
    }

    #[test]
    fn resolve_trash_mode_falls_back_to_the_startup_copy_on_parse_errors() {
        let (_dir, path) = temp_config("trash_mode = false\n");
        let fallback = Config {
            trash_mode: false,
            ..Default::default()
        };
        // A valid file wins over the startup copy.
        assert_eq!(
            resolve_trash_mode(&load_config_for_run(&path, &fallback)),
            sasurahime::trash::TrashMode::Permanent
        );
        // A garbage file is unparsable: the startup copy (not Trash) wins.
        fs::write(&path, "not [valid toml").expect("write garbage");
        assert_eq!(
            resolve_trash_mode(&load_config_for_run(&path, &fallback)),
            sasurahime::trash::TrashMode::Permanent
        );
        // A missing file is "defaults" by the library contract (load_from_path
        // returns Ok(default), not an error), so the resolution is Trash.
        let missing = _dir.path().join("absent.toml");
        assert_eq!(
            resolve_trash_mode(&load_config_for_run(&missing, &fallback)),
            sasurahime::trash::TrashMode::Trash
        );
    }

    // --- CleanOptions mapping: sub / selected_items / apfs_thin transparency

    #[test]
    fn build_clean_options_maps_trash_mode_and_keeps_selections() {
        let config = Config {
            trash_mode: false,
            ..Default::default()
        };
        let opts = build_clean_options(&config, Some(vec!["a".to_string()]), vec!["w1".into()]);
        assert_eq!(opts.trash_mode, sasurahime::trash::TrashMode::Permanent);
        assert_eq!(opts.selected_items, Some(vec!["a".to_string()]));
        assert_eq!(opts.approved_confirmations, vec!["w1".to_string()]);
    }

    #[test]
    fn build_clean_options_keeps_an_empty_selection_explicitly_empty() {
        // `Some(vec![])` cleans nothing — collapsing it to `None` would turn
        // an explicit "no items" into "whole target".
        let opts = build_clean_options(&Config::default(), Some(vec![]), Vec::new());
        assert_eq!(opts.selected_items, Some(vec![]));
    }

    #[test]
    fn build_clean_options_leaves_filters_at_defaults() {
        let opts = build_clean_options(&Config::default(), None, Vec::new());
        assert!(!opts.all);
        assert!(!opts.include_manual);
        assert_eq!(opts.older_than_days, None);
        assert_eq!(opts.larger_than_mb, None);
    }

    #[test]
    fn apfs_thin_to_core_maps_params_and_none() {
        assert_eq!(apfs_thin_to_core(None), None);
        assert_eq!(
            apfs_thin_to_core(Some(ApfsThinParams {
                target_bytes: 10_000_000_000,
                urgency: 2,
            })),
            Some((10_000_000_000, 2))
        );
    }

    // --- error formatting ---------------------------------------------------

    #[test]
    fn format_gui_error_localizes_unknown_target() {
        let err = anyhow::anyhow!("unknown clean target: foo");
        let msg = format_gui_error(&err);
        assert!(msg.contains("不明な対象"), "{msg}");
        assert!(!msg.contains("foo"), "raw internals stay hidden: {msg}");
    }

    #[test]
    fn format_gui_error_localizes_unknown_sub_spellings() {
        let xcode = format_gui_error(&anyhow::anyhow!(
            "unknown xcode subcategory: bogus (expected derived-data, ...)"
        ));
        assert!(xcode.contains("Xcode サブカテゴリ"), "{xcode}");
        let hints = format_gui_error(&anyhow::anyhow!("unknown hints sub-target: bogus"));
        assert!(hints.contains("hints サブターゲット"), "{hints}");
    }

    #[test]
    fn format_gui_error_passes_other_errors_through() {
        let err = anyhow::anyhow!("something exploded");
        assert_eq!(format_gui_error(&err), "エラー: something exploded");
    }

    // --- DTO mapping ----------------------------------------------------------

    #[test]
    fn to_dto_maps_freed_result_and_dry_run_flag() {
        let result = CleanResult::freed("uv", 4096, true);
        let dto = to_dto(&result, false, &Config::default(), Vec::new(), Vec::new());
        assert_eq!(dto.name, "uv");
        assert_eq!(dto.bytes_freed, 4096);
        assert!(dto.uses_trash);
        assert!(!dto.dry_run);
        assert!(dto.skipped.is_empty());
        assert!(dto.confirmations.is_empty());
        assert!(dto.selectable_items.is_empty());
    }

    #[test]
    fn to_dto_explains_a_refused_trash_move_and_marks_predictions() {
        let mut result = CleanResult::freed("orphan-containers", 0, false);
        result.skipped = vec![
            sasurahime::cleaner::SkippedEntry {
                path: PathBuf::from("/Users/x/Library/Group Containers/group.example"),
                reason: sasurahime::cleaner::SkipCause::Delete(
                    sasurahime::cleaner::DeleteError::TrashRefused(
                        "you don\u{2019}t have permission to access it".to_string(),
                    ),
                ),
            },
            sasurahime::cleaner::SkippedEntry {
                path: PathBuf::from("/Users/x/busy"),
                reason: sasurahime::cleaner::SkipCause::Planned("running".to_string()),
            },
        ];
        result.removal = Removal::Nothing;
        let dto = to_dto(&result, false, &Config::default(), Vec::new(), Vec::new());
        assert_eq!(dto.removal, Removal::Nothing);
        assert!(dto.skipped[0].reason.contains("権限がない"));
        assert!(dto.skipped[0].advice.is_some());
        assert!(dto.skipped[0]
            .detail
            .as_deref()
            .unwrap()
            .contains("permission"));
        assert!(!dto.skipped[0].planned);
        assert!(dto.skipped[1].planned);
        assert_eq!(dto.skipped[1].reason, "running");
    }

    #[test]
    fn to_dto_maps_skipped_entries() {
        let mut result = CleanResult::freed("logs", 0, true);
        result.skipped.push(SkippedEntry {
            path: PathBuf::from("/tmp/a b/log.txt"),
            reason: SkipCause::Reason("使用中".to_string()),
        });
        let dto = to_dto(&result, true, &Config::default(), Vec::new(), Vec::new());
        assert!(dto.dry_run);
        assert_eq!(dto.skipped.len(), 1);
        assert_eq!(dto.skipped[0].path, "/tmp/a b/log.txt");
        assert_eq!(dto.skipped[0].reason, "使用中");
    }

    #[test]
    fn preview_dto_uses_trash_follows_the_resolved_trash_mode() {
        // スモーク修正波 pin: the preview showed 「完全削除」 even in trash
        // mode because the seam's dry-run result is `CleanResult::empty()`,
        // whose `uses_trash` is hardcoded false. The preview DTO must carry
        // the mode the RUN would resolve from the same per-call config
        // (trash_mode on → uses_trash true, off → false); the dry-run
        // result's own (always false) value never wins.
        let dry_run_result = CleanResult::empty("cargo");
        let (_on, on_path) = temp_config("trash_mode = true\n");
        let on = to_dto(
            &dry_run_result,
            true,
            &load_config_for_run(&on_path, &Config::default()),
            Vec::new(),
            Vec::new(),
        );
        assert!(on.uses_trash);
        let (_off, off_path) = temp_config("trash_mode = false\n");
        let off = to_dto(
            &dry_run_result,
            true,
            &load_config_for_run(&off_path, &Config::default()),
            Vec::new(),
            Vec::new(),
        );
        assert!(!off.uses_trash);
        // The seam's bytes stay the seam's bytes (0 here): the fix never
        // fakes anything but the deletion-mode display.
        assert_eq!(on.bytes_freed, 0);
        assert!(on.dry_run);
    }

    #[test]
    fn clean_dto_keeps_the_seam_result_uses_trash_over_the_config() {
        // The real run's `uses_trash` is the seam's authoritative record of
        // what actually happened: it passes through even when it contradicts
        // the config snapshot (a seam-contract pin, not a config echo).
        let config = Config {
            trash_mode: true,
            ..Default::default()
        };
        let dto = to_dto(
            &CleanResult::freed("cargo", 4096, false),
            false,
            &config,
            Vec::new(),
            Vec::new(),
        );
        assert!(!dto.uses_trash);
        assert_eq!(dto.bytes_freed, 4096);
        assert!(!dto.dry_run);
    }

    // --- target list ----------------------------------------------------------

    #[test]
    fn collect_target_infos_lists_web_supported_targets_only() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let infos = collect_target_infos(tmp.path(), &Config::default());
        assert!(!infos.is_empty());
        for info in &infos {
            assert!(
                sasurahime::web::is_web_job_supported_target(&info.name),
                "CLI-special target leaked into the GUI list: {}",
                info.name
            );
        }
        let names: Vec<&str> = infos.iter().map(|i| i.name.as_str()).collect();
        for special in ["caches", "trash", "all"] {
            assert!(!names.contains(&special), "{special} must not appear");
        }
        let uv = infos.iter().find(|i| i.name == "uv").expect("uv listed");
        assert_eq!(uv.risk, "Safe");
        assert!(!uv.description.is_empty());
    }

    // --- preview path: the seam honours dry_run (no deletion, ever) ----------

    #[test]
    fn preview_via_the_seam_reports_the_planned_bytes() {
        // The dry-run seam reports the deletion plan's bytes, and every planned
        // file survives. 0 means nothing was planned or nothing is computable.
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let reporter = NullProgressReporter;
        let cache = tmp.path().join(".cargo/registry/cache/pkg");
        std::fs::create_dir_all(&cache).expect("cache dir");
        std::fs::write(cache.join("dummy.crate"), b"x").expect("cache file");

        let result = execute_clean(
            tmp.path(),
            &Config::default(),
            "cargo",
            None,
            None,
            None,
            true,
            Vec::new(),
            &reporter,
        )
        .expect("dry-run must not fail");
        assert_eq!(
            result.bytes_freed,
            sasurahime::format::dir_size(&cache),
            "the plan's bytes ride the dry-run result"
        );
        assert!(
            cache.join("dummy.crate").exists(),
            "a dry run must not delete"
        );
        assert!(result.uses_trash, "the default config resolves to Trash");
    }

    #[test]
    fn preview_of_an_unknown_target_is_an_error() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let reporter = NullProgressReporter;
        let err = execute_clean(
            tmp.path(),
            &Config::default(),
            "no-such-target",
            None,
            None,
            None,
            true,
            Vec::new(),
            &reporter,
        )
        .expect_err("unknown target must fail");
        assert!(format_gui_error(&err).contains("不明な対象"));
    }

    /// Test reporter: no rendering, exactly like the Tauri reporter's
    /// `show_spinner() => false` contract.
    struct NullProgressReporter;

    impl ProgressReporter for NullProgressReporter {
        fn show_spinner(&self) -> bool {
            false
        }
        fn progress_init(&self, _label: &str, _total: usize) {}
        fn progress_tick(&self, _path: &Path, _current: usize, _size_bytes: u64) {}
        fn progress_finish(&self) {}
    }

    // --- progress payloads ----------------------------------------------------

    #[test]
    fn scan_tick_message_names_cleaner_count_size_and_elapsed() {
        let msg = scan_tick_message(
            "スキャン",
            "mise",
            3,
            56,
            2097152,
            std::time::Duration::from_secs(12),
        );
        assert_eq!(msg, "スキャン: mise (3/56, 2.0 MB)・経過 12秒");
    }

    #[test]
    fn progress_tick_payload_names_the_file_without_absolute_paths() {
        let payload = progress_tick_payload(
            STAGE_CLEAN,
            "logs",
            Path::new("/Users/u/.local/share/kilo/log/old.log"),
            1,
            3,
            4096,
        );
        assert_eq!(payload.stage, "clean");
        assert!(payload.message.contains("old.log"), "{:?}", payload.message);
        assert!(
            !payload.message.contains("/Users"),
            "the message must not leak absolute paths"
        );
        assert_eq!(payload.current, 1);
        assert_eq!(payload.total, 3);
        assert_eq!(payload.size_bytes, 4096);
    }

    #[test]
    fn progress_init_and_finish_payloads_carry_the_label_and_total() {
        let init = progress_init_payload(STAGE_SCAN, "スキャン", 12);
        assert_eq!(init.stage, "scan");
        assert_eq!(init.total, 12);
        assert!(init.message.contains("スキャン"));
        let finish = progress_finish_payload(STAGE_PREVIEW, "logs", 3);
        assert_eq!(finish.stage, "preview");
        assert_eq!(finish.current, 3);
        assert!(finish.message.contains("完了"));
    }

    // --- confirmation gate (web parity: confirmation_required) ---------------

    #[test]
    fn confirmation_gate_refuses_a_real_clean_with_unapproved_confirmations() {
        // Web parity pin: a REAL clean (dry_run = false) of a confirm-gated
        // target (colima) with an empty approved list is refused by the
        // command layer BEFORE the seam runs — the same decision web's
        // `confirm_with_warnings` makes (400 `confirmation_required`), with
        // the same message. The refusal precedes `clean_by_name_with_thin`,
        // so no cleaner code (and no external tool) executes here.
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let reporter = NullProgressReporter;
        let err = execute_clean(
            tmp.path(),
            &Config::default(),
            "colima",
            None,
            None,
            None,
            false,
            Vec::new(),
            &reporter,
        )
        .expect_err("unapproved confirmations must refuse the clean");
        // Exact web wording (`確認が必要です: {titles joined by 、}`), no
        // 「エラー: 」 prefix in front of it.
        assert_eq!(format_gui_error(&err), "確認が必要です: colima の削除確認");
    }

    #[test]
    fn confirmation_gate_allows_a_clean_when_every_requirement_is_approved() {
        // The gate decision pinned WITHOUT executing the destructive
        // command: the requirements resolved through the shared web helper
        // are fully covered by the approved list → the missing set is
        // empty and the run would proceed to the seam.
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let requirements =
            required_confirmations(tmp.path(), &Config::default(), "colima", None, None, None);
        let ids: Vec<String> = requirements.iter().map(|r| r.id.clone()).collect();
        assert_eq!(ids, vec!["colima_full_delete".to_string()]);
        assert!(
            unapproved_titles(&requirements, &ids).is_empty(),
            "a fully approved run must pass the gate"
        );
        // The unapproved side of the same decision (web semantics): the
        // refusal names the missing requirement's title.
        assert_eq!(
            unapproved_titles(&requirements, &[]),
            vec!["colima の削除確認".to_string()]
        );
    }

    /// Every pgrep succeeds (the app is running); programs are recorded.
    struct RunningAppRunner(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

    impl sasurahime::command::CommandRunner for RunningAppRunner {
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
    fn preview_of_a_selected_running_app_plans_its_bytes_without_quitting() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let cache = tmp.path().join("Library/Caches/Microsoft Edge");
        fs::create_dir_all(&cache).expect("cache dir");
        fs::write(cache.join("data.bin"), vec![0u8; 4096]).expect("cache file");
        let calls = std::sync::Arc::default();
        let cleaners: Vec<Box<dyn Cleaner>> =
            vec![Box::new(sasurahime::hint::KnownAppHintsCleaner::new(
                tmp.path(),
                Box::new(RunningAppRunner(std::sync::Arc::clone(&calls))),
            ))];
        let selected = Some(vec!["Microsoft Edge".to_string()]);

        let opts = preview_options(&cleaners, &Config::default(), "hints", None, selected, None);
        let result = cleaners[0]
            .clean(true, &NullProgressReporter, &opts)
            .expect("dry run");

        assert_eq!(result.bytes_freed, sasurahime::format::dir_size(&cache));
        assert!(result.skipped.is_empty());
        assert!(cache.join("data.bin").exists());
        let calls = calls.lock().unwrap();
        assert!(calls.iter().all(|p| p == "pgrep"), "{calls:?}");
    }

    #[test]
    fn preview_is_not_blocked_by_the_confirmation_gate() {
        // Web parity: the preview is how the user LEARNS the requirements,
        // so the gate must not refuse a dry-run. colima's dry-run never
        // executes the tool (`run_tool` prints [dry-run] or skips
        // not-found) and the fallback delete is unreachable on a preview
        // of an existing tool.
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let reporter = NullProgressReporter;
        let result = execute_clean(
            tmp.path(),
            &Config::default(),
            "colima",
            None,
            None,
            None,
            true,
            Vec::new(),
            &reporter,
        );
        assert!(
            result.is_ok(),
            "the preview must not be gated: {:?}",
            result.err()
        );
    }

    #[test]
    fn preview_surfaces_the_pending_confirmations_for_the_frontend() {
        // The preview DTO's pending list comes from the SAME helper the web
        // preview job uses (`web::api::confirmation_requirements`) — the
        // apfs thin mode's urgency-4 requirement included — and maps onto
        // the DTO the frontend renders.
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let pending = required_confirmations(
            tmp.path(),
            &Config::default(),
            "apfs-snapshot",
            None,
            None,
            Some((10_000_000_000, 4)),
        );
        let ids: Vec<&str> = pending.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["apfs_snapshot_urgency_4"]);
        let dtos = pending.iter().map(to_confirmation_dto).collect();
        let dto = to_dto(
            &CleanResult::freed("uv", 0, true),
            true,
            &Config::default(),
            dtos,
            Vec::new(),
        );
        assert_eq!(dto.confirmations.len(), 1);
        assert_eq!(dto.confirmations[0].id, "apfs_snapshot_urgency_4");
        assert!(!dto.confirmations[0].title.is_empty());
        assert!(!dto.confirmations[0].message.is_empty());
    }

    #[test]
    fn unapproved_titles_reports_only_the_partially_approved_requirements() {
        // The gate decision's boundary (全部承認 / 一部承認 / 空): a
        // requirement counts as missing only when its id is absent from the
        // approved list. app-support's per-running-app requirements are the
        // real-world shape (one per selected running app).
        let reqs = vec![
            ConfirmationRequirement {
                id: "app_support_quit:Slack".to_string(),
                target: "app-support".to_string(),
                title: "Slack の自動終了確認".to_string(),
                message: "Slack が現在実行中です。".to_string(),
            },
            ConfirmationRequirement {
                id: "app_support_quit:Chrome".to_string(),
                target: "app-support".to_string(),
                title: "Chrome の自動終了確認".to_string(),
                message: "Chrome が現在実行中です。".to_string(),
            },
        ];
        // 空: everything is missing (the existing colima refusal pins this
        // end-to-end; here the count is pinned on a multi-requirement run).
        assert_eq!(unapproved_titles(&reqs, &[]).len(), 2);
        // 一部承認: only the unapproved requirement is named.
        assert_eq!(
            unapproved_titles(&reqs, &["app_support_quit:Slack".to_string()]),
            vec!["Chrome の自動終了確認".to_string()]
        );
        // 全部承認: nothing is missing — the gate would pass.
        let all: Vec<String> = reqs.iter().map(|r| r.id.clone()).collect();
        assert!(unapproved_titles(&reqs, &all).is_empty());
    }

    // --- selectable-item checklist (web item-drawer parity) ------------------

    /// library-logs fixture: two stale logs under `<home>/Library/Logs`. The
    /// seam's item ids for this target are the file names (its own item
    /// namespace — nothing like `colima_full_delete`).
    fn stale_log_fixture(home: &Path) -> (PathBuf, PathBuf) {
        let logs = home.join("Library/Logs");
        fs::create_dir_all(&logs).expect("mkdir Library/Logs");
        let a = logs.join("old-a.log");
        let b = logs.join("old-b.log");
        fs::write(&a, vec![1u8; 1024]).expect("write a");
        fs::write(&b, vec![2u8; 2048]).expect("write b");
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(200 * 86400);
        for file in [&a, &b] {
            fs::File::options()
                .write(true)
                .open(file)
                .expect("open fixture")
                .set_times(std::fs::FileTimes::new().set_modified(past))
                .expect("backdate fixture mtime");
        }
        (a, b)
    }

    #[test]
    fn selectable_items_for_maps_the_seam_items_for_selection_targets() {
        // Web parity: the checklist source is the cleaner's own
        // `selectable_items()` behind `supports_item_selection()` — the same
        // gate web's GET /api/targets/:name/items applies.
        let tmp = tempfile::TempDir::new().expect("temp dir");
        stale_log_fixture(tmp.path());
        let cleaners = all_cleaners(tmp.path(), &Config::default());
        let items = selectable_items_for(&cleaners, "library-logs");
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert!(ids.contains(&"old-a.log"), "{ids:?}");
        assert!(ids.contains(&"old-b.log"), "{ids:?}");
        assert!(items.iter().all(|i| i.size_bytes.unwrap_or(0) > 0));
        // A target without item selection (uv) has no checklist rows, and
        // neither has an unknown target.
        assert!(selectable_items_for(&cleaners, "uv").is_empty());
        assert!(selectable_items_for(&cleaners, "no-such-target").is_empty());
    }

    #[test]
    fn selectable_item_dto_maps_the_camel_case_shape() {
        let item = SelectableItem {
            id: "DerivedData".to_string(),
            label: "DerivedData".to_string(),
            detail: Some("~/Library/Developer/Xcode/DerivedData".to_string()),
            size_bytes: Some(4096),
            default_selected: true,
            running: true,
            warning: Some("Xcode が実行中です".to_string()),
        };
        let value = serde_json::to_value(to_selectable_item_dto(&item)).unwrap();
        assert_eq!(value["id"], "DerivedData");
        assert_eq!(value["label"], "DerivedData");
        assert_eq!(value["detail"], "~/Library/Developer/Xcode/DerivedData");
        assert_eq!(value["sizeBytes"], 4096);
        assert_eq!(value["defaultSelected"], true);
        assert_eq!(value["running"], true);
        assert_eq!(value["warning"], "Xcode が実行中です");
    }

    #[test]
    fn to_dto_carries_selectable_items_on_the_preview_path_only() {
        let item = SelectableItem {
            id: "old-a.log".to_string(),
            label: "old-a.log".to_string(),
            detail: None,
            size_bytes: Some(1024),
            default_selected: false,
            running: false,
            warning: None,
        };
        let preview = to_dto(
            &CleanResult::freed("library-logs", 0, true),
            true,
            &Config::default(),
            Vec::new(),
            vec![to_selectable_item_dto(&item)],
        );
        assert!(preview.dry_run);
        assert_eq!(preview.selectable_items.len(), 1);
        assert_eq!(preview.selectable_items[0].id, "old-a.log");
        // The clean path replays the previewed selection and carries neither
        // the checklist nor a pending list.
        let clean = to_dto(
            &CleanResult::freed("library-logs", 4096, false),
            false,
            &Config::default(),
            Vec::new(),
            Vec::new(),
        );
        assert!(!clean.dry_run);
        assert!(clean.selectable_items.is_empty());
        assert!(clean.confirmations.is_empty());
    }

    #[test]
    fn execute_clean_passes_selected_items_through_to_the_seam() {
        // BDD: 選択可能項目を絞って実行する — the GUI path
        // (execute_clean → clean_by_name_with_thin) hands `selected_items`
        // to the seam untouched: the preview with a selection reports only
        // the selection's bytes and deletes nothing, the real run deletes
        // only the selected item. HOME is pointed at the sandbox because a
        // real run with freed bytes records history (the seam's own guard).
        let dir = tempfile::TempDir::new().expect("temp dir");
        let home = dir.path().canonicalize().expect("canonicalize");
        let (a, b) = stale_log_fixture(&home);
        let _guard = HomeGuard::set(&home);
        let config = Config {
            trash_mode: false,
            ..Default::default()
        };
        let reporter = NullProgressReporter;

        let preview = execute_clean(
            &home,
            &config,
            "library-logs",
            None,
            Some(vec!["old-a.log".to_string()]),
            None,
            true,
            Vec::new(),
            &reporter,
        )
        .expect("a preview with a selection must not fail");
        assert_eq!(preview.bytes_freed, sasurahime::format::dir_size(&a));
        assert!(a.exists() && b.exists(), "a preview never deletes");

        let run = execute_clean(
            &home,
            &config,
            "library-logs",
            None,
            Some(vec!["old-a.log".to_string()]),
            None,
            false,
            Vec::new(),
            &reporter,
        )
        .expect("the selected run must pass the gate (library-logs has no confirmations)");
        assert!(!a.exists(), "the selected item is deleted");
        assert!(b.exists(), "the unselected item survives");
        assert!(run.bytes_freed > 0);
    }

    // --- launchd PATH augmentation -------------------------------------------

    #[test]
    fn augment_path_appends_missing_standard_dirs() {
        // (a) missing dirs get added, $HOME entries expand against home.
        let home = Path::new("/Users/dev");
        let out = augment_path(
            "/usr/bin:/bin",
            home,
            &["/opt/homebrew/bin", "$HOME/.cargo/bin"],
        );
        assert_eq!(out, "/usr/bin:/bin:/opt/homebrew/bin:/Users/dev/.cargo/bin");
    }

    #[test]
    fn augment_path_preserves_existing_order_and_duplicates() {
        // (b) existing entries (the duplicate included) stay first, in
        // order; only the absent addition is appended, exactly once.
        let home = Path::new("/Users/dev");
        let out = augment_path(
            "/usr/local/bin:/opt/homebrew/bin:/usr/local/bin",
            home,
            &["/opt/homebrew/bin", "/usr/local/sbin"],
        );
        assert_eq!(
            out,
            "/usr/local/bin:/opt/homebrew/bin:/usr/local/bin:/usr/local/sbin"
        );
    }

    #[test]
    fn augment_path_handles_an_empty_path() {
        // (c) an empty PATH becomes the additions alone.
        let home = Path::new("/Users/dev");
        let out = augment_path("", home, &["$HOME/.local/bin", "/usr/local/bin"]);
        assert_eq!(out, "/Users/dev/.local/bin:/usr/local/bin");
    }

    // --- config view: the shared web write path -----------------------------

    /// A full-form patch DTO; the tests flip the fields they care about.
    fn patch_dto() -> ConfigPatchDto {
        ConfigPatchDto {
            config_version: None,
            trash_mode: None,
            suppress: None,
            deep_suppress: None,
            logs_keep_days: None,
            exclude: None,
        }
    }

    #[test]
    fn config_dto_carries_the_version_string_and_the_form_fields() {
        let (_dir, path) = temp_config("trash_mode = false\nexclude = [\"a\"]\n");
        let config = load_config_for_run(&path, &Config::default());
        let dto = to_config_dto(&config, &path);
        assert!(!dto.trash_mode);
        assert!(!dto.suppress);
        assert!(!dto.deep_suppress);
        assert_eq!(dto.logs_keep_days, 7, "the library default");
        assert_eq!(dto.exclude, vec!["a"]);
        assert!(
            dto.config_path.ends_with("config.toml"),
            "{}",
            dto.config_path
        );
        // The version travels as a string and must parse back to the exact
        // hash (a u64 hash does not survive a JS number round-trip).
        assert_eq!(
            dto.config_version.parse::<u64>().unwrap(),
            sasurahime::web::api::config_version(&path)
        );
    }

    #[test]
    fn set_config_flips_trash_mode_and_the_next_reload_sees_it() {
        // BDD: 設定ビューで trash モードをオフにして保存すると config.toml
        // が更新され、次の clean (呼び出し毎再読み込み) が新しいモードで
        // 走る。他の設定行は変わらない。
        let (_dir, path) = temp_config("trash_mode = true\n");
        let mut dto = patch_dto();
        dto.trash_mode = Some(false);
        let saved = save_config_patch(&path, &dto).expect("save");
        assert!(!saved.trash_mode);
        assert_eq!(saved.logs_keep_days, 7, "untouched lines keep their values");
        // The next per-call reload — what the next GUI clean resolves —
        // sees the saved mode.
        assert!(!load_config_for_run(&path, &Config::default()).trash_mode);
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("trash_mode = false"),
            "{}",
            std::fs::read_to_string(&path).unwrap()
        );
    }

    #[test]
    fn set_config_keeps_unrelated_lines_untouched() {
        let (_dir, path) =
            temp_config("trash_mode = true\n\n[[custom]]\nname = \"a\"\npath = \"/tmp/a\"\n");
        let mut dto = patch_dto();
        dto.logs_keep_days = Some(30);
        let saved = save_config_patch(&path, &dto).expect("save");
        assert_eq!(saved.logs_keep_days, 30);
        assert!(saved.trash_mode, "trash_mode stays");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("[[custom]]"), "{text}");
        assert!(text.contains("path = \"/tmp/a\""), "{text}");
    }

    #[test]
    fn set_config_rejects_out_of_range_keep_days_without_touching_the_file() {
        // BDD: 不正な設定値は保存前に弾かれ、config.toml は書き換わらない。
        // 負の数は DTO 境界で、0 / 上限超過は共有検証で拒否される。
        let (_dir, path) = temp_config("trash_mode = true\n");
        let before = std::fs::read_to_string(&path).unwrap();
        for value in [-1i64, 0, 3651] {
            let mut dto = patch_dto();
            dto.logs_keep_days = Some(value);
            let err = save_config_patch(&path, &dto).expect_err("must refuse");
            assert!(err.contains("ログ保持日数"), "{err}");
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                before,
                "a rejected save must not write the file"
            );
        }
    }

    #[test]
    fn set_config_writes_the_exclude_list_and_the_suppress_flags() {
        let (_dir, path) = temp_config("trash_mode = true\n");
        let mut dto = patch_dto();
        dto.suppress = Some(true);
        dto.deep_suppress = Some(true);
        dto.exclude = Some(vec![
            "~/Playground/secret".to_string(),
            "node_modules".to_string(),
        ]);
        let saved = save_config_patch(&path, &dto).expect("save");
        assert!(saved.suppress);
        assert!(saved.deep_suppress);
        assert_eq!(saved.exclude, vec!["~/Playground/secret", "node_modules"]);
        let reloaded = load_config_for_run(&path, &Config::default());
        assert!(reloaded.suppress);
        assert!(reloaded.deep_suppress);
        assert_eq!(reloaded.exclude.len(), 2);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("suppress = true"), "{text}");
        assert!(text.contains("deep_suppress = true"), "{text}");
        assert!(
            text.contains("exclude = [\"~/Playground/secret\", \"node_modules\"]"),
            "{text}"
        );
    }

    #[test]
    fn set_config_refuses_an_over_limit_exclude_list_without_writing() {
        let (_dir, path) = temp_config("trash_mode = true\n");
        let before = std::fs::read_to_string(&path).unwrap();
        let mut dto = patch_dto();
        dto.exclude = Some((0..101).map(|i| format!("p{i}")).collect());
        let err = save_config_patch(&path, &dto).expect_err("101 items must refuse");
        assert!(err.contains("除外リスト"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn set_config_refuses_a_multiline_exclude_span_as_uneditable() {
        let (_dir, path) = temp_config("trash_mode = true\nexclude = [\n  \"a\",\n]\n");
        let before = std::fs::read_to_string(&path).unwrap();
        let mut dto = patch_dto();
        dto.exclude = Some(vec!["x".to_string()]);
        let err = save_config_patch(&path, &dto).expect_err("a spanning array is uneditable");
        assert!(err.contains("複数行"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn set_config_detects_a_version_conflict_from_the_stale_form() {
        // Web parity of the optimistic-concurrency guard: the second save
        // echoes the pre-save version, so it must be refused and the file
        // must keep the first save's content. A reload (refill from the
        // returned dto) fixes it.
        let (_dir, path) = temp_config("trash_mode = true\n");
        let mut dto = patch_dto();
        dto.trash_mode = Some(false);
        dto.config_version = Some(sasurahime::web::api::config_version(&path).to_string());
        save_config_patch(&path, &dto).expect("the first save has the fresh version");
        let err = save_config_patch(&path, &dto).expect_err("the stale version must conflict");
        assert!(err.contains("再読み込み"), "{err}");
        assert!(!load_config_for_run(&path, &Config::default()).trash_mode);
        // The version the save RESPONSE would carry (the file's new hash):
        // saving with it works.
        let mut fresh = patch_dto();
        fresh.trash_mode = Some(true);
        fresh.config_version = Some(sasurahime::web::api::config_version(&path).to_string());
        save_config_patch(&path, &fresh).expect("the fresh version accepts the save");
        assert!(load_config_for_run(&path, &Config::default()).trash_mode);
    }

    #[test]
    fn set_config_creates_a_missing_config_file() {
        // The form on a fresh install: no file yet — defaults in the form,
        // and the first save creates the file through the shared path.
        let dir = tempfile::TempDir::new().expect("temp dir");
        let path = dir.path().join("config.toml");
        assert!(!path.exists());
        let mut dto = patch_dto();
        dto.trash_mode = Some(false);
        dto.logs_keep_days = Some(14);
        let saved = save_config_patch(&path, &dto).expect("save");
        assert!(!saved.trash_mode);
        assert_eq!(saved.logs_keep_days, 14);
        assert!(path.exists(), "the save must create the file");
    }

    #[test]
    fn set_config_unparsable_version_text_is_treated_as_a_stale_form() {
        let (_dir, path) = temp_config("trash_mode = true\n");
        let before = std::fs::read_to_string(&path).unwrap();
        let mut dto = patch_dto();
        dto.trash_mode = Some(false);
        dto.config_version = Some("not-a-number".to_string());
        let err = save_config_patch(&path, &dto).expect_err("unparsable version text");
        assert!(err.contains("再読み込み"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn config_patch_from_dto_maps_the_form_shape_and_boundaries() {
        let mut dto = patch_dto();
        dto.trash_mode = Some(false);
        dto.suppress = Some(true);
        dto.logs_keep_days = Some(3650);
        dto.exclude = Some(vec!["a".to_string()]);
        assert_eq!(
            config_patch_from_dto(&dto).unwrap(),
            ConfigPatch {
                trash_mode: Some(false),
                suppress: Some(true),
                deep_suppress: None,
                logs_keep_days: Some(3650),
                policy_older_than_days: None,
                policy_larger_than_mb: None,
                policy_include_manual: None,
                exclude: Some(vec!["a".to_string()]),
            }
        );
        // The upper u32 boundary stays data (the shared range check rejects
        // it); beyond u32 it is refused at the DTO mapping.
        dto.logs_keep_days = Some(i64::from(u32::MAX));
        assert!(config_patch_from_dto(&dto).is_ok());
        dto.logs_keep_days = Some(i64::from(u32::MAX) + 1);
        assert!(config_patch_from_dto(&dto).is_err());
    }

    #[test]
    fn format_config_patch_error_maps_every_variant_to_japanese() {
        let cases = [
            (
                ConfigPatchError::InvalidValue {
                    field: "logs_keep_days",
                },
                "ログ保持日数",
            ),
            (
                ConfigPatchError::InvalidValue { field: "exclude" },
                "除外リスト",
            ),
            (
                ConfigPatchError::InvalidValue { field: "other" },
                "設定値が不正です",
            ),
            (ConfigPatchError::VersionConflict, "再読み込み"),
            (ConfigPatchError::Uneditable, "複数行"),
            (ConfigPatchError::Io, "書き込みに失敗"),
        ];
        for (err, needle) in cases {
            let msg = format_config_patch_error(&err);
            assert!(msg.contains(needle), "{err:?} => {msg}");
        }
    }

    // --- history view: the library's history module, read-only -------------

    fn history_entry(
        ts: &str,
        cleaner: &str,
        freed: u64,
        trash: bool,
    ) -> sasurahime::history::HistoryEntry {
        sasurahime::history::HistoryEntry {
            timestamp: ts.to_string(),
            cleaner: cleaner.to_string(),
            freed_bytes: freed,
            skipped_count: 0,
            moved_to_trash: trash,
        }
    }

    #[test]
    fn get_history_is_an_empty_state_without_a_history_file() {
        // BDD: 履歴ファイルが存在しないとき、履歴ビューはエラーではなく
        // 空状態のデータを受け取る。
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let dto = to_history_dto(tmp.path());
        assert_eq!(dto.total_freed, 0);
        assert_eq!(dto.run_count, 0);
        assert!(dto.entries.is_empty());
    }

    #[test]
    fn get_history_returns_the_real_entries_newest_first_with_the_trash_mode() {
        // BDD: clean の結果が履歴に載る — the DTO is exactly what
        // load_history + compute_stats see, including the trash/delete
        // distinction the 方法 column renders.
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let dir = default_history_dir(tmp.path());
        sasurahime::history::append_history(
            &history_entry("2026-05-24T10:00:00+09:00", "brew", 200, false),
            &dir,
        )
        .unwrap();
        sasurahime::history::append_history(
            &history_entry("2026-05-25T10:30:00+09:00", "uv", 500, true),
            &dir,
        )
        .unwrap();
        let dto = to_history_dto(tmp.path());
        assert_eq!(dto.run_count, 2);
        assert_eq!(dto.total_freed, 700);
        assert_eq!(dto.entries.len(), 2);
        assert_eq!(dto.entries[0].cleaner, "uv", "newest first");
        assert_eq!(dto.entries[0].freed_bytes, 500);
        assert!(dto.entries[0].moved_to_trash);
        assert_eq!(dto.entries[1].cleaner, "brew");
        assert!(!dto.entries[1].moved_to_trash);
    }

    #[test]
    fn get_history_passes_a_file_beyond_the_cap_through_unchanged() {
        // 上限件: the history FILE caps itself at 1000 entries on append;
        // the DTO must not silently cap further — the totals and the count
        // stay the file's truth (the frontend renders what it gets).
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let dir = default_history_dir(tmp.path());
        std::fs::create_dir_all(&dir).unwrap();
        let entries: Vec<sasurahime::history::HistoryEntry> = (0..1050)
            .map(|i| {
                let day = 1 + i / (24 * 60);
                let hour = (i / 60) % 24;
                let minute = i % 60;
                history_entry(
                    &format!("2026-05-{day:02}T{hour:02}:{minute:02}:00+09:00"),
                    "uv",
                    10,
                    false,
                )
            })
            .collect();
        std::fs::write(
            dir.join("history.json"),
            serde_json::to_string(&entries).unwrap(),
        )
        .unwrap();
        let dto = to_history_dto(tmp.path());
        assert_eq!(dto.run_count, 1050);
        assert_eq!(dto.entries.len(), 1050);
        assert_eq!(dto.total_freed, 10_500);
        // i = 1049 is the newest generated timestamp (all entries stay on
        // day 1: hour = (i / 60) % 24 → 17:29 at the top of the range).
        assert_eq!(
            dto.entries[0].timestamp, "2026-05-01T17:29:00+09:00",
            "newest first"
        );
    }

    // --- explore view: preset gate, DTO mapping, the shared deletion path ---

    #[test]
    fn test_builds_link_the_library_with_the_history_guard() {
        const { assert!(sasurahime::history::HISTORY_GUARD_ENABLED) }
    }

    /// Serializes every env-HOME swap in this module. `cargo test` runs the
    /// suite in parallel threads of one process, and unsynchronized
    /// save/restore chains break under interleaving: test A sets HOME=A
    /// (prev=real HOME), test B sets HOME=B (prev=A), A restores first and
    /// HOME ends up pointing at the deleted tempdir A after B drops. While
    /// HOME is wrong, a sibling's `write_history_entry_if_needed` (the
    /// history owner resolves env HOME itself) appends an "explore" entry to
    /// the REAL user's history.json. Holding the lock across each guard's
    /// construction→drop keeps every restore paired with the value it saved.
    /// Poison recovery follows the repo's HOME_LOCK convention
    /// (`src/main.rs` bin tests): a panicking test still restores HOME on
    /// unwind, so the lock needs no poisoning semantics.
    static HOME_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// HOME swapped onto a path for the duration of a test (restored on
    /// drop). The shared seam's safety checks (`is_safe_delete_target`,
    /// `symlink_scope`) resolve env HOME fail-closed at call time, so the
    /// explore tests point it at their tempdir sandbox — the web suite's
    /// EnvGuard convention, serialized by HOME_LOCK (see above) so the swap
    /// windows never overlap. The other GUI tests pass explicit paths and
    /// never read env HOME, so they need no guard.
    struct HomeGuard {
        previous: Option<String>,
        /// Held for the whole lifetime: `drop` restores HOME before the
        /// field drop releases the lock.
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl HomeGuard {
        fn set(home: &Path) -> Self {
            let lock = HOME_LOCK.lock().unwrap_or_else(|p| p.into_inner());
            let previous = std::env::var("HOME").ok();
            std::env::set_var("HOME", home);
            Self {
                previous,
                _lock: lock,
            }
        }
    }

    impl Drop for HomeGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var("HOME", value),
                None => std::env::remove_var("HOME"),
            }
        }
    }

    #[test]
    fn explore_roots_resolves_known_presets_and_refuses_unknown() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        assert_eq!(
            explore_roots_for_preset(home, "caches").unwrap(),
            vec![home.join("Library/Caches"), home.join(".cache")]
        );
        assert_eq!(
            explore_roots_for_preset(home, "home").unwrap(),
            vec![home.to_path_buf()]
        );
        assert_eq!(
            explore_roots_for_preset(home, "default").unwrap(),
            sasurahime::explorer::default_roots(home)
        );
        // An unknown preset id is refused: the GUI can never widen the scan
        // scope beyond the web preset list.
        assert!(explore_roots_for_preset(home, "free-path").is_err());
    }

    #[test]
    fn explore_results_dto_maps_the_camel_case_shape_and_both_sections() {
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
        let dto = to_explore_results_dto("default", 1_700_000_000, &managed, &unmanaged);
        let value = serde_json::to_value(&dto).unwrap();
        assert_eq!(value["preset"], "default");
        assert_eq!(value["computedAtSecs"], 1_700_000_000);
        assert_eq!(value["managed"][0]["displayPath"], "~/.cache/uv");
        assert_eq!(value["managed"][0]["absPath"], "/Users/u/.cache/uv");
        assert_eq!(value["managed"][0]["sizeBytes"], 10);
        assert_eq!(value["managed"][0]["managedTarget"], "uv");
        assert_eq!(
            value["managed"][0]["parentSizeBytes"],
            serde_json::Value::Null
        );
        assert_eq!(value["unmanaged"][0]["displayPath"], "~/.cache/mystery");
        assert_eq!(
            value["unmanaged"][0]["managedTarget"],
            serde_json::Value::Null
        );
    }

    #[test]
    fn explore_dto_carries_parent_size() {
        let view = ExploreItemView {
            display_path: "~/.local/share/bigtool/logs".to_string(),
            abs_path: PathBuf::from("/Users/u/.local/share/bigtool/logs"),
            size_bytes: 100,
            managed_target: None,
            parent_size_bytes: Some(200),
        };
        let dto = to_explore_item_dto(&view);
        assert_eq!(dto.parent_size_bytes, Some(200));
        let value = serde_json::to_value(&dto).unwrap();
        assert_eq!(value["parentSizeBytes"], 200);
    }

    #[test]
    fn explore_clean_request_resolves_dedupes_and_refuses_bad_paths() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let doomed = home.join(".cache/doomed");
        fs::create_dir_all(&doomed).unwrap();
        let _guard = HomeGuard::set(&home);
        // Duplicate display paths dedupe onto one requested item.
        let requested = resolve_explore_clean_request(
            &home,
            &["~/.cache/doomed".to_string(), "~/.cache/doomed".to_string()],
        )
        .unwrap();
        assert_eq!(requested.len(), 1);
        assert_eq!(requested[0].1, doomed);
        // The refusals the web handler returns 400 for.
        assert!(resolve_explore_clean_request(&home, &[]).is_err(), "empty");
        assert!(
            resolve_explore_clean_request(&home, &["".to_string()]).is_err(),
            "empty string"
        );
        assert!(
            resolve_explore_clean_request(&home, &["..".to_string()]).is_err(),
            "traversal"
        );
        assert!(
            resolve_explore_clean_request(&home, &["~".to_string()]).is_err(),
            "home itself"
        );
        assert!(
            resolve_explore_clean_request(&home, &["/".to_string()]).is_err(),
            "filesystem root"
        );
        assert!(
            resolve_explore_clean_request(
                &home,
                &["/etc/hosts".to_string(), "~/.cache/doomed".to_string()]
            )
            .is_err(),
            "a path outside home refuses the whole request"
        );
    }

    #[test]
    fn explore_clean_match_refusals_map_to_the_gui_messages() {
        // Managed result → the scan-tab guidance; unscanned path → rescan
        // guidance. Both decisions come from the SHARED matcher (pinned in
        // the library); this pins the GUI's message mapping on top.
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
        let explore = std::sync::Mutex::new(ExploreState {
            managed,
            unmanaged,
            ..Default::default()
        });
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let _guard = HomeGuard::set(&home);

        let err = explore_clean_sync(
            &home,
            sasurahime::trash::TrashMode::Trash,
            &explore,
            &["~/.cache/uv".to_string()],
            false,
            &sasurahime::progress::DeepSuppressReporter,
        )
        .unwrap_err();
        assert_eq!(
            err,
            "管理対象のディレクトリはスキャンタブから削除してください。"
        );

        let err = explore_clean_sync(
            &home,
            sasurahime::trash::TrashMode::Trash,
            &explore,
            &["~/.cache/never-scanned".to_string()],
            true,
            &sasurahime::progress::DeepSuppressReporter,
        )
        .unwrap_err();
        assert!(err.starts_with("最新の探索結果に含まれないパスです"));
    }

    #[test]
    fn explore_clean_dry_run_previews_sizes_and_touches_nothing() {
        // Dry-run transparency: the preview reports the item's size, the
        // file survives, uses_trash stays false, and the stored results are
        // untouched (the item stays listed after the preview).
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let doomed = home.join(".cache/doomed");
        fs::create_dir_all(&doomed).unwrap();
        fs::write(doomed.join("blob.bin"), vec![b'x'; 512]).unwrap();
        let _guard = HomeGuard::set(&home);
        let explore = std::sync::Mutex::new(ExploreState {
            unmanaged: vec![ExploreItemView {
                display_path: "~/.cache/doomed".to_string(),
                abs_path: doomed.clone(),
                size_bytes: 512,
                managed_target: None,
                parent_size_bytes: None,
            }],
            ..Default::default()
        });
        let outcome = explore_clean_sync(
            &home,
            sasurahime::trash::TrashMode::Trash,
            &explore,
            &["~/.cache/doomed".to_string()],
            true,
            &sasurahime::progress::DeepSuppressReporter,
        )
        .unwrap();
        assert!(doomed.exists(), "a dry run never deletes");
        assert_eq!(outcome.freed_bytes, 0);
        assert!(!outcome.uses_trash);
        assert!(outcome.skipped_details.is_empty());
        assert_eq!(outcome.cleaned_paths, Vec::<String>::new());
        assert_eq!(outcome.preview_items.len(), 1);
        assert_eq!(outcome.preview_items[0].0, "~/.cache/doomed");
        assert!(outcome.preview_items[0].1 > 0, "the size is measured");
        assert_eq!(outcome.total_bytes, outcome.preview_items[0].1);
        assert!(
            explore.lock().unwrap().unmanaged.len() == 1,
            "the preview keeps the results intact"
        );
    }

    #[test]
    fn explore_clean_runs_the_real_deletion_through_the_shared_seam() {
        // The REAL deletion branch (Permanent mode — trash_mode = false, the
        // web test convention): the shared `explore_clean_execute` runs, the
        // item is gone, the outcome reports the freed bytes and no trash,
        // the skipped details are empty, and the state bookkeeping drops the
        // deleted item from the stored latest results.
        let dir = tempfile::TempDir::new().unwrap();
        fs::write(dir.path().join("config.toml"), "trash_mode = false\n").unwrap();
        let home = dir.path().canonicalize().unwrap();
        let doomed = home.join(".cache/doomed");
        fs::create_dir_all(&doomed).unwrap();
        fs::write(doomed.join("blob.bin"), vec![b'h'; 4096]).unwrap();
        let explore = std::sync::Mutex::new(ExploreState {
            unmanaged: vec![ExploreItemView {
                display_path: "~/.cache/doomed".to_string(),
                abs_path: doomed.clone(),
                size_bytes: 4096,
                managed_target: None,
                parent_size_bytes: None,
            }],
            ..Default::default()
        });
        // The history owner resolves HOME itself; point it at the tempdir so
        // the recording stays inside the test sandbox.
        let _guard = HomeGuard::set(&home);
        let outcome = explore_clean_sync(
            &home,
            sasurahime::trash::TrashMode::Permanent,
            &explore,
            &["~/.cache/doomed".to_string()],
            false,
            &sasurahime::progress::DeepSuppressReporter,
        )
        .unwrap();
        assert!(!doomed.exists(), "the real clean deletes the item");
        assert!(outcome.freed_bytes >= 4096);
        assert!(!outcome.uses_trash, "Permanent mode never claims Trash");
        assert_eq!(outcome.skipped_count, 0);
        assert_eq!(outcome.cleaned_paths, vec!["~/.cache/doomed".to_string()]);
        assert!(outcome.preview_items.is_empty());
        // The bookkeeping: the deleted item left the stored results, and a
        // repeat request is now the not-found refusal (web parity: a deleted
        // path is never silently re-deletable).
        assert!(explore.lock().unwrap().unmanaged.is_empty());
        let err = explore_clean_sync(
            &home,
            sasurahime::trash::TrashMode::Permanent,
            &explore,
            &["~/.cache/doomed".to_string()],
            false,
            &sasurahime::progress::DeepSuppressReporter,
        )
        .unwrap_err();
        assert!(err.starts_with("最新の探索結果に含まれないパスです"));
    }
}
