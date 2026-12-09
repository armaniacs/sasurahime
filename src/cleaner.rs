use crate::progress::ProgressReporter;
use anyhow::Result;
use std::path::PathBuf;

/// Whether a process (family) is currently running: the 3-valued process
/// guard (PBI 2026-12-06-05). `Running` / `Stopped` come from `pgrep -x`;
/// `Unknown` is the fail-closed probe failure (pgrep missing from PATH,
/// spawn error, timeout): every caller treats it like `Running` (skip +
/// warn), never like `Stopped`.
///
/// The multi-name core is [`running_state_for`]; [`running_state`] is its
/// exact-name wrapper. The legacy `is_running` bool in `hint/detector` is
/// NOT this mapping: it returns `false` when the probe fails (fail-open
/// display projection, kept for the bool surfaces that cannot change —
/// `ProcessHint.running`, the library-caches / app-support running
/// gates). Deletion decisions must use [`running_state`] and treat
/// `Unknown` like `Running`, never like `Stopped`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunningState {
    Running,
    Stopped,
    Unknown,
}

impl RunningState {
    /// True only when the probe proved the process absent. Both `Running`
    /// and `Unknown` fail closed (the caller skips + warns).
    pub(crate) fn is_proven_stopped(self) -> bool {
        matches!(self, RunningState::Stopped)
    }
}

