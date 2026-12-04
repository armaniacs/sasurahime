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

use sasurahime::cleaner::{CancelClassified, CleanResult};
use sasurahime::config::Config;
use sasurahime::progress::ProgressReporter;
use sasurahime::registry::{all_cleaners, clean_by_name_with_thin, ALL_TARGETS};
use sasurahime::scanner::build_scan_json_document;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Emitter, State};

/// The one Tauri progress event, shared by scan / preview / clean.
const PROGRESS_EVENT: &str = "sasurahime://progress";
const STAGE_SCAN: &str = "scan";
const STAGE_PREVIEW: &str = "preview";
const STAGE_CLEAN: &str = "clean";

/// Per-process state captured once at startup. The config itself is NOT
/// pinned: every command re-reads the file (the web flow convention), and
/// `startup_config` is only the fallback for an unparsable file.
struct GuiState {
    home: PathBuf,
    config_path: PathBuf,
    startup_config: Config,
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
}

/// The seam's `CleanResult`, translated for the frontend. `dryRun` tells the
/// preview/clean cases apart without a second field on the JS side.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CleanResultDto {
    name: String,
    bytes_freed: u64,
    uses_trash: bool,
    dry_run: bool,
    skipped: Vec<SkippedDto>,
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

/// Runs one target through the shared registry seam. This is the whole clean
/// path of the GUI: config re-read per call, options mapped, everything else
/// (spinner-free progress, `CleanCancelled`, the history guard) is the
/// seam's own behavior. `dry_run = true` is the preview path — the seam
/// honours it and no deletion can happen.
#[allow(clippy::too_many_arguments)]
fn execute_clean(
    home: &Path,
    config_path: &Path,
    fallback_config: &Config,
    name: &str,
    sub: Option<&str>,
    selected_items: Option<Vec<String>>,
    apfs_thin: Option<(u64, u32)>,
    dry_run: bool,
    approved_confirmations: Vec<String>,
    reporter: &dyn ProgressReporter,
) -> anyhow::Result<CleanResult> {
    let config = load_config_for_run(config_path, fallback_config);
    let opts = build_clean_options(&config, selected_items, approved_confirmations);
    clean_by_name_with_thin(
        home, &config, name, sub, apfs_thin, dry_run, reporter, &opts,
    )
}

/// Translates a seam error into the user-facing message. Cancellation is a
/// neutral notice, unknown-target/unknown-sub spellings get Japanese hints,
/// everything else passes the underlying message through.
fn format_gui_error(err: &anyhow::Error) -> String {
    if err.is_user_cancelled() {
        return "取り消されました。".to_string();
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

/// Maps a seam `CleanResult` onto the IPC DTO.
fn to_dto(result: &CleanResult, dry_run: bool) -> CleanResultDto {
    CleanResultDto {
        name: result.name.to_string(),
        bytes_freed: result.bytes_freed,
        uses_trash: result.uses_trash,
        dry_run,
        skipped: result
            .skipped
            .iter()
            .map(|s| SkippedDto {
                path: s.path.display().to_string(),
                reason: s.reason.to_string(),
            })
            .collect(),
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
    let reporter = TauriProgressReporter::new(app, STAGE_SCAN);
    tauri::async_runtime::spawn_blocking(move || {
        let config = load_config_for_run(&config_path, &fallback);
        let cleaners = all_cleaners(&home, &config);
        reporter.progress_init("スキャン", cleaners.len());
        let document = build_scan_json_document(&cleaners, &home);
        reporter.progress_finish();
        Ok(document)
    })
    .await
    .map_err(|e| format!("スキャンが失敗しました: {e}"))?
}

/// Dry-run preview of one target. This command carries ONLY the dry-run
/// path: `execute_clean` receives `dry_run = true` and the seam guarantees
/// no deletion. `approved_confirmations` stays empty on the preview path.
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
        execute_clean(
            &home,
            &config_path,
            &fallback,
            &name,
            sub.as_deref(),
            selected_items,
            apfs_thin_to_core(apfs_thin),
            dry_run,
            approved_confirmations,
            &reporter,
        )
    })
    .await
    .map_err(|e| format_gui_error(&anyhow::anyhow!(e)))?;
    outcome
        .map(|result| to_dto(&result, dry_run))
        .map_err(|e| format_gui_error(&e))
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

fn main() {
    let home = sasurahime::config::resolved_home_dir().expect("cannot determine HOME directory");
    let config_path = home.join(".config/sasurahime/config.toml");
    let startup_config = Config::load_from_path(&config_path).unwrap_or_else(|_| Config::default());
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(GuiState {
            home,
            config_path,
            startup_config,
        })
        .invoke_handler(tauri::generate_handler![
            get_app_version,
            list_targets,
            run_scan,
            preview_target,
            clean_target,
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
        let dto = to_dto(&result, false);
        assert_eq!(dto.name, "uv");
        assert_eq!(dto.bytes_freed, 4096);
        assert!(dto.uses_trash);
        assert!(!dto.dry_run);
        assert!(dto.skipped.is_empty());
    }

    #[test]
    fn to_dto_maps_skipped_entries() {
        let mut result = CleanResult::freed("logs", 0, true);
        result.skipped.push(SkippedEntry {
            path: PathBuf::from("/tmp/a b/log.txt"),
            reason: SkipCause::Reason("使用中".to_string()),
        });
        let dto = to_dto(&result, true);
        assert!(dto.dry_run);
        assert_eq!(dto.skipped.len(), 1);
        assert_eq!(dto.skipped[0].path, "/tmp/a b/log.txt");
        assert_eq!(dto.skipped[0].reason, "使用中");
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
    fn preview_via_the_seam_reports_zero_freed_bytes() {
        // A real registry seam run on a temp home: the target's directories
        // do not exist, and even where they did, `dry_run = true` is the
        // preview contract — bytes_freed must be 0.
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let (_cfg_dir, config_path) = temp_config("");
        let reporter = NullProgressReporter;
        let result = execute_clean(
            tmp.path(),
            &config_path,
            &Config::default(),
            "tree-sitter",
            None,
            None,
            None,
            true,
            Vec::new(),
            &reporter,
        )
        .expect("dry-run must not fail");
        assert_eq!(result.bytes_freed, 0);
    }

    #[test]
    fn preview_of_an_unknown_target_is_an_error() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let (_cfg_dir, config_path) = temp_config("");
        let reporter = NullProgressReporter;
        let err = execute_clean(
            tmp.path(),
            &config_path,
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
}
