//! `varfolders-clone` cleaner (PBI 2026-12-06-02): Chrome
//! `code_sign_clone.*` APFS-clone remnants under `/private/var/folders`.
//!
//! One deletable unit is one `code_sign_clone.<suffix>` FILE inside a
//! directory named exactly `com.google.Chrome.code_sign_clone`. The
//! allowlist is deliberately narrow (parent dir name + file-name prefix,
//! [`is_clone_remnant`]): the parent per-user tempdir (`X`), its sibling
//! (`T`), the clone container dir itself and every non-matching sibling
//! are never candidates — never deleted, never even sized.
//!
//! The Chrome gate is fail-closed ([`crate::cleaner::running_state`]:
//! `Running` and `Unknown` — pgrep missing / spawn failure / timeout — both
//! skip with a reason and delete nothing).
//!
//! Freed honesty (the PBI's core): APFS clones share blocks, so the logical
//! du-sum and the physical free-space delta diverge (field data: 22 GB
//! logical vs 0.7 GiB physical). `bytes_freed` therefore carries the
//! PHYSICAL df-delta (the apfs-snapshot precedent — a free-space delta
//! attributable only when at least one deletion succeeded, else 0, with a
//! missing reading failing closed to 0), and the run prints the TWO axes
//! plus the purgeable-delay note ([`two_axis_line`], [`PURGEABLE_NOTE`).
//! Presenting the du-sum as recovered bytes is the C2 confusion this PBI
//! removes: it never reaches `bytes_freed`.
//!
//! Testability: the base dir is constructor-injected (production:
//! `/private/var/folders`, overridable via `SASURAHIME_VAR_FOLDERS` through
//! [`crate::safety::resolve_env_dir`] so an unsafe override warns and falls
//! back). The free-space probe is injectable in tests; the df comparison
//! itself is E2E/manual-table territory (C9), not a unit assert.

use crate::cleaner::{
    running_state, CleanOptions, CleanResult, Cleaner, Removal, ScanResult, ScanStatus, SkipCause,
    SkippedEntry,
};
use crate::command::CommandRunner;
use crate::format::{dir_size, format_bytes};
use crate::progress::ProgressReporter;
use crate::trash::TrashMode;
use anyhow::Result;
use std::path::PathBuf;

pub const NAME: &str = "varfolders-clone";

/// The ONLY directory whose children may be candidates: the Chrome
/// code-sign clone container. Matched by exact dir name, never by path.
const CLONE_DIR_NAME: &str = "com.google.Chrome.code_sign_clone";

/// The ONLY file-name shape that may be deleted: `code_sign_clone.` plus a
/// non-empty suffix (`code_sign_clone.0` … `code_sign_clone.14` in the
/// field). The bare `code_sign_clone` and the empty suffix are rejected.
const CLONE_FILE_PREFIX: &str = "code_sign_clone.";

/// The process name holding the remnants: `pgrep -x` exact match.
const CHROME_PROCESS: &str = "Google Chrome";

/// Env override for the scan base (tests/E2E point it at a tempdir fake).
/// Resolved through the safety resolver: an unsafe value warns and falls
/// back to the default instead of becoming a delete target.
const BASE_ENV_VAR: &str = "SASURAHIME_VAR_FOLDERS";

/// Production scan base: the macOS per-user tempdir root. The clone
/// containers live a few levels below (`<l1>/<l2>/<tmp>/…`).
fn default_base() -> PathBuf {
    PathBuf::from("/private/var/folders")
}

/// The purgeable-delay note printed with every real clean: APFS reports
/// freed clone blocks lazily, so the physical delta may read low right
/// after the deletion.
pub const PURGEABLE_NOTE: &str = "note: APFS purgeable領域の反映には遅延があります。実回収はしばらくしてから df で再確認してください (purgeable space is reclaimed lazily; re-check with `df` after a while)";

/// Allowlist predicate: BOTH the container dir name AND the file-name shape
/// must match. The parent `X`/`T` dirs, the container dir itself and every
/// sibling file fail the first or the second conjunct and are refused.
pub(crate) fn is_clone_remnant(dir_name: &str, file_name: &str) -> bool {
    dir_name == CLONE_DIR_NAME
        && file_name.len() > CLONE_FILE_PREFIX.len()
        && file_name.starts_with(CLONE_FILE_PREFIX)
}