/// How one process name proves an agent live (PBI 2026-12-06-05): an exact
/// process-name match (`pgrep -x`: binaries, Helpers, child processes) or a
/// full-command-line substring (`pgrep -f`: servers that exec through an
/// interpreter, npx/uvx-launched agents whose argv carries the package while
/// the process itself is `node`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessName<'a> {
    Exact(&'a str),
    LineContains(&'a str),
}

/// Multi-name probe (PBI 2026-12-06-05): `Running` when ANY name matches a
/// live process (body name, Helper / child-process names, command-line
/// substrings), `Unknown` when nothing matched but at least one probe
/// failed, otherwise `Stopped`. An empty name list is `Stopped` (nothing to
/// look for — the process-name-less entry case).
pub(crate) fn running_state_for(
    names: &[ProcessName],
    runner: &dyn crate::command::CommandRunner,
) -> RunningState {
    let mut unknown = false;
    for name in names {
        let (flag, pattern) = match name {
            ProcessName::Exact(n) => ("-x", *n),
            ProcessName::LineContains(p) => ("-f", *p),
        };
        match runner.run("pgrep", &[flag, pattern]) {
            Ok(output) if output.status.success() => return RunningState::Running,
            // pgrep's contract is 0 = match, 1 = no match. Anything else
            // (exit 2 = usage/internal error, signal death) proves nothing
            // about liveness, so it must not read as "proven absent".
            Ok(output) => {
                if output.status.code() != Some(1) {
                    unknown = true;
                }
            }
            Err(_) => unknown = true,
        }
    }
    if unknown {
        RunningState::Unknown
    } else {
        RunningState::Stopped
    }
}

/// Exact-name multi-name probe: the [`running_state_for`] core with every
/// name an [`ProcessName::Exact`].
pub(crate) fn running_state(
    names: &[&str],
    runner: &dyn crate::command::CommandRunner,
) -> RunningState {
    let exact: Vec<ProcessName> = names.iter().copied().map(ProcessName::Exact).collect();
    running_state_for(&exact, runner)
}

#[derive(Debug, Clone)]
pub enum ScanStatus {
    /// Bytes available to reclaim.
    Pruneable(u64),
    Clean,
    NotFound,
    /// The target is present but could not be measured (permission denied,
    /// external command failed or timed out). Never counts toward totals.
    Unavailable,
    /// The tool is installed but detect cannot measure a byte count without
    /// running it (CLI-delegating cleaners). Displayed as `unknown` and
    /// never counted toward totals.
    Unknown,
}

#[derive(Debug, Clone)]
pub struct ScanResult {
    pub name: &'static str,
    pub status: ScanStatus,
    /// Primary cache directory this cleaner monitors.
    /// Populated when running under --verbose. Otherwise empty.
    pub primary_target: Option<String>,
    /// Why the target could not be measured. `None` on every path that
    /// produces a measurement; `Some` only where detect degrades to
    /// `Unavailable`/`Unknown` for a known cause (command failure, timeout,
    /// untrusted parse). Surfaced to agents by the scan views (C2).
    pub reason: Option<String>,
}

impl ScanResult {
    pub fn new(name: &'static str, status: ScanStatus) -> Self {
        Self {
            name,
            status,
            primary_target: None,
            reason: None,
        }
    }

    /// Sets the primary target path unconditionally.
    /// Callers should gate this behind `crate::context::is_verbose()` as needed.
    pub fn with_target(mut self, target: impl Into<String>) -> Self {
        self.primary_target = Some(target.into());
        self
    }

    /// Attaches the machine-readable cause of an unmeasurable result.
    /// Call only on `Unavailable`/`Unknown` paths with a known cause;
    /// leave `None` everywhere else so reason-carrying rows stay meaningful.
    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

#[cfg(test)]
impl ScanResult {
    /// Returns the pruneable byte count, or 0 if not Pruneable.
    pub fn bytes_for_test(&self) -> u64 {
        match &self.status {
            ScanStatus::Pruneable(b) => *b,
            _ => 0,
        }
    }
}

#[derive(Debug)]
pub struct SkippedEntry {
    pub path: PathBuf,
    /// Why the entry was skipped: a typed deletion failure (the seam's
    /// classification) or a prose reason (a blocked app, a vanished path).
    pub reason: SkipCause,
}

/// Why an entry was skipped. The deletion arm carries the seam's typed
/// [`DeleteError`] so the skip/fatal classification is matched on by variant,
/// never by message text: rewording an error message cannot flip a skip into
/// a fatal failure (PBI 59).
#[derive(Debug)]
pub enum SkipCause {
    /// The seam classified the deletion failure as skippable (a refused
    /// trash move, a permission denial, a busy target).
    Delete(DeleteError),
    /// A prose reason: a blocked app, a vanished path, a config mismatch.
    Reason(String),
    /// A dry run's prediction that the real run would skip the entry. Nothing
    /// was attempted, so it never counts as a failure.
    Planned(String),
}

impl SkipCause {
    pub fn is_planned(&self) -> bool {
        matches!(self, SkipCause::Planned(_))
    }
}

impl SkippedEntry {
    /// Restates a skip predicted by a dry run as [`SkipCause::Planned`].
    pub fn into_planned(self) -> Self {
        Self {
            reason: SkipCause::Planned(self.reason.to_string()),
            path: self.path,
        }
    }
}

impl std::fmt::Display for SkipCause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SkipCause::Delete(err) => write!(f, "{err}"),
            SkipCause::Reason(reason) | SkipCause::Planned(reason) => write!(f, "{reason}"),
        }
    }
}

/// A deletion failure, classified by cause instead of by message text (PBI
/// 59): a refusal is [`DeleteError::is_skippable`] by variant, so rewording
/// the Display text can never flip a skip into a fatal error.
#[derive(Debug)]
pub enum DeleteError {
    /// The trash backend (trashItemAtURL / Finder) refused to move the entry.
    TrashRefused(String),
    /// The filesystem denied the removal (EPERM / EACCES).
    PermissionDenied(std::io::Error),
    /// The target was busy or otherwise unremovable-but-expected: the
    /// errnos EAGAIN, EBUSY, and EEXIST, matched at kind level as
    /// `WouldBlock`, `ResourceBusy`, and `AlreadyExists` respectively by
    /// [`classify_io_error`].
    Busy(std::io::Error),
    /// Any other deletion failure: fatal, not classified.
    Io(std::io::Error),
}

impl DeleteError {
    /// True when the clean run should continue past this failure (the entry
    /// was NOT deleted): a refused trash move, a permission denial, or a
    /// busy target. Everything else is fatal.
    pub fn is_skippable(&self) -> bool {
        match self {
            DeleteError::TrashRefused(_)
            | DeleteError::PermissionDenied(_)
            | DeleteError::Busy(_) => true,
            DeleteError::Io(_) => false,
        }
    }
}

