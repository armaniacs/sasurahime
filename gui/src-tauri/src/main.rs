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

use sasurahime::cleaner::{CancelClassified, CleanResult, ConfirmationRequirement};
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

/// The seam's `CleanResult`, translated for the frontend. `dryRun` tells the
/// preview/clean cases apart without a second field on the JS side.
/// `confirmations` is the preview path's pending requirements (empty on the
/// clean path — the command-side gate already refused unapproved runs).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CleanResultDto {
    name: String,
    bytes_freed: u64,
    uses_trash: bool,
    dry_run: bool,
    skipped: Vec<SkippedDto>,
    confirmations: Vec<ConfirmationDto>,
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
    sasurahime::web::api::confirmation_requirements(&cleaners, name, sub, selected_items, apfs_thin)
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
    let opts = build_clean_options(config, selected_items, approved_confirmations);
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

/// Maps a seam `CleanResult` onto the IPC DTO. `confirmations` is the
/// preview path's pending requirements (web parity: what the web preview
/// job surfaces); the clean path passes an empty list.
fn to_dto(
    result: &CleanResult,
    dry_run: bool,
    confirmations: Vec<ConfirmationDto>,
) -> CleanResultDto {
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
        confirmations,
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
        // Web parity: the PREVIEW response surfaces the pending
        // confirmation requirements (web stores them on the preview job
        // state); a real clean already passed the command-side gate in
        // `execute_clean`, so its DTO carries no pending list.
        let confirmations = if dry_run {
            required_confirmations(
                &home,
                &config,
                &name,
                sub.as_deref(),
                selected_items.as_deref(),
                thin,
            )
            .iter()
            .map(to_confirmation_dto)
            .collect()
        } else {
            Vec::new()
        };
        Ok((result, confirmations))
    })
    .await
    .map_err(|e| format_gui_error(&anyhow::anyhow!(e)))?;
    outcome
        .map(|(result, confirmations)| to_dto(&result, dry_run, confirmations))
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
        let dto = to_dto(&result, false, Vec::new());
        assert_eq!(dto.name, "uv");
        assert_eq!(dto.bytes_freed, 4096);
        assert!(dto.uses_trash);
        assert!(!dto.dry_run);
        assert!(dto.skipped.is_empty());
        assert!(dto.confirmations.is_empty());
    }

    #[test]
    fn to_dto_maps_skipped_entries() {
        let mut result = CleanResult::freed("logs", 0, true);
        result.skipped.push(SkippedEntry {
            path: PathBuf::from("/tmp/a b/log.txt"),
            reason: SkipCause::Reason("使用中".to_string()),
        });
        let dto = to_dto(&result, true, Vec::new());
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
        let reporter = NullProgressReporter;
        let result = execute_clean(
            tmp.path(),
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
        let dto = to_dto(&CleanResult::freed("uv", 0, true), true, dtos);
        assert_eq!(dto.confirmations.len(), 1);
        assert_eq!(dto.confirmations[0].id, "apfs_snapshot_urgency_4");
        assert!(!dto.confirmations[0].title.is_empty());
        assert!(!dto.confirmations[0].message.is_empty());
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
}