/// The honest two-axis line: the logical du-sum and the physical df-delta,
/// side by side, with the clone-sharing divergence named. Both axes use the
/// binary [`format_bytes`] vocabulary (`du`-style), never tmutil's decimal.
pub(crate) fn two_axis_line(logical: u64, physical: u64) -> String {
    format!(
        "Logical freed: {} / Physical df delta: {} (APFS clone共有のため乖離あり)",
        format_bytes(logical),
        format_bytes(physical)
    )
}

/// Computes the physical recovery as the free-space increase between two
/// readings. A missing reading makes the delta unattributable, so it is 0:
/// a missing before-reading would otherwise report the entire free space
/// as freed (the apfs-snapshot contract, kept local to this cleaner per
/// this PBI's scope fence — no shared-helper refactor).
pub(crate) fn free_space_delta(before: Option<u64>, after: Option<u64>) -> u64 {
    match (before, after) {
        (Some(b), Some(a)) => a.saturating_sub(b),
        _ => 0,
    }
}

/// The default free-space probe (C5 note: measured at `/`, the same anchor
/// the apfs-snapshot cleaner uses; the Data-volume nuance stays a comment,
/// not a second probe).
fn root_free_space() -> Option<u64> {
    fs2::available_space("/").ok()
}

pub struct VarfoldersCloneCleaner {
    base: PathBuf,
    runner: Box<dyn CommandRunner>,
    free_space: Box<dyn Fn() -> Option<u64> + Send + Sync>,
}

impl VarfoldersCloneCleaner {
    pub fn new(base: PathBuf, runner: Box<dyn CommandRunner>) -> Self {
        Self {
            base,
            runner,
            free_space: Box::new(root_free_space),
        }
    }

    /// Production constructor: the base resolves from `SASURAHIME_VAR_FOLDERS`
    /// (tempdir fakes in tests/E2E) with the `/private/var/folders` default.
    /// The env read happens here, at construction — detect/clean never
    /// re-read the process environment (the constructor-resolution shape).
    pub fn from_env(runner: Box<dyn CommandRunner>) -> Self {
        let base = crate::safety::resolve_env_dir(BASE_ENV_VAR, "", default_base(), NAME);
        Self::new(base, runner)
    }

    #[cfg(test)]
    fn with_free_space(mut self, f: impl Fn() -> Option<u64> + Send + Sync + 'static) -> Self {
        self.free_space = Box::new(f);
        self
    }

    /// Discovers deletable clone files: every `is_clone_remnant` file under
    /// every exactly-named container dir below the base (walk capped at
    /// depth 6: `base/<l1>/<l2>/<tmp>/<container>/<file>` is depth 5).
    /// Returns the `(path, logical size)` plan plus prose skip reasons for
    /// symlinked containers / unexpected subdirectories (fail-closed: only
    /// regular files whose names match are ever candidates; the parents are
    /// never listed).
    fn discover(&self) -> (Vec<(PathBuf, u64)>, Vec<String>) {
        let mut items = Vec::new();
        let mut skips = Vec::new();
        // Phase 1: collect the container dirs via the shared walker seam
        // (exact name match only; same no-follow policy as the old
        // hand-rolled walk — a symlinked container is yielded as a
        // symlink entry and collected so phase 2 can refuse it
        // explicitly).
        let mut containers: Vec<PathBuf> = crate::walker::walk_entries(&self.base, Some(6))
            .into_iter()
            .filter(|e| e.file_name().to_string_lossy() == CLONE_DIR_NAME)
            .map(|e| e.path().to_path_buf())
            .collect();
        containers.sort();
        // Phase 2: allowlist the children of each container. The container
        // dir itself is never a candidate; an unreadable container lists
        // nothing (scan-robustness: ignored, like the other walkers).
        for container in containers {
            let meta = std::fs::symlink_metadata(&container);
            if meta
                .as_ref()
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(true)
            {
                skips.push(format!(
                    "{} is a symlink or cannot be inspected — skipping",
                    container.display()
                ));
                continue;
            }
            if !meta.map(|m| m.is_dir()).unwrap_or(false) {
                skips.push(format!(
                    "{} is not a directory — skipping (allowlist)",
                    container.display()
                ));
                continue;
            }
            let Ok(listing) = std::fs::read_dir(&container) else {
                continue;
            };
            let mut names: Vec<_> = listing.filter_map(|e| e.ok()).collect();
            names.sort_by_key(|e| e.path());
            for entry in names {
                let path = entry.path();
                let is_link = std::fs::symlink_metadata(&path)
                    .map(|m| m.file_type().is_symlink())
                    .unwrap_or(true);
                if is_link {
                    skips.push(format!(
                        "{} is a symlink or cannot be inspected — skipping",
                        path.display()
                    ));
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                if entry.file_type().map(|t| t.is_file()).unwrap_or(false)
                    && is_clone_remnant(CLONE_DIR_NAME, &name)
                {
                    items.push((path.clone(), dir_size(&path)));
                    continue;
                }
                // A non-matching child (a sibling file, an unexpected subdir):
                // fail closed — reported, never descended into, never deleted.
                skips.push(format!(
                    "{} is not a code_sign_clone.* file — skipping (allowlist)",
                    path.display()
                ));
            }
        }
        (items, skips)
    }

    /// The Chrome fail-closed gate: `None` when Chrome is proven stopped,
    /// otherwise the skip reason (`Running` and `Unknown` both hold every
    /// file — an unconfirmable Chrome is a live Chrome).
    fn chrome_hold(&self) -> Option<String> {
        match running_state(&[CHROME_PROCESS], self.runner.as_ref()) {
            crate::cleaner::RunningState::Stopped => None,
            crate::cleaner::RunningState::Running => Some(format!(
                "{CHROME_PROCESS} is running — skipping (its code_sign_clone files may be in use)"
            )),
            crate::cleaner::RunningState::Unknown => Some(format!(
                "{CHROME_PROCESS} state is Unknown (pgrep failed) — skipping fail-closed"
            )),
        }
    }
}

impl Cleaner for VarfoldersCloneCleaner {
    fn name(&self) -> &'static str {
        NAME
    }