impl std::fmt::Display for DeleteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DeleteError::TrashRefused(msg) => write!(f, "trash failed: {msg}"),
            DeleteError::PermissionDenied(e) | DeleteError::Busy(e) | DeleteError::Io(e) => {
                write!(f, "{e}")
            }
        }
    }
}

impl std::error::Error for DeleteError {}

/// Classifies a filesystem error by kind: a permission denial is a skip, a
/// busy target is a skip, everything else is fatal.
///
/// The errno-to-kind mapping follows the Rust toolchain, not macOS:
/// EAGAIN becomes `ErrorKind::WouldBlock` and EBUSY becomes
/// `ErrorKind::ResourceBusy`, although older std releases mapped EBUSY to
/// `WouldBlock` — matching both kinds keeps the behavior safe either way.
/// EEXIST becomes `ErrorKind::AlreadyExists`, grouped with the busy skips
/// because on the delete path EEXIST is expected rather than fatal: a
/// racing clean may have already removed (or recreated) the candidate, so
/// skipping it loses nothing.
pub fn classify_io_error(e: std::io::Error) -> DeleteError {
    match e.kind() {
        std::io::ErrorKind::PermissionDenied => DeleteError::PermissionDenied(e),
        std::io::ErrorKind::WouldBlock
        | std::io::ErrorKind::ResourceBusy
        | std::io::ErrorKind::AlreadyExists => DeleteError::Busy(e),
        _ => DeleteError::Io(e),
    }
}

/// Whether a real run removed anything. Freed bytes cannot answer this: an
/// empty entry frees 0 bytes, and a free-space delta can read 0 after a
/// successful deletion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Removal {
    Nothing,
    Something,
    /// A delegated tool that does not report what it removed.
    Unknown,
}

impl Removal {
    /// For a deletion path that counts its own successes.
    pub fn counted(removed_any: bool) -> Self {
        if removed_any {
            Self::Something
        } else {
            Self::Nothing
        }
    }

    /// For a path with no success count: freed bytes or a Trash move prove a
    /// removal, and their absence proves nothing.
    pub fn from_evidence(bytes_freed: u64, uses_trash: bool) -> Self {
        if bytes_freed > 0 || uses_trash {
            Self::Something
        } else {
            Self::Unknown
        }
    }

    pub fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Something, _) | (_, Self::Something) => Self::Something,
            (Self::Unknown, _) | (_, Self::Unknown) => Self::Unknown,
            _ => Self::Nothing,
        }
    }
}

#[derive(Debug)]
pub struct CleanResult {
    /// Cleaner name — pub field for downstream inspection.
    pub name: &'static str,
    pub bytes_freed: u64,
    /// Whether the operation used macOS Trash (vs permanent deletion).
    pub uses_trash: bool,
    pub removal: Removal,
    pub skipped: Vec<SkippedEntry>,
}

impl CleanResult {
    pub fn exit_code(&self) -> i32 {
        let failed = self.skipped.iter().any(|s| !s.reason.is_planned());
        if self.bytes_freed == 0 && failed {
            1
        } else {
            0
        }
    }

    /// A result reporting `bytes_freed` freed with the seam-resolved trash
    /// truth. Prefer this over hand-rolled struct literals so the
    /// `uses_trash` decision has one owner per call site.
    pub fn freed(name: &'static str, bytes_freed: u64, uses_trash: bool) -> Self {
        Self {
            name,
            bytes_freed,
            uses_trash,
            removal: Removal::from_evidence(bytes_freed, uses_trash),
            skipped: Vec::new(),
        }
    }

    /// A result for "nothing happened": a tool that is not installed, a
    /// no-op target. Zero freed, nothing deleted.
    pub fn empty(name: &'static str) -> Self {
        Self {
            name,
            bytes_freed: 0,
            uses_trash: false,
            removal: Removal::Nothing,
            skipped: Vec::new(),
        }
    }

    /// A result for a run the user cancelled before any cleaner reported.
    /// Deliberately nameless: nothing ran to completion, so there is no
    /// cleaner to name — the target the user saw (`Cleaning <label>...`)
    /// lives in the caller's label, not in any cleaner's result, and
    /// fabricating one would blur `name` from "the cleaner that produced
    /// this result" into "the thing that was attempted".
    pub fn cancelled() -> Self {
        Self {
            name: "",
            bytes_freed: 0,
            uses_trash: false,
            removal: Removal::Unknown,
            skipped: Vec::new(),
        }
    }
}

/// Options for fine-grained control over clean operations.
/// The default (`all: false`) preserves existing behavior.
#[derive(Debug, Clone, Default)]
pub struct CleanOptions {
    pub all: bool,
    /// Include Moderate/Risky/Manual targets in a `clean --all` run. Without
    /// this, only `Safe` (auto-clean-allowed) targets are cleaned.
    pub include_manual: bool,
    /// Global age filter (days): only entries older than this are cleaned.
    /// Combines with a cleaner's own filter (the stricter wins).
    pub older_than_days: Option<u32>,
    /// Global size filter (MB): only dirs of at least this size are cleaned.
    pub larger_than_mb: Option<u64>,
    /// Deletion mode carried as an argument, resolved once per run in
    /// `main` (`--permanent` / config.trash_mode = false pins `Permanent`)
    /// and pinned from there on, so `uses_trash` and the actual deletion
    /// can never disagree. Defaults to [`crate::trash::TrashMode::Trash`],
    /// matching the historical default.
    pub trash_mode: crate::trash::TrashMode,
    /// Explicit item IDs pre-selected in the Web UI (`None` on CLI/TUI paths).
    /// `Some(ids)` selects only enumerated items matching `ids`; `Some(vec![])`
    /// cleans nothing.
    pub selected_items: Option<Vec<String>>,
    /// Warning confirmation IDs explicitly checked by the user in the Web UI.
    /// Empty on all CLI/unattended runs so existing non-TTY guards remain active.
    pub approved_confirmations: Vec<String>,
}

/// An individually selectable sub-item exposed by an interactive/sub-selectable
/// cleaner for the Web UI (`GET /api/targets/:name/items`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SelectableItem {
    pub id: String,
    pub label: String,
    pub detail: Option<String>,
    pub size_bytes: Option<u64>,
    pub default_selected: bool,
    pub running: bool,
    pub warning: Option<String>,
}

/// A confirmation prompt that must be explicitly checked in the Web UI before
/// executing a destructive or running-app-disrupting clean.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ConfirmationRequirement {
    pub id: String,
    pub target: String,
    pub title: String,
    pub message: String,
}

#[derive(Debug)]
pub struct CleanCancelled;

impl std::fmt::Display for CleanCancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "cleaning cancelled by user")
    }
}

impl std::error::Error for CleanCancelled {}

/// Classification of an error as a user cancel: the ONE predicate
/// definition. Classifiers — the emission seam (`emit_result_status` in
/// progress.rs) and the run-level decisions in main.rs and batch.rs — ask
/// this trait instead of each spelling its own downcast, so "what counts as
/// a user cancel" is decided in one place: the single `downcast_ref` in the
/// impl below, beside [`CleanCancelled`].
pub trait CancelClassified {
    fn is_user_cancelled(&self) -> bool;
}

impl CancelClassified for anyhow::Error {
    fn is_user_cancelled(&self) -> bool {
        self.downcast_ref::<CleanCancelled>().is_some()
    }
}

/// The in-process clean seam (PBI-50): the binary wires this callback to the
/// same dispatch the `clean <target>` CLI uses —
/// `(target name, optional sub-target, dry_run, reporter) -> CleanResult`.
/// It must return the REAL CleanResult (never a fabricated zero) so the
/// caller's `Total freed` reflects actual bytes. `sub = None` is a
/// whole-target clean; `Some(sub)` is the sub-target dispatch (xcode only).
pub type CleanByName<'a> =
    dyn Fn(&str, Option<&str>, bool, &dyn ProgressReporter) -> Result<CleanResult> + 'a;