    /// Manual: the remnants belong to a live desktop app, and a
    /// Chrome-gated deletion must never run unattended (not even with the
    /// include-manual opt-in).
    fn risk(&self) -> crate::cleaner::Risk {
        crate::cleaner::Risk::Manual
    }

    fn detect(&self) -> ScanResult {
        // Read-only: the Chrome gate lives on the clean path only, so scan
        // measures honestly even while Chrome runs.
        let (items, _) = self.discover();
        if items.is_empty() {
            // No container at all vs containers with no matching files are
            // both "nothing to reclaim" — but only a missing base is
            // NotFound; an empty walk is Clean. The base check keeps the
            // distinction cheap: one metadata call, no walk change.
            if !self.base.exists() {
                return ScanResult::new(NAME, ScanStatus::NotFound);
            }
            // A present-but-empty base (or present containers with no
            // matching files) is Clean, not Unknown: the walk succeeded and
            // measured zero.
            return ScanResult::new(NAME, ScanStatus::Clean);
        }
        let total: u64 = items.iter().map(|(_, size)| *size).sum();
        let mut r = ScanResult::new(
            NAME,
            if total > 0 {
                ScanStatus::Pruneable(total)
            } else {
                ScanStatus::Clean
            },
        );
        if crate::context::is_verbose() {
            r = r.with_target(self.base.to_string_lossy().to_string());
        }
        r
    }

    fn advisory(&self) -> Option<String> {
        // Static text: scan notes must never run commands.
        Some(
            "varfolders-clone: removes only code_sign_clone.* files (never the parent tempdirs), \
             skipped while Google Chrome runs; Logical (du) and Physical (df delta) sizes diverge on APFS clones"
                .to_string(),
        )
    }