/// Which `[cleaner.<name>]` filters a cleaner actually honours. Command-based
/// cleaners never look at them; a cleaner's `per_cleaner_filters()` override
/// is the one owner of this fact and `main`'s ineffective-setting warning
/// reads it verbatim. (`library-logs` merges the global `CleanOptions::
/// older_than_days` into its own recency heuristic — an orthogonal mechanism
/// that never comes from a `[cleaner.<name>]` section.)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PerCleanerFilters {
    None,
    OlderThanDays,
    Both,
}

/// Risk classification of a clean target. One classification decides
/// `--yes` behavior, TUI initial selection and the scan display.
///
/// The default is `Moderate` so a new target can never silently become
/// safe to clean unattended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Risk {
    /// Regenerable developer caches: safe to clean unattended.
    Safe,
    /// Large or partially user-visible data: requires explicit selection.
    Moderate,
    /// Destructive or irreversible operations.
    Risky,
    /// User data: cleaned only when explicitly selected.
    Manual,
}

impl Risk {
    /// Label used by the scan table, `scan --json` and the TUI.
    pub fn label(self) -> &'static str {
        match self {
            Risk::Safe => "Safe",
            Risk::Moderate => "Moderate",
            Risk::Risky => "Risky",
            Risk::Manual => "Manual",
        }
    }
}

/// The sub's owned-path annotation (PBI 101): the base dir plus the
/// `'static` path suffixes (relative to it) that a sub-target owns. One
/// alias for the `hint::BaseDir` coupling, so every carrier — this trait
/// method and the TUI's `SelectionEntry` — shares one type instead of a
/// string spelling of the directory (PBI 59: by value, not by string
/// re-match).
///
/// WHY the coupling is left as-is (the recorded decision point): when a
/// second cleaner family wants the annotation, the choice is between
/// reusing `hint::BaseDir` (a misfit for a non-Library base, or a new
/// variant — and a variant is a core change since the enum is welded to the
/// compile-time hint table) and forking a cleaner-owned type. Promoting
/// `BaseDir` itself into core is rejected by default: it belongs to hint's
/// proactive suggestions while cleaners are scan-driven, and the promotion
/// would blur that role split.
pub type OwnedPaths = (crate::hint::BaseDir, &'static [&'static str]);

/// Consumer groups of the methods below — a new method states its group in
/// its doc, so the trait stays classified as it grows: `core` (name /
/// detect / clean / is_available, every run path); `unattended selection`
/// (risk / auto_clean_allowed / interactive_gated / quits_running_apps, the
/// run/skip predicates read by unattended select, the ManualOnly wrap and
/// the --yes gate notice); `scan & warnings` (advisory /
/// per_cleaner_filters, scanner notes and startup warnings); `TUI
/// selection` (sub_targets / sub_owned_paths, the interactive mapping).
pub trait Cleaner: Send + Sync {
    fn name(&self) -> &'static str;
    /// Read-only. Never deletes anything.
    fn detect(&self) -> ScanResult;
    /// Performs cleanup. When `dry_run` is true, must not delete anything.
    ///
    /// `opts` carries the run's resolved options (filters and the trash
    /// mode): there is exactly one clean method per cleaner, and every impl
    /// must honour what `opts` says instead of falling back to a default
    /// that ignores it (the merged `clean`/`clean_with_opts` contract).
    fn clean(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        opts: &CleanOptions,
    ) -> Result<CleanResult>;
    /// Whether this cleaner is available (tool installed, config exists, etc.).
    /// Defaults to true; override to skip unavailable cleaners during scan.
    fn is_available(&self) -> bool {
        true
    }

    /// Risk classification of this target. Defaults to `Moderate`: unclassified
    /// targets are never cleaned unattended.
    fn risk(&self) -> Risk {
        Risk::Moderate
    }

    /// Whether `--yes` (run_auto) may clean this target. Derived from
    /// `risk()`: only `Risk::Safe` targets run unattended.
    fn auto_clean_allowed(&self) -> bool {
        self.risk() == Risk::Safe
    }

    /// Whether this cleaner's default-options clean path (what `--yes` runs:
    /// the batch with `CleanOptions::default`) gates on an interactive
    /// prompt (a multi_select that the port resolves to the NonInteractive
    /// adapter on a non-TTY stdin, PBI 75) and therefore skips on a non-TTY
    /// stdin even when `auto_clean_allowed()` selects it. Defaults to false;
    /// the cleaners that gate on that exact path override it so run_auto can
    /// name them in its skipped-targets notice (PBI 60).
    fn interactive_gated(&self) -> bool {
        false
    }

    /// Whether this cleaner's clean path interferes with the user's live
    /// desktop environment: it may quit and relaunch GUI apps the user is
    /// working in (osascript `quit app ...` then `open -a`), TTY or not.
    /// Quit-based cleaners are excluded from the registry-driven unattended
    /// runs (`auto`, `clean all`) even when the arm's opt-in
    /// (`[policy] include_manual`, `--include-manual`) would otherwise unlock
    /// them (PBI 87): the opt-in is written into config ahead of the run, so
    /// it cannot speak for an unattended run's desktop. Defaults to false;
    /// the cleaner whose clean path quits running apps overrides it.
    /// `--yes` does not consult this predicate — it is scan-driven and
    /// already excludes non-Safe targets.
    fn quits_running_apps(&self) -> bool {
        false
    }

    /// Read-only note shown under the scan table. Must not run external commands.
    fn advisory(&self) -> Option<String> {
        None
    }

    /// Which per-cleaner filters this cleaner honours, for startup warnings
    /// about `[cleaner.<name>]` settings that would otherwise be ignored.
    fn per_cleaner_filters(&self) -> PerCleanerFilters {
        PerCleanerFilters::None
    }

    /// Returns sub-targets with display names and sizes (for TUI/CLI).
    fn sub_targets(&self) -> Vec<(&'static str, u64)> {
        vec![]
    }

    /// Per sub-target, the owned-path annotation (PBI 101): `(display_name,
    /// OwnedPaths)` for the paths this cleaner's sub would delete, resolved
    /// statically from the vetted table — no scan, no measurement. Default
    /// empty: only the hints cleaner owns paths a sibling row may also
    /// count. The annotation rides with the selection mapping (PBI 59's
    /// "the size rides in the mapping", extended to paths), so the TUI sum
    /// re-binds the carried annotation and never re-looks-up a display name
    /// string. Unlike [`Cleaner::sub_targets`] this never extends the sub
    /// CLI's return shape — the annotation is the TUI's concern only.
    fn sub_owned_paths(&self) -> Vec<(&'static str, OwnedPaths)> {
        vec![]
    }

    /// Whether this cleaner supports per-item sub-selection in the Web UI.
    fn supports_item_selection(&self) -> bool {
        false
    }

    /// Enumerates selectable sub-items for this cleaner (read-only).
    fn selectable_items(&self) -> Result<Vec<SelectableItem>> {
        Ok(vec![])
    }

    /// Confirmation requirements needed before cleaning in the Web UI.
    fn web_confirmations(
        &self,
        _selected_items: Option<&[String]>,
        _sub: Option<&str>,
    ) -> Vec<ConfirmationRequirement> {
        vec![]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_result_new_has_no_primary_target() {
        let r = ScanResult::new("test", ScanStatus::Clean);
        assert_eq!(r.name, "test");
        assert!(matches!(r.status, ScanStatus::Clean));
        assert!(r.primary_target.is_none());
    }

    #[test]
    fn scan_result_with_target_sets_primary() {
        let r = ScanResult::new("test", ScanStatus::Clean).with_target("/some/path");
        assert_eq!(r.primary_target.as_deref(), Some("/some/path"));
    }

    #[test]
    fn scan_result_new_has_no_reason() {
        let r = ScanResult::new("test", ScanStatus::Unavailable);
        assert!(r.reason.is_none());
    }

    #[test]
    fn scan_result_with_reason_sets_reason() {
        let r = ScanResult::new("test", ScanStatus::Unavailable)
            .with_reason("mise command failed or timed out");
        assert_eq!(
            r.reason.as_deref(),
            Some("mise command failed or timed out")
        );
    }

    // ── Risk ──

    struct StubCleaner {
        risk: Option<Risk>,
    }
    impl Cleaner for StubCleaner {
        fn name(&self) -> &'static str {
            "stub"
        }
        fn detect(&self) -> ScanResult {
            ScanResult::new("stub", ScanStatus::NotFound)
        }
        fn clean(
            &self,
            _: bool,
            _: &dyn ProgressReporter,
            _: &CleanOptions,
        ) -> Result<CleanResult> {
            unimplemented!()
        }
        fn risk(&self) -> Risk {
            self.risk.unwrap_or(Risk::Moderate)
        }
    }