    fn clean(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        opts: &CleanOptions,
    ) -> Result<CleanResult> {
        // Fail closed before touching the disk: a running or unconfirmable
        // Chrome holds every file.
        if let Some(reason) = self.chrome_hold() {
            if dry_run {
                eprintln!("[dry-run] would skip: {reason}");
                let mut result = crate::trash::planned_result(NAME, &[], false);
                result.skipped.push(SkippedEntry {
                    path: self.base.clone(),
                    reason: SkipCause::Planned(reason),
                });
                return Ok(result);
            }
            eprintln!("[{NAME}] {reason}");
            let mut result = CleanResult::empty(NAME);
            result.skipped.push(SkippedEntry {
                path: self.base.clone(),
                reason: SkipCause::Reason(reason),
            });
            return Ok(result);
        }

        let (items, dir_skips) = self.discover();
        if dry_run {
            for (path, size) in &items {
                eprintln!(
                    "[dry-run] would remove: varfolders-clone/{} ({})",
                    path.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    format_bytes(*size)
                );
            }
            for reason in &dir_skips {
                eprintln!("[dry-run] would skip: {reason}");
            }
            let mut result =
                crate::trash::planned_result(NAME, &items, opts.trash_mode == TrashMode::Trash);
            result.skipped = dir_skips
                .into_iter()
                .map(|reason| SkippedEntry {
                    path: self.base.clone(),
                    reason: SkipCause::Planned(reason),
                })
                .collect();
            return Ok(result);
        }

        // The physical axis is attributable only when at least one deletion
        // succeeded: free space also moves for unrelated I/O, and a missing
        // reading fails closed to 0 (the apfs-snapshot guard, kept local).
        let before = (self.free_space)();
        let mut result = crate::trash::delete_entries(
            NAME,
            self.runner.as_ref(),
            reporter,
            opts.trash_mode,
            &items,
        );
        let logical: u64 = items.iter().map(|(_, size)| *size).sum();
        let physical = if result.bytes_freed > 0 {
            free_space_delta(before, (self.free_space)())
        } else {
            0
        };
        // Informative refusals (a symlinked container, a non-directory, an
        // unreadable sibling) explain failures — but they must not flip a
        // successful run to exit 1: with purgeable-delayed APFS reclamation
        // the physical delta can read 0 while everything deletable was
        // deleted. When the ledger proves deletions, the notes ride the
        // log; otherwise they ride the skip channel.
        if result.removal == Removal::Nothing {
            result
                .skipped
                .extend(dir_skips.into_iter().map(|reason| SkippedEntry {
                    path: self.base.clone(),
                    reason: SkipCause::Reason(reason),
                }));
        } else {
            for reason in dir_skips {
                eprintln!("[{NAME}] note: {reason}");
            }
        }
        // The honest report: the ledger's logical sum is restated as the
        // logical axis, and bytes_freed carries the PHYSICAL delta — the
        // batch's `Freed:` line must never present the du-sum as recovery.
        println!("[{NAME}] {}", two_axis_line(logical, physical));
        eprintln!("[{NAME}] {PURGEABLE_NOTE}");
        Ok(CleanResult {
            name: NAME,
            bytes_freed: physical,
            uses_trash: result.uses_trash,
            removal: if result.removal == Removal::Nothing && physical > 0 {
                Removal::Something
            } else {
                result.removal
            },
            skipped: result.skipped,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cleaner::{Cleaner, Risk, ScanStatus};
    use crate::command::CommandRunner;
    use std::os::unix::process::ExitStatusExt;
    use std::path::Path;

    /// pgrep-shaped runner: `pgrep_mode` selects the probe outcome, every
    /// other program succeeds (chflags under Permanent mode). Records every
    /// call so the tests can pin the probe shape (`pgrep -x Google Chrome`).
    /// Shared call log: clones observe the same commands (the cleaner owns
    /// the runner, the test keeps a watcher for its recordings).
    type CallLog = std::sync::Arc<std::sync::Mutex<Vec<(String, Vec<String>)>>>;

    #[derive(Clone)]
    struct ProbeRunner {
        pgrep_mode: ProbeMode,
        calls: CallLog,
    }

    #[derive(Clone, Copy)]
    enum ProbeMode {
        Running,
        Stopped,
        Unknown,
    }

    impl ProbeRunner {
        fn new(mode: ProbeMode) -> Self {
            Self {
                pgrep_mode: mode,
                calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            }
        }

        fn pgrep_calls(&self) -> Vec<(String, Vec<String>)> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(p, _)| p == "pgrep")
                .cloned()
                .collect()
        }
    }

    impl CommandRunner for ProbeRunner {
        fn run(&self, program: &str, args: &[&str]) -> anyhow::Result<std::process::Output> {
            self.calls.lock().unwrap().push((
                program.to_string(),
                args.iter().map(|s| s.to_string()).collect(),
            ));
            if program == "pgrep" {
                return match self.pgrep_mode {
                    ProbeMode::Running => Ok(std::process::Output {
                        status: std::process::ExitStatus::from_raw(0),
                        stdout: vec![],
                        stderr: vec![],
                    }),
                    ProbeMode::Stopped => Ok(std::process::Output {
                        // Exit 1: no match (raw wait status is code << 8).
                        status: std::process::ExitStatus::from_raw(256),
                        stdout: vec![],
                        stderr: vec![],
                    }),
                    ProbeMode::Unknown => {
                        anyhow::bail!("failed to spawn `pgrep`: No such file or directory")
                    }
                };
            }
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(0),
                stdout: vec![],
                stderr: vec![],
            })
        }

        fn exists(&self, _program: &str) -> bool {
            true
        }
    }

    /// Fake var-folders tree: `base/<l1>/<l2>/X/com.google.Chrome.code_sign_clone/`
    /// with `n` 1 MiB clone files, a sibling file in X, and a sibling T dir.
    fn make_tree(base: &Path, n: usize) -> (PathBuf, PathBuf, Vec<PathBuf>) {
        let x = base.join("l1").join("l2").join("X");
        let t = base.join("l1").join("l2").join("T");
        let clone_dir = x.join(CLONE_DIR_NAME);
        std::fs::create_dir_all(&clone_dir).unwrap();
        std::fs::create_dir_all(&t).unwrap();
        let mut clones = Vec::new();
        for i in 0..n {
            let f = clone_dir.join(format!("code_sign_clone.{i}"));
            std::fs::write(&f, vec![0u8; 1_048_576]).unwrap();
            clones.push(f);
        }
        std::fs::write(x.join("sibling.txt"), b"sibling").unwrap();
        std::fs::write(t.join("t.bin"), vec![0u8; 1_048_576]).unwrap();
        (x, clone_dir, clones)
    }

    fn permanent_opts() -> CleanOptions {
        CleanOptions {
            trash_mode: TrashMode::Permanent,
            ..Default::default()
        }
    }

    // ── C6 walker-migration parity golden ──

    #[test]
    fn walker_parity_discover_golden_with_symlink_and_decoys() {
        // Pins pre-migration `discover` output: exactly the real clone
        // files are items; a symlinked container, a non-matching sibling
        // file and an unexpected subdir all ride the skip channel. Must
        // hold before AND after the `walk_entries` migration.
        let tmp = tempfile::tempdir().unwrap();
        let (_x, clone_dir, clones) = make_tree(tmp.path(), 2);
        std::fs::write(clone_dir.join("notes.txt"), b"do not touch").unwrap();
        std::fs::create_dir_all(clone_dir.join("subdir")).unwrap();
        let outside = tmp.path().join("outside-target");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(tmp.path().join("other")).unwrap();
        std::os::unix::fs::symlink(
            &outside,
            tmp.path().join("other").join(CLONE_DIR_NAME),
        )
        .unwrap();
        let c = VarfoldersCloneCleaner::new(
            tmp.path().to_path_buf(),
            Box::new(ProbeRunner::new(ProbeMode::Stopped)),
        );

        let (mut items, skips) = c.discover();
        items.sort();
        let mut expected = clones.clone();
        expected.sort();
        assert_eq!(
            items.iter().map(|(p, _)| p).collect::<Vec<_>>(),
            expected.iter().collect::<Vec<_>>(),
            "walker parity golden: exactly the real clone files"
        );
        assert!(
            skips.iter().any(|s| s.contains("symlink")),
            "the symlinked container must be refused: {skips:?}"
        );
        assert!(
            skips.iter().any(|s| s.contains("notes.txt")),
            "the non-matching sibling must be reported: {skips:?}"
        );
    }

    #[test]
    fn allowlist_accepts_only_suffixed_clone_files_in_the_exact_container() {
        assert!(is_clone_remnant(CLONE_DIR_NAME, "code_sign_clone.0"));
        assert!(is_clone_remnant(CLONE_DIR_NAME, "code_sign_clone.14"));
        // The bare name and the empty suffix are not the field shape.
        assert!(!is_clone_remnant(CLONE_DIR_NAME, "code_sign_clone"));
        assert!(!is_clone_remnant(CLONE_DIR_NAME, "code_sign_clone."));
        // Siblings and lookalikes never match. The suffix is glob-faithful
        // (`code_sign_clone.*`): inside Chrome's own clone container every
        // prefixed file is Chrome's debris, so the boundary stays at the
        // exact container name + the exact prefix, not the suffix shape.
        assert!(is_clone_remnant(CLONE_DIR_NAME, "code_sign_clone.0.bak"));
        assert!(!is_clone_remnant(CLONE_DIR_NAME, "other.txt"));
        assert!(!is_clone_remnant("X", "code_sign_clone.0"));
        assert!(!is_clone_remnant("T", "code_sign_clone.0"));
        assert!(!is_clone_remnant("com.google.Chrome", "code_sign_clone.0"));
        assert!(!is_clone_remnant("", "code_sign_clone.0"));
    }

    // ── wording + unit pins ──

    #[test]
    fn two_axis_line_names_both_axes_and_the_clone_divergence() {
        let line = two_axis_line(22 * 1_073_741_824, 751_619_276);
        assert_eq!(
            line,
            "Logical freed: 22.0 GB / Physical df delta: 716.8 MB (APFS clone共有のため乖離あり)"
        );
    }

    #[test]
    fn freed_vocabulary_is_binary_du_style_not_tmutil_decimal() {
        // 1_000_000_000 bytes is "1.0 GB" in tmutil's decimal convention but
        // must NOT read that way here: both axes are binary du-style, so the
        // boundary pins the binary label.
        assert_eq!(format_bytes(1_073_741_824), "1.0 GB");
        assert_eq!(format_bytes(1_000_000_000), "953.7 MB");
    }

    #[test]
    fn free_space_delta_treats_a_missing_reading_as_zero() {
        assert_eq!(free_space_delta(Some(100), Some(350)), 250);
        assert_eq!(
            free_space_delta(None, Some(350)),
            0,
            "a missing before-reading must not report the whole free space as freed"
        );
        assert_eq!(
            free_space_delta(Some(100), None),
            0,
            "a missing after-reading is unattributable"
        );
        assert_eq!(free_space_delta(None, None), 0);
        assert_eq!(
            free_space_delta(Some(500), Some(100)),
            0,
            "a shrinking free space is not negative recovery"
        );
    }

    #[test]
    fn purgeable_note_names_the_delay_and_the_df_recheck() {
        assert!(PURGEABLE_NOTE.contains("purgeable"), "{PURGEABLE_NOTE}");
        assert!(PURGEABLE_NOTE.contains("df"), "{PURGEABLE_NOTE}");
        assert!(PURGEABLE_NOTE.contains("遅延"), "{PURGEABLE_NOTE}");
    }

    #[test]
    fn pins_name_risk_and_never_quits() {
        let tmp = tempfile::tempdir().unwrap();
        let c = VarfoldersCloneCleaner::new(
            tmp.path().to_path_buf(),
            Box::new(ProbeRunner::new(ProbeMode::Stopped)),
        );
        assert_eq!(c.name(), "varfolders-clone");
        assert_eq!(c.risk(), Risk::Manual);
        assert!(!c.auto_clean_allowed(), "Manual never runs unattended");
        assert!(
            !c.quits_running_apps(),
            "the clean path skips a running Chrome instead of quitting it"
        );
        assert!(!c.interactive_gated());
    }

    #[test]
    fn advisory_is_command_free_and_names_the_gate_and_the_divergence() {
        let tmp = tempfile::tempdir().unwrap();
        // A runner that fails EVERY command: the note must not depend on it.
        struct Failing;
        impl CommandRunner for Failing {
            fn run(&self, program: &str, _: &[&str]) -> anyhow::Result<std::process::Output> {
                anyhow::bail!("failed to spawn `{program}`")
            }
            fn exists(&self, _: &str) -> bool {
                false
            }
        }
        let c = VarfoldersCloneCleaner::new(tmp.path().to_path_buf(), Box::new(Failing));
        let note = c.advisory().expect("advisory must exist");
        assert!(note.contains("code_sign_clone"), "{note}");
        assert!(note.contains("Google Chrome"), "{note}");
        assert!(note.contains("Logical"), "{note}");
    }

    // ── integration: MockRunner pgrep branches ──

    #[test]
    fn detect_sums_only_clone_files() {
        let tmp = tempfile::tempdir().unwrap();
        make_tree(tmp.path(), 3);
        let c = VarfoldersCloneCleaner::new(
            tmp.path().to_path_buf(),
            Box::new(ProbeRunner::new(ProbeMode::Stopped)),
        );
        let r = c.detect();
        assert!(
            matches!(r.status, ScanStatus::Pruneable(n) if n == 3 * 1_048_576),
            "detect must sum exactly the 3 clone files, got {:?}",
            r.status
        );
    }

    #[test]
    fn detect_is_clean_without_clones_but_present_base() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("l1")).unwrap();
        let c = VarfoldersCloneCleaner::new(
            tmp.path().to_path_buf(),
            Box::new(ProbeRunner::new(ProbeMode::Stopped)),
        );
        assert!(matches!(c.detect().status, ScanStatus::Clean));
    }

    #[test]
    fn detect_is_not_found_without_the_base() {
        let tmp = tempfile::tempdir().unwrap();
        let c = VarfoldersCloneCleaner::new(
            tmp.path().join("no-such-base"),
            Box::new(ProbeRunner::new(ProbeMode::Stopped)),
        );
        assert!(matches!(c.detect().status, ScanStatus::NotFound));
    }

    #[test]
    fn stopped_chrome_deletes_only_clone_files_and_reports_the_physical_delta() {
        let tmp = tempfile::tempdir().unwrap();
        let (x, clone_dir, clones) = make_tree(tmp.path(), 3);
        let sibling = x.join("sibling.txt");
        // Free space grows by exactly 700_000: the physical axis is the
        // injected delta, NOT the 3 MiB logical sum (the C2 honesty pin).
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let probe = {
            let calls = calls.clone();
            move || {
                let n = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Some(if n == 0 { 10_000_000 } else { 10_700_000 })
            }
        };
        let runner = ProbeRunner::new(ProbeMode::Stopped);
        let watcher = runner.clone();
        let c = VarfoldersCloneCleaner::new(tmp.path().to_path_buf(), Box::new(runner))
            .with_free_space(probe);

        let result = c
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &permanent_opts(),
            )
            .expect("clean must succeed");

        assert_eq!(result.bytes_freed, 700_000, "bytes_freed is the df delta");
        assert!(!result.uses_trash, "permanent mode never claims Trash");
        for f in &clones {
            assert!(!f.exists(), "clone file must be deleted");
        }
        assert!(x.exists(), "the parent X dir must survive");
        assert!(
            clone_dir.exists(),
            "the clone container dir itself must survive"
        );
        assert!(sibling.exists(), "sibling files must survive");
        assert!(
            x.join("..").join("T").exists() || tmp.path().join("l1/l2/T").exists(),
            "the sibling T dir must survive"
        );
        assert!(result.skipped.is_empty());
        // Exactly one probe, shaped `pgrep -x Google Chrome`.
        let pgrep = watcher.pgrep_calls();
        assert_eq!(pgrep.len(), 1, "one fresh probe per clean, got: {pgrep:?}");
        assert_eq!(
            pgrep[0].1,
            vec!["-x".to_string(), "Google Chrome".to_string()]
        );
    }

    #[test]
    fn informative_skips_do_not_fail_a_physically_delayed_success() {
        // Purgeable-delay honesty (PBI 2026-12-06-02): deletions succeed
        // but the df delta reads 0, and an informative refusal (a symlinked
        // sibling container) exists. The run must exit 0 — the notes ride
        // the log, not the skip channel.
        let tmp = tempfile::tempdir().unwrap();
        let (_x, _clone_dir, clones) = make_tree(tmp.path(), 2);
        let outside = tmp.path().join("outside-target");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("big.bin"), vec![0u8; 1_048_576]).unwrap();
        // A second container elsewhere under the base, symlinked: phase 1
        // collects it by exact name, phase 2 refuses it with an
        // informational note (not a failure).
        let other = tmp.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        std::os::unix::fs::symlink(&outside, other.join("com.google.Chrome.code_sign_clone"))
            .unwrap();
        let c = VarfoldersCloneCleaner::new(
            tmp.path().to_path_buf(),
            Box::new(ProbeRunner::new(ProbeMode::Stopped)),
        )
        .with_free_space(|| Some(10_000_000));
        let result = c
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &permanent_opts(),
            )
            .expect("clean must succeed");
        for f in &clones {
            assert!(!f.exists(), "clone files must be deleted");
        }
        assert!(result.skipped.is_empty(), "notes must not become skips");
        assert_eq!(
            result.exit_code(),
            0,
            "delayed reclamation is not a failure"
        );
        assert!(matches!(result.removal, Removal::Something));
    }

    #[test]
    fn running_chrome_holds_every_file_with_its_own_warning() {
        let tmp = tempfile::tempdir().unwrap();
        let (_x, _clone_dir, clones) = make_tree(tmp.path(), 2);
        let c = VarfoldersCloneCleaner::new(
            tmp.path().to_path_buf(),
            Box::new(ProbeRunner::new(ProbeMode::Running)),
        );

        let result = c
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &permanent_opts(),
            )
            .expect("a running-Chrome clean is a skip, not an error");

        assert_eq!(result.bytes_freed, 0);
        for f in &clones {
            assert!(f.exists(), "a running Chrome holds every file");
        }
        assert_eq!(result.skipped.len(), 1);
        let reason = result.skipped[0].reason.to_string();
        assert!(
            reason.contains("Google Chrome"),
            "the skip names Chrome: {reason}"
        );
        assert!(reason.contains("running"), "{reason}");
        assert!(reason.contains("skipping"), "{reason}");
        assert_eq!(result.exit_code(), 1);
    }

    #[test]
    fn unknown_pgrep_holds_every_file_fail_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let (_x, _clone_dir, clones) = make_tree(tmp.path(), 2);
        let c = VarfoldersCloneCleaner::new(
            tmp.path().to_path_buf(),
            Box::new(ProbeRunner::new(ProbeMode::Unknown)),
        );

        let result = c
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &permanent_opts(),
            )
            .expect("an Unknown clean is a skip, not an error");

        assert_eq!(result.bytes_freed, 0);
        for f in &clones {
            assert!(f.exists(), "Unknown must never delete");
        }
        assert_eq!(result.skipped.len(), 1);
        let reason = result.skipped[0].reason.to_string();
        assert!(reason.contains("Unknown"), "{reason}");
        assert!(reason.contains("pgrep"), "{reason}");
        assert!(reason.contains("fail-closed"), "{reason}");
        assert_eq!(result.exit_code(), 1);
    }

    #[test]
    fn dry_run_deletes_nothing_and_plans_honestly() {
        let tmp = tempfile::tempdir().unwrap();
        let (_x, _clone_dir, clones) = make_tree(tmp.path(), 2);
        let c = VarfoldersCloneCleaner::new(
            tmp.path().to_path_buf(),
            Box::new(ProbeRunner::new(ProbeMode::Stopped)),
        );

        let result = c
            .clean(
                true,
                &crate::progress::DeepSuppressReporter,
                &permanent_opts(),
            )
            .expect("dry run must succeed");

        for f in &clones {
            assert!(f.exists(), "dry-run deletes nothing");
        }
        assert_eq!(
            result.bytes_freed,
            2 * 1_048_576,
            "the plan sums the logical sizes"
        );
        assert!(!result.uses_trash, "a permanent plan claims no Trash");
    }

    #[test]
    fn symlinked_container_is_refused_before_the_seam() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("code_sign_clone.0"), vec![0u8; 1_048_576]).unwrap();
        let x = tmp.path().join("l1").join("l2").join("X");
        std::fs::create_dir_all(&x).unwrap();
        std::os::unix::fs::symlink(&outside, x.join(CLONE_DIR_NAME)).unwrap();
        let c = VarfoldersCloneCleaner::new(
            tmp.path().to_path_buf(),
            Box::new(ProbeRunner::new(ProbeMode::Stopped)),
        );

        let result = c
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &permanent_opts(),
            )
            .expect("a refused container is a skip, not an error");

        assert_eq!(result.bytes_freed, 0);
        assert!(
            outside.join("code_sign_clone.0").exists(),
            "the link target must survive"
        );
        assert!(
            result
                .skipped
                .iter()
                .any(|s| s.reason.to_string().contains("symlink")),
            "the symlink refusal must be reported"
        );
    }

    #[test]
    fn non_clone_children_are_reported_never_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        let (_x, clone_dir, clones) = make_tree(tmp.path(), 1);
        std::fs::write(clone_dir.join("notes.txt"), b"do not touch").unwrap();
        std::fs::create_dir_all(clone_dir.join("subdir")).unwrap();
        let c = VarfoldersCloneCleaner::new(
            tmp.path().to_path_buf(),
            Box::new(ProbeRunner::new(ProbeMode::Stopped)),
        );

        let result = c
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &permanent_opts(),
            )
            .expect("clean must succeed");

        assert!(!clones[0].exists(), "the clone file is deleted");
        assert!(
            clone_dir.join("notes.txt").exists(),
            "a non-matching sibling file survives"
        );
        assert!(
            clone_dir.join("subdir").exists(),
            "an unexpected subdir is never descended into"
        );
        // Informative refusals ride the log on success, not the skip
        // channel: recording them as entries would flip a fully successful
        // (but purge-delayed, physical 0) run to exit 1. The dedicated
        // delayed-success pin lives in
        // informative_skips_do_not_fail_a_physically_delayed_success.
        assert!(
            result.skipped.is_empty(),
            "notes must not become skips on success: {:?}",
            result.skipped
        );
        assert_eq!(result.exit_code(), 0);
    }
}