    #[test]
    fn risk_defaults_to_moderate() {
        let c = StubCleaner { risk: None };
        assert_eq!(
            c.risk(),
            Risk::Moderate,
            "unclassified targets are Moderate"
        );
        assert!(!c.auto_clean_allowed(), "Moderate never runs unattended");
    }

    #[test]
    fn risk_orders_safe_before_manual() {
        assert!(Risk::Safe < Risk::Moderate);
        assert!(Risk::Moderate < Risk::Risky);
        assert!(Risk::Risky < Risk::Manual);
    }

    #[test]
    fn risk_labels_match_display_vocabulary() {
        assert_eq!(Risk::Safe.label(), "Safe");
        assert_eq!(Risk::Moderate.label(), "Moderate");
        assert_eq!(Risk::Risky.label(), "Risky");
        assert_eq!(Risk::Manual.label(), "Manual");
    }

    #[test]
    fn auto_clean_allowed_derives_from_safe_risk() {
        for (risk, allowed) in [
            (Risk::Safe, true),
            (Risk::Moderate, false),
            (Risk::Risky, false),
            (Risk::Manual, false),
        ] {
            let c = StubCleaner { risk: Some(risk) };
            assert_eq!(c.auto_clean_allowed(), allowed, "risk {risk:?}");
        }
    }

    #[test]
    fn quits_running_apps_defaults_to_false() {
        // PBI 87: the additive predicate is opt-in per cleaner — no impl
        // quits the user's running apps unless it overrides the default, so
        // every unclassified cleaner keeps its current unattended
        // classification.
        for risk in [Risk::Safe, Risk::Moderate, Risk::Risky, Risk::Manual] {
            let c = StubCleaner { risk: Some(risk) };
            assert!(
                !c.quits_running_apps(),
                "the default must not report quitting apps (risk {risk:?})"
            );
        }
    }

    #[test]
    fn delete_error_trash_refused_is_skippable() {
        let e = DeleteError::TrashRefused("could not move to trash".to_string());
        assert!(e.is_skippable());
    }

    #[test]
    fn delete_error_permission_denied_is_skippable() {
        let e = DeleteError::PermissionDenied(std::io::Error::from(
            std::io::ErrorKind::PermissionDenied,
        ));
        assert!(e.is_skippable());
    }

    #[test]
    fn delete_error_busy_is_skippable() {
        let e = DeleteError::Busy(std::io::Error::from(std::io::ErrorKind::WouldBlock));
        assert!(e.is_skippable());
    }

    #[test]
    fn delete_error_io_is_not_skippable() {
        let e = DeleteError::Io(std::io::Error::from(std::io::ErrorKind::NotFound));
        assert!(!e.is_skippable(), "an unclassified io error is fatal");
    }

    #[test]
    fn delete_error_rewording_does_not_flip_the_classification() {
        // PBI 59 acceptance: rewording the Display text changes nothing. Two
        // TrashRefused errors with completely different messages classify
        // the same.
        let a = DeleteError::TrashRefused("trash failed: could not move to trash".to_string());
        let b = DeleteError::TrashRefused("totally different wording entirely".to_string());
        assert_eq!(a.is_skippable(), b.is_skippable());
    }

    #[test]
    fn classify_io_error_maps_the_kinds() {
        // The one io-kind mapping (PBI 62): the four skippable kinds the
        // removed `is_skippable_error` duplicated live only here — a
        // permission denial is a permission skip, a busy target is a busy
        // skip (EAGAIN maps to WouldBlock and EBUSY to ResourceBusy; older
        // std releases mapped EBUSY to WouldBlock, so both kinds are
        // matched, and EEXIST maps to AlreadyExists), and everything else
        // is fatal.
        for kind in [
            std::io::ErrorKind::PermissionDenied,
            std::io::ErrorKind::WouldBlock,
            std::io::ErrorKind::ResourceBusy,
            std::io::ErrorKind::AlreadyExists,
        ] {
            let e = classify_io_error(std::io::Error::from(kind));
            assert!(e.is_skippable(), "{kind:?} must stay skippable");
        }
        for kind in [
            std::io::ErrorKind::NotFound,
            std::io::ErrorKind::ConnectionRefused,
        ] {
            let e = classify_io_error(std::io::Error::from(kind));
            assert!(!e.is_skippable(), "{kind:?} must stay fatal");
        }
    }

    #[test]
    fn classify_io_error_matches_the_kind_never_the_message_text() {
        // PBI 59/62: classification is by io ErrorKind, never by message
        // text, so a misleading message cannot flip a fatal kind into a
        // skip (the old prose test's subject, made typed).
        let misleading = std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "Permission denied: /some/path",
        );
        let e = classify_io_error(misleading);
        assert!(
            matches!(e, DeleteError::Io(_)),
            "a non-skippable kind stays fatal regardless of message text: {e}"
        );
        assert!(!e.is_skippable());
    }

    #[test]
    fn cleaner_item_selection_and_confirmations_default_empty() {
        let c = StubCleaner { risk: None };
        assert!(!c.supports_item_selection());
        assert!(c.selectable_items().unwrap().is_empty());
        assert!(c.web_confirmations(None, None).is_empty());
        let opts = CleanOptions::default();
        assert!(opts.selected_items.is_none());
        assert!(opts.approved_confirmations.is_empty());
    }

    #[test]
    fn selectable_item_and_confirmation_serialize() {
        let item = SelectableItem {
            id: "foo".into(),
            label: "Foo".into(),
            detail: Some("bar".into()),
            size_bytes: Some(123),
            default_selected: true,
            running: false,
            warning: Some("warn".into()),
        };
        let item_json = serde_json::to_value(&item).unwrap();
        assert_eq!(item_json["id"], "foo");
        assert_eq!(item_json["size_bytes"], 123);

        let req = ConfirmationRequirement {
            id: "req".into(),
            target: "t".into(),
            title: "T".into(),
            message: "M".into(),
        };
        let req_json = serde_json::to_value(&req).unwrap();
        assert_eq!(req_json["id"], "req");
        assert_eq!(req_json["target"], "t");
    }

    #[test]
    fn exit_code_ignores_planned_and_requires_failed_skip_with_zero_bytes() {
        use crate::cleaner::{CleanResult, Removal, SkipCause, SkippedEntry};
        let planned = CleanResult {
            name: "t",
            bytes_freed: 0,
            uses_trash: false,
            removal: Removal::Nothing,
            skipped: vec![SkippedEntry {
                path: std::path::PathBuf::from("p"),
                reason: SkipCause::Planned("predicted skip".to_string()),
            }],
        };
        assert_eq!(planned.exit_code(), 0, "Planned must not fail");
    }
}

#[cfg(test)]
mod removal_tests {
    use super::Removal::{self, Nothing, Something, Unknown};

    #[test]
    fn merge_keeps_the_strongest_knowledge() {
        assert_eq!(Nothing.merge(Nothing), Nothing);
        assert_eq!(Nothing.merge(Unknown), Unknown);
        assert_eq!(Unknown.merge(Something), Something);
        assert_eq!(Something.merge(Nothing), Something);
    }

    #[test]
    fn missing_evidence_is_unknown_not_nothing() {
        assert_eq!(Removal::from_evidence(0, false), Unknown);
        assert_eq!(Removal::from_evidence(0, true), Something);
        assert_eq!(Removal::from_evidence(1, false), Something);
    }
}
