use crate::cleaner::Removal;
use crate::cleaner::{
    CleanResult, Cleaner, ConfirmationRequirement, ScanResult, ScanStatus, SelectableItem,
    SkipCause, SkippedEntry,
};
use crate::command::CommandRunner;
use crate::progress::ProgressReporter;
use crate::prompt::PromptPort;
use anyhow::Result;

/// The explicit cleaning mode for the apfs-snapshot target. Delete and thin
/// are mutually exclusive by type, so a constructed cleaner can never carry
/// both: what used to be `all: bool` plus `thin: Option<...>` (where a thin
/// mode silently won over `--all`) is now one value the caller must pick.
#[derive(Debug, Clone, Copy)]
pub enum SnapshotMode {
    /// Delete snapshots via `tmutil deletelocalsnapshots`; `all` skips the
    /// interactive selection.
    Delete { all: bool },
    /// Thin local snapshots toward a target free-space amount.
    /// `target_bytes` uses tmutil's decimal convention (GB = 10^9).
    Thin { target_bytes: u64, urgency: u32 },
}

pub struct ApfsSnapshotCleaner {
    pub runner: Box<dyn CommandRunner>,
    mode: SnapshotMode,
    free_space: Box<dyn Fn() -> Option<u64> + Send + Sync>,
}

impl ApfsSnapshotCleaner {
    pub fn new(runner: Box<dyn CommandRunner>) -> Self {
        Self {
            runner,
            mode: SnapshotMode::Delete { all: false },
            free_space: Box::new(root_free_space),
        }
    }

    /// Sets the cleaning mode. Delete and thin are mutually exclusive by
    /// type: a mode replaces whatever the cleaner carried before.
    pub fn with_mode(mut self, mode: SnapshotMode) -> Self {
        self.mode = mode;
        self
    }

    #[cfg(test)]
    fn with_free_space(mut self, f: impl Fn() -> Option<u64> + Send + Sync + 'static) -> Self {
        self.free_space = Box::new(f);
        self
    }
}

fn freed_bytes(before: u64, after: u64) -> u64 {
    after.saturating_sub(before)
}

/// Computes the freed amount as the increase in free space between two
/// readings. A missing reading (fs error) makes the delta unattributable,
/// so it is 0: a missing before-reading would otherwise report the entire
/// free space as freed.
fn free_space_delta(before: Option<u64>, after: Option<u64>) -> u64 {
    match (before, after) {
        (Some(b), Some(a)) => freed_bytes(b, a),
        _ => 0,
    }
}

fn root_free_space() -> Option<u64> {
    fs2::available_space("/").ok()
}

/// Parses a decimal size string for tmutil: `10GB` -> 10_000_000_000.
/// tmutil thinlocalsnapshots takes the target free space in decimal bytes,
/// unlike the binary units sasurahime prints elsewhere.
/// Parses a human size spec like `10GB` into bytes for `tmutil thin`.
///
/// ```
/// use sasurahime::cleaners::apfs_snapshot::parse_size_decimal;
/// assert_eq!(parse_size_decimal("10GB"), Some(10_000_000_000));
/// assert_eq!(parse_size_decimal("500MB"), Some(500_000_000));
/// // Absurd targets (practically thin-everything) are rejected.
/// assert_eq!(parse_size_decimal("1e10GB"), None);
/// assert_eq!(parse_size_decimal("abc"), None);
/// ```
pub fn parse_size_decimal(s: &str) -> Option<u64> {
    let upper = s.trim().to_ascii_uppercase();
    let mult = if upper.ends_with("GB") {
        1_000_000_000.0_f64
    } else if upper.ends_with("MB") {
        1_000_000.0
    } else if upper.ends_with("KB") {
        1_000.0
    } else {
        return None;
    };
    let num = upper
        .strip_suffix("GB")
        .or_else(|| upper.strip_suffix("MB"))
        .or_else(|| upper.strip_suffix("KB"))?;
    let v: f64 = num.trim().parse().ok()?;
    // A 0 (or negative, which saturates to 0) target tells tmutil to thin
    // everything, and a non-finite target saturates to u64::MAX. Both are
    // rejected: thinning must always aim at a positive finite amount.
    if !v.is_finite() || v <= 0.0 {
        return None;
    }
    // Sane values are capped at 1 PB (1e15 bytes): no snapshot thinning
    // target is ever that large. Bigger products either saturate on cast
    // (1e11GB -> 1e20 -> u64::MAX) or cast to a gigantic u64 — both would
    // tell tmutil to thin everything. Reject them all.
    let product = v * mult;
    if !product.is_finite() || product >= 1e15 {
        return None;
    }
    Some(product as u64)
}

/// Urgency must be 1..=4; anything else is rejected. 4 interrupts running
/// backups and needs an extra confirmation.
pub fn validate_urgency(urgency: u32) -> bool {
    (1..=4).contains(&urgency)
}

const TM_PREFIX: &str = "com.apple.TimeMachine.";

/// Both delete and thin disable local Time Machine protection until the
/// next backup; only the verb differs.
const TM_PROTECTION_WARNING: &str = "disables local Time Machine protection until the next backup.";

/// Validates a 17-character `YYYY-MM-DD-HHMMSS` snapshot timestamp.
pub fn is_valid_snapshot_date(date: &str) -> bool {
    let valid = date.len() == 17
        && date.chars().enumerate().all(|(i, c)| {
            if matches!(i, 4 | 7 | 10) {
                c == '-'
            } else {
                c.is_ascii_digit()
            }
        });
    if !valid {
        return false;
    }
    // `tmutil deletelocalsnapshots` accepts a date-shaped string, not a real
    // date, so an impossible timestamp would fail only after the user picked it.
    let part = |range: std::ops::Range<usize>| date[range].parse::<u32>().ok();
    let in_range =
        |value: Option<u32>, lo: u32, hi: u32| value.is_some_and(|v| (lo..=hi).contains(&v));
    in_range(part(5..7), 1, 12)
        && in_range(part(8..10), 1, 31)
        && in_range(part(11..13), 0, 23)
        && in_range(part(13..15), 0, 59)
        && in_range(part(15..17), 0, 59)
}

/// Returns the `YYYY-MM-DD-HHMMSS` part of a Time Machine local snapshot name.
/// `tmutil deletelocalsnapshots` accepts only this date form.
pub fn snapshot_date(name: &str) -> Option<String> {
    let rest = name.trim().strip_prefix(TM_PREFIX)?;
    let date = rest.strip_suffix(".local").unwrap_or(rest);
    if is_valid_snapshot_date(date) {
        Some(date.to_string())
    } else {
        None
    }
}

pub fn parse_snapshot_names(output: &str) -> Vec<String> {
    output
        .lines()
        .map(|l| l.trim())
        .filter(|l| snapshot_date(l).is_some())
        .map(|l| l.to_string())
        .collect()
}

impl Cleaner for ApfsSnapshotCleaner {
    // Deleted on the system volume via tmutil, never restorable from the Trash.
    fn risk(&self) -> crate::cleaner::Risk {
        crate::cleaner::Risk::Risky
    }

    fn is_available(&self) -> bool {
        self.runner.exists("tmutil")
    }

    fn name(&self) -> &'static str {
        "apfs-snapshot"
    }

    // `--yes` must never pick this target.
    fn auto_clean_allowed(&self) -> bool {
        false
    }

    fn detect(&self) -> ScanResult {
        if !self.runner.exists("tmutil") {
            return ScanResult::new(self.name(), ScanStatus::NotFound);
        }
        let output = match self.runner.run("tmutil", &["listlocalsnapshots", "/"]) {
            Ok(o) if o.status.success() => o,
            // tmutil exists but the command failed/timed out: snapshots cannot
            // be measured, so report unavailable instead of `not found`.
            _ => {
                return ScanResult::new(self.name(), ScanStatus::Unavailable)
                    .with_reason("tmutil listlocalsnapshots failed or timed out")
            }
        };
        let names = parse_snapshot_names(&String::from_utf8_lossy(&output.stdout));
        if names.is_empty() {
            return ScanResult::new(self.name(), ScanStatus::Clean);
        }
        // Try to measure /.MobileBackups if present; fall back to 0.
        let size = {
            let mb = std::path::Path::new("/.MobileBackups");
            if mb.exists() {
                crate::format::dir_size(mb)
            } else {
                0
            }
        };
        // No primary_target: ApfsSnapshotCleaner operates on system-local
        // snapshots via tmutil, not a user HOME directory.
        ScanResult::new(self.name(), ScanStatus::Pruneable(size))
    }

    fn supports_item_selection(&self) -> bool {
        true
    }

    fn selectable_items(&self) -> Result<Vec<SelectableItem>> {
        if !self.runner.exists("tmutil") {
            return Ok(vec![]);
        }
        let Ok(output) = self.runner.run("tmutil", &["listlocalsnapshots", "/"]) else {
            return Ok(vec![]);
        };
        if !output.status.success() {
            return Ok(vec![]);
        }
        let names = parse_snapshot_names(&String::from_utf8_lossy(&output.stdout));
        Ok(names
            .into_iter()
            .map(|name| SelectableItem {
                id: name.clone(),
                label: snapshot_date(&name).unwrap_or_else(|| name.clone()),
                detail: Some(name),
                size_bytes: None,
                default_selected: true,
                running: false,
                warning: Some(
                    "削除すると次回バックアップまでローカル保護が無効になります".to_string(),
                ),
            })
            .collect())
    }

    fn web_confirmations(
        &self,
        _selected_items: Option<&[String]>,
        _sub: Option<&str>,
    ) -> Vec<ConfirmationRequirement> {
        if matches!(self.mode, SnapshotMode::Thin { urgency: 4, .. }) {
            vec![ConfirmationRequirement {
                id: "apfs_snapshot_urgency_4".to_string(),
                target: "apfs-snapshot".to_string(),
                title: "APFS スナップショット強制削減 (緊急度 4)".to_string(),
                message: "実行中の Time Machine バックアップを中断してスナップショットを削減します。書き込み中のデータが失われる可能性があります。".to_string(),
            }]
        } else {
            vec![]
        }
    }

    fn clean(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        opts: &crate::cleaner::CleanOptions,
    ) -> Result<CleanResult> {
        match self.mode {
            SnapshotMode::Delete { all } => {
                self.clean_delete(all, dry_run, reporter, opts.selected_items.as_deref())
            }
            SnapshotMode::Thin {
                target_bytes,
                urgency,
            } => self.clean_thin(
                target_bytes,
                urgency,
                dry_run,
                reporter,
                &opts.approved_confirmations,
            ),
        }
    }
}

/// Builds validated `sudo tmutil deletelocalsnapshots <date>` commands from
/// failed snapshot dates. Non-conforming date strings are filtered out.
pub fn sudo_commands(failed_dates: &[String]) -> Vec<String> {
    failed_dates
        .iter()
        .map(|d| d.trim())
        .filter(|d| is_valid_snapshot_date(d))
        .map(|d| format!("sudo tmutil deletelocalsnapshots {d}"))
        .collect()
}

pub fn sudo_hint(failed_dates: &[String]) -> String {
    let mut s = String::from(
        "[apfs-snapshot] some snapshots could not be deleted (root privileges are required). Run:\n",
    );
    for cmd in sudo_commands(failed_dates) {
        s.push_str(&format!("  {cmd}\n"));
    }
    s
}

#[derive(Debug, Default, PartialEq)]
struct DeleteReport {
    /// (date, reason) for snapshots `tmutil` could not delete. The reason is
    /// tmutil's first stderr line, or the spawn error, so skipped entries can
    /// say more than "requires root".
    failed: Vec<(String, String)>,
    deleted: usize,
    /// Names with no parseable date. They are not deleted and the user must
    /// be told, since silently skipping would look like a successful cleanup.
    unparsed_names: Vec<String>,
}

impl ApfsSnapshotCleaner {
    fn clean_delete(
        &self,
        all: bool,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        selected_items: Option<&[String]>,
    ) -> Result<CleanResult> {
        if !self.runner.exists("tmutil") {
            return Ok(CleanResult::empty(self.name()));
        }
        let output = self.runner.run("tmutil", &["listlocalsnapshots", "/"])?;
        let names = parse_snapshot_names(&String::from_utf8_lossy(&output.stdout));
        if names.is_empty() {
            println!("[apfs-snapshot] no local snapshots found");
            return Ok(CleanResult::empty(self.name()));
        }

        if let Some(ids) = selected_items {
            if ids.is_empty() {
                return Ok(CleanResult::empty(self.name()));
            }
            let selected: Vec<String> = names
                .into_iter()
                .filter(|name| ids.iter().any(|id| id == name))
                .collect();
            if selected.is_empty() || dry_run {
                return Ok(CleanResult::empty(self.name()));
            }
            eprintln!("⚠  Deleting snapshots {TM_PROTECTION_WARNING}");
            let before = (self.free_space)();
            let report = self.delete_snapshots(&selected);
            let bytes_freed = if report.deleted == 0 {
                0
            } else {
                free_space_delta(before, (self.free_space)())
            };
            if !report.failed.is_empty() {
                let dates: Vec<String> = report.failed.iter().map(|(d, _)| d.clone()).collect();
                eprint!("{}", sudo_hint(&dates));
            }
            let skipped = report
                .failed
                .iter()
                .map(|(d, reason)| SkippedEntry {
                    path: std::path::PathBuf::from(d),
                    reason: SkipCause::Reason(reason.clone()),
                })
                .collect();
            return Ok(CleanResult {
                name: self.name(),
                bytes_freed,
                uses_trash: false,
                removal: Removal::counted(report.deleted > 0),
                skipped,
            });
        }

        eprintln!("⚠  Deleting snapshots {TM_PROTECTION_WARNING}");

        if dry_run {
            println!("[apfs-snapshot] dry-run: {} snapshot(s) found", names.len());
            for name in &names {
                println!("  would delete: {}", name);
            }
            // Not computed: tmutil reports no snapshot
            // sizes and the freed amount is the post-deletion free-space
            // delta, which no dry run can predict — 0 stays the
            // not-computed signal for the web/GUI previews.
            return Ok(CleanResult::empty(self.name()));
        }

        // `--all` is an explicit opt-in, so it skips the TTY resolution that
        // exists only to stop an interactive prompt from being hit in a
        // pipeline. The `--all` alternative is documented in the command help.
        let selected = if all {
            names.clone()
        } else {
            match self.interactive_select(reporter, &names)? {
                Some(selected) => selected,
                // Not a terminal or an empty selection: multi_select_or_skip
                // owns both skips and the clean skips.
                None => return Ok(CleanResult::empty(self.name())),
            }
        };
        // Defensive check for the `--all` path: the select branch above
        // already skips an empty selection via multi_select_or_skip.
        if selected.is_empty() {
            println!("[apfs-snapshot] nothing selected");
            return Ok(CleanResult::empty(self.name()));
        }

        // Snapshot sizes are not reported by tmutil, so the freed amount is the
        // free-space delta. Purgeable space is updated lazily, so this can
        // under-report right after deletion.
        let before = (self.free_space)();
        let report = self.delete_snapshots(&selected);
        // Free space also moves for unrelated I/O, so a delta is only
        // attributable to us when at least one deletion succeeded. The guard
        // stays at the call site: the after-reading is only taken when it can
        // be attributed.
        let bytes_freed = if report.deleted == 0 {
            0
        } else {
            free_space_delta(before, (self.free_space)())
        };
        if !report.failed.is_empty() {
            let dates: Vec<String> = report.failed.iter().map(|(d, _)| d.clone()).collect();
            eprint!("{}", sudo_hint(&dates));
        }
        let skipped = report
            .failed
            .iter()
            .map(|(d, reason)| SkippedEntry {
                path: std::path::PathBuf::from(d),
                reason: SkipCause::Reason(reason.clone()),
            })
            .collect();
        if report.deleted == 0 {
            eprintln!("[apfs-snapshot] failed: no snapshot was deleted");
        } else {
            println!("[apfs-snapshot] done");
        }
        Ok(CleanResult {
            name: self.name(),
            bytes_freed,
            uses_trash: false,
            removal: Removal::counted(report.deleted > 0),
            skipped,
        })
    }

    fn delete_snapshots(&self, names: &[String]) -> DeleteReport {
        let mut report = DeleteReport::default();
        for name in names {
            let Some(date) = snapshot_date(name) else {
                eprintln!("[apfs-snapshot] warning: cannot parse date, not deleted: {name}");
                report.unparsed_names.push(name.clone());
                continue;
            };
            match self.runner.run("tmutil", &["deletelocalsnapshots", &date]) {
                Ok(o) if o.status.success() => {
                    println!("[apfs-snapshot] deleted: {name}");
                    report.deleted += 1;
                }
                Ok(o) => {
                    let stderr = String::from_utf8_lossy(&o.stderr);
                    let first = stderr.lines().next().unwrap_or("").trim();
                    let reason = if first.is_empty() {
                        format!("tmutil exited with {:?}", o.status.code())
                    } else {
                        first.to_string()
                    };
                    report.failed.push((date, reason));
                }
                Err(e) => report.failed.push((date, format!("{e}"))),
            }
        }
        report
    }

    fn interactive_select(
        &self,
        reporter: &dyn ProgressReporter,
        names: &[String],
    ) -> Result<Option<Vec<String>>> {
        let defaults = vec![true; names.len()];
        println!("\nLocal APFS Time Machine snapshots:\n");
        let picks =
            crate::prompt::multi_select_or_skip("apfs-snapshot", reporter, None, names, &defaults)?;
        Ok(picks.map(|selections| selections.into_iter().map(|i| names[i].clone()).collect()))
    }

    /// Thins local snapshots toward a target free-space amount, letting macOS
    /// decide which snapshots to delete. Safer than deleting individual
    /// snapshots: the OS keeps the most useful ones.
    fn clean_thin(
        &self,
        target_bytes: u64,
        urgency: u32,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        approved_confirmations: &[String],
    ) -> Result<CleanResult> {
        if !self.runner.exists("tmutil") {
            println!("[apfs-snapshot] tmutil not found — skipping thinning.");
            return Ok(CleanResult::empty(self.name()));
        }
        if !validate_urgency(urgency) {
            anyhow::bail!(
                "urgency must be 1..=4, got {urgency}. Lower urgency deletes fewer snapshots."
            );
        }
        eprintln!("⚠  Thinning snapshots {TM_PROTECTION_WARNING}");
        if urgency == 4 {
            eprintln!(
                "⚠  Urgency 4 interrupts running backups: data written while thinning runs may be lost."
            );
            let web_approved = approved_confirmations
                .iter()
                .any(|id| id == "apfs_snapshot_urgency_4");
            // Extra confirmation, TTY only; a pipeline cannot confirm, so
            // urgency 4 never runs unattended. The port owns the suspension
            // and the one-line Confirm prompt.
            if !web_approved
                && (!crate::prompt::is_interactive()
                    || !crate::prompt::TtyPrompt.confirm(
                        reporter,
                        "Interrupt running backups and thin with urgency 4?",
                    )?)
            {
                println!("[apfs-snapshot] cancelled");
                return Ok(CleanResult::empty(self.name()));
            }
        }
        if dry_run {
            println!(
                "[apfs-snapshot] dry-run: would run `tmutil thinlocalsnapshots / {} {}`",
                target_bytes, urgency
            );
            // Not computed: tmutil reports no snapshot
            // sizes and the freed amount is the post-deletion free-space
            // delta, which no dry run can predict — 0 stays the
            // not-computed signal for the web/GUI previews.
            return Ok(CleanResult::empty(self.name()));
        }
        // Thinning is an explicit opt-in like --all, so it skips the plain
        // non-TTY guard; urgency 4 keeps its own confirmation above.
        let before = (self.free_space)();
        let output = self.runner.run(
            "tmutil",
            &[
                "thinlocalsnapshots",
                "/",
                &target_bytes.to_string(),
                &urgency.to_string(),
            ],
        )?;
        if !output.status.success() {
            // PBI 53: a failed thinning must not be read as a successful run
            // whose before/after delta happens to be 0.
            eprintln!(
                "[apfs-snapshot] tmutil thinlocalsnapshots exited with {} - no space was reclaimed",
                output.status.code().unwrap_or(-1)
            );
            return Ok(CleanResult::empty(self.name()));
        }
        let after = (self.free_space)();
        let freed = free_space_delta(before, after);
        println!(
            "Freed: {} (purgeable space is updated lazily by macOS; the change may not be visible immediately.)",
            crate::format::format_bytes(freed)
        );
        Ok(CleanResult {
            name: self.name(),
            bytes_freed: freed,
            uses_trash: false,
            removal: Removal::from_evidence(freed, false),
            skipped: vec![],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cleaner::ScanStatus;
    use std::io::IsTerminal;
    use std::os::unix::process::ExitStatusExt;

    fn exit_ok() -> std::process::ExitStatus {
        std::process::ExitStatus::from_raw(0)
    }

    fn ok_output(stdout: &[u8]) -> std::process::Output {
        std::process::Output {
            status: exit_ok(),
            stdout: stdout.to_vec(),
            stderr: vec![],
        }
    }

    struct NoSnapshots;
    impl CommandRunner for NoSnapshots {
        fn run(&self, _: &str, _: &[&str]) -> anyhow::Result<std::process::Output> {
            Ok(ok_output(b""))
        }
        fn exists(&self, _: &str) -> bool {
            true
        }
    }

    struct TwoSnapshots;
    impl CommandRunner for TwoSnapshots {
        fn run(&self, _: &str, args: &[&str]) -> anyhow::Result<std::process::Output> {
            if args.contains(&"listlocalsnapshots") {
                Ok(ok_output(
                    b"com.apple.TimeMachine.2026-05-10-120000.local\ncom.apple.TimeMachine.2026-05-11-120000.local\n",
                ))
            } else {
                Ok(ok_output(b""))
            }
        }
        fn exists(&self, _: &str) -> bool {
            true
        }
    }

    struct TmutilMissing;
    impl CommandRunner for TmutilMissing {
        fn run(&self, _: &str, _: &[&str]) -> anyhow::Result<std::process::Output> {
            anyhow::bail!("failed to spawn `tmutil`: No such file or directory")
        }
        fn exists(&self, program: &str) -> bool {
            program != "tmutil"
        }
    }

    #[test]
    fn parse_empty_string_returns_empty_vec() {
        assert!(parse_snapshot_names("").is_empty());
    }

    #[test]
    fn parse_whitespace_only_returns_empty_vec() {
        assert!(parse_snapshot_names("   \n  \n").is_empty());
    }

    #[test]
    fn parse_two_snapshot_lines_returns_two_names() {
        let input = "com.apple.TimeMachine.2026-05-10-120000.local\ncom.apple.TimeMachine.2026-05-11-120000.local\n";
        let names = parse_snapshot_names(input);
        assert_eq!(names.len(), 2);
        assert_eq!(names[0], "com.apple.TimeMachine.2026-05-10-120000.local");
        assert_eq!(names[1], "com.apple.TimeMachine.2026-05-11-120000.local");
    }

    #[test]
    fn parse_trims_surrounding_whitespace() {
        let input = "  com.apple.TimeMachine.2026-05-10-120000.local  \n";
        let names = parse_snapshot_names(input);
        assert_eq!(names[0], "com.apple.TimeMachine.2026-05-10-120000.local");
    }

    #[test]
    fn detect_returns_not_found_when_tmutil_missing() {
        let cleaner = ApfsSnapshotCleaner::new(Box::new(TmutilMissing));
        assert!(matches!(cleaner.detect().status, ScanStatus::NotFound));
    }

    #[test]
    fn detect_returns_clean_when_no_snapshots() {
        let cleaner = ApfsSnapshotCleaner::new(Box::new(NoSnapshots));
        assert!(matches!(cleaner.detect().status, ScanStatus::Clean));
    }

    #[test]
    fn detect_returns_pruneable_when_snapshots_present() {
        let cleaner = ApfsSnapshotCleaner::new(Box::new(TwoSnapshots));
        assert!(matches!(cleaner.detect().status, ScanStatus::Pruneable(_)));
    }

    #[test]
    fn detect_name_is_apfs_snapshot() {
        let cleaner = ApfsSnapshotCleaner::new(Box::new(NoSnapshots));
        assert_eq!(cleaner.detect().name, "apfs-snapshot");
    }

    #[test]
    fn clean_dry_run_returns_zero_bytes_freed() {
        let cleaner = ApfsSnapshotCleaner::new(Box::new(TwoSnapshots));
        let reporter = crate::progress::VerboseProgress::new();
        let result = cleaner
            .clean(true, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert_eq!(result.bytes_freed, 0);
    }

    #[test]
    fn clean_dry_run_when_no_snapshots_returns_zero() {
        let cleaner = ApfsSnapshotCleaner::new(Box::new(NoSnapshots));
        let reporter = crate::progress::VerboseProgress::new();
        let result = cleaner
            .clean(true, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert_eq!(result.bytes_freed, 0);
    }

    #[test]
    fn clean_when_tmutil_missing_returns_zero() {
        let cleaner = ApfsSnapshotCleaner::new(Box::new(TmutilMissing));
        let reporter = crate::progress::VerboseProgress::new();
        let result = cleaner
            .clean(true, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert_eq!(result.bytes_freed, 0);
    }

    // ── primary_target ──────────────────────────────────────────────────────
    #[test]
    fn detect_primary_target_is_none_when_verbose() {
        let cleaner = ApfsSnapshotCleaner::new(Box::new(NoSnapshots));
        let _guard = crate::test_helpers::VerboseGuard::new();
        let result = cleaner.detect();
        // ApfsSnapshotCleaner operates on system snapshots, not a user directory
        assert!(
            result.primary_target.is_none(),
            "ApfsSnapshotCleaner has no primary target"
        );
    }

    #[test]
    fn parse_ignores_header_line() {
        let input = "Snapshots for disk /:\ncom.apple.TimeMachine.2026-05-10-120000.local\n";
        assert_eq!(
            parse_snapshot_names(input),
            vec!["com.apple.TimeMachine.2026-05-10-120000.local".to_string()]
        );
    }

    #[test]
    fn parse_header_only_returns_empty() {
        assert!(parse_snapshot_names("Snapshots for disk /:\n").is_empty());
    }

    #[test]
    fn snapshot_date_extracts_timestamp() {
        assert_eq!(
            snapshot_date("com.apple.TimeMachine.2026-05-10-120000.local"),
            Some("2026-05-10-120000".to_string())
        );
        assert_eq!(snapshot_date("Snapshots for disk /:"), None);
        assert_eq!(snapshot_date("com.apple.os.update-ABCDEF"), None);
    }

    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    type Calls = Arc<Mutex<Vec<Vec<String>>>>;

    struct Recording {
        calls: Calls,
        delete_status: i32,
    }
    impl CommandRunner for Recording {
        fn run(&self, _: &str, args: &[&str]) -> anyhow::Result<std::process::Output> {
            self.calls
                .lock()
                .unwrap()
                .push(args.iter().map(|s| s.to_string()).collect());
            if args.contains(&"listlocalsnapshots") {
                return Ok(ok_output(
                    b"Snapshots for disk /:\ncom.apple.TimeMachine.2026-05-10-120000.local\n",
                ));
            }
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(self.delete_status << 8),
                stdout: vec![],
                stderr: b"must be root".to_vec(),
            })
        }
        fn exists(&self, _: &str) -> bool {
            true
        }
    }

    struct ErrRunner;
    impl CommandRunner for ErrRunner {
        fn run(&self, _: &str, _: &[&str]) -> anyhow::Result<std::process::Output> {
            anyhow::bail!("failed to spawn `tmutil`")
        }
        fn exists(&self, _: &str) -> bool {
            true
        }
    }

    #[test]
    fn detect_returns_unavailable_when_tmutil_fails() {
        // tmutil exists but the command fails: snapshots cannot be measured,
        // so scan must say `unavailable`, not `not found`.
        let cleaner = ApfsSnapshotCleaner::new(Box::new(ErrRunner));
        let result = cleaner.detect();
        assert!(
            matches!(result.status, ScanStatus::Unavailable),
            "expected Unavailable, got {:?}",
            result.status
        );
        assert_eq!(
            result.reason.as_deref(),
            Some("tmutil listlocalsnapshots failed or timed out")
        );
    }

    #[test]
    fn delete_uses_date_and_reports_success() {
        let calls: Calls = Arc::new(Mutex::new(vec![]));
        let runner = Recording {
            calls: Arc::clone(&calls),
            delete_status: 0,
        };
        let cleaner = ApfsSnapshotCleaner::new(Box::new(runner));
        let names = vec!["com.apple.TimeMachine.2026-05-10-120000.local".to_string()];
        let report = cleaner.delete_snapshots(&names);
        assert_eq!(
            report,
            DeleteReport {
                deleted: 1,
                ..Default::default()
            }
        );
        assert_eq!(
            *calls.lock().unwrap(),
            vec![vec![
                "deletelocalsnapshots".to_string(),
                "2026-05-10-120000".to_string()
            ]]
        );
    }

    #[test]
    fn delete_failure_returns_sudo_hint_list() {
        let runner = Recording {
            calls: Arc::new(Mutex::new(vec![])),
            delete_status: 1,
        };
        let cleaner = ApfsSnapshotCleaner::new(Box::new(runner));
        let names = vec!["com.apple.TimeMachine.2026-05-10-120000.local".to_string()];
        let report = cleaner.delete_snapshots(&names);
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].0, "2026-05-10-120000");
        assert!(report.failed[0].1.contains("must be root"));
        assert!(report.unparsed_names.is_empty());
    }

    #[test]
    fn delete_runner_error_counts_as_failure() {
        let cleaner = ApfsSnapshotCleaner::new(Box::new(ErrRunner));
        let names = vec!["com.apple.TimeMachine.2026-05-10-120000.local".to_string()];
        let report = cleaner.delete_snapshots(&names);
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].0, "2026-05-10-120000");
        assert!(report.failed[0].1.contains("failed to spawn"));
    }

    #[test]
    fn delete_unparseable_name_is_reported_not_silently_skipped() {
        let calls: Calls = Arc::new(Mutex::new(vec![]));
        let runner = Recording {
            calls: Arc::clone(&calls),
            delete_status: 0,
        };
        let cleaner = ApfsSnapshotCleaner::new(Box::new(runner));
        let names = vec!["com.apple.os.update-ABCDEF".to_string()];
        let report = cleaner.delete_snapshots(&names);
        assert_eq!(report.unparsed_names, names);
        assert!(report.failed.is_empty());
        assert!(calls.lock().unwrap().is_empty());
    }

    /// Free-space probe that returns the scripted values in call order.
    fn scripted_free_space(
        values: Vec<Option<u64>>,
    ) -> (impl Fn() -> Option<u64> + Send + Sync, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let values = Mutex::new(values.into_iter());
        let counter = Arc::clone(&calls);
        let probe = move || {
            counter.fetch_add(1, Ordering::SeqCst);
            values.lock().unwrap().next().flatten()
        };
        (probe, calls)
    }

    #[test]
    fn clean_all_reports_free_space_delta_as_bytes_freed() {
        let runner = Recording {
            calls: Arc::new(Mutex::new(vec![])),
            delete_status: 0,
        };
        let (probe, _) = scripted_free_space(vec![Some(100), Some(350)]);
        let cleaner = ApfsSnapshotCleaner::new(Box::new(runner))
            .with_mode(SnapshotMode::Delete { all: true })
            .with_free_space(probe);
        let reporter = crate::progress::VerboseProgress::new();
        let result = cleaner
            .clean(false, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert_eq!(result.bytes_freed, 250);
    }

    #[test]
    fn clean_all_reports_zero_when_free_space_unavailable() {
        let runner = Recording {
            calls: Arc::new(Mutex::new(vec![])),
            delete_status: 0,
        };
        // Only the "after" reading failing must not be read as the whole disk being freed.
        let (probe, _) = scripted_free_space(vec![None, Some(350)]);
        let cleaner = ApfsSnapshotCleaner::new(Box::new(runner))
            .with_mode(SnapshotMode::Delete { all: true })
            .with_free_space(probe);
        let reporter = crate::progress::VerboseProgress::new();
        let result = cleaner
            .clean(false, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert_eq!(result.bytes_freed, 0);
    }

    struct Mixed;
    impl CommandRunner for Mixed {
        fn run(&self, _: &str, args: &[&str]) -> anyhow::Result<std::process::Output> {
            if args.contains(&"listlocalsnapshots") {
                return Ok(ok_output(
                    b"com.apple.TimeMachine.2026-05-10-120000.local\ncom.apple.TimeMachine.2026-05-11-120000.local\n",
                ));
            }
            let code = if args.contains(&"2026-05-10-120000") {
                0
            } else {
                1
            };
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(code << 8),
                stdout: vec![],
                stderr: vec![],
            })
        }
        fn exists(&self, _: &str) -> bool {
            true
        }
    }

    #[test]
    fn clean_all_failed_reports_zero_bytes_and_exit_code_1() {
        let runner = Recording {
            calls: Arc::new(Mutex::new(vec![])),
            delete_status: 1,
        };
        let (probe, _) = scripted_free_space(vec![Some(100), Some(500)]);
        let cleaner = ApfsSnapshotCleaner::new(Box::new(runner))
            .with_mode(SnapshotMode::Delete { all: true })
            .with_free_space(probe);
        let reporter = crate::progress::VerboseProgress::new();
        let result = cleaner
            .clean(false, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert_eq!(result.bytes_freed, 0);
        assert_eq!(result.skipped.len(), 1);
        assert_eq!(result.removal, Removal::Nothing);
        assert_eq!(result.exit_code(), 1);
    }

    #[test]
    fn clean_partial_success_reports_delta_and_skips_failed() {
        let (probe, _) = scripted_free_space(vec![Some(100), Some(400)]);
        let cleaner = ApfsSnapshotCleaner::new(Box::new(Mixed))
            .with_mode(SnapshotMode::Delete { all: true })
            .with_free_space(probe);
        let reporter = crate::progress::VerboseProgress::new();
        let result = cleaner
            .clean(false, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert_eq!(result.bytes_freed, 300);
        assert_eq!(result.skipped.len(), 1);
        // The date lives in the path; the reason reports what tmutil said.
        assert!(result.skipped[0].path.ends_with("2026-05-11-120000"));
        assert!(
            format!("{}", result.skipped[0].reason).contains("tmutil exited"),
            "{:?}",
            result.skipped[0].reason
        );
        assert_eq!(result.exit_code(), 0);
    }

    #[test]
    fn partial_success_with_a_zero_delta_still_reports_a_removal() {
        let (probe, _) = scripted_free_space(vec![Some(100), Some(100)]);
        let cleaner = ApfsSnapshotCleaner::new(Box::new(Mixed))
            .with_mode(SnapshotMode::Delete { all: true })
            .with_free_space(probe);
        let result = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions::default(),
            )
            .unwrap();
        assert_eq!(result.bytes_freed, 0);
        assert_eq!(result.skipped.len(), 1);
        assert_eq!(result.removal, Removal::Something);
    }

    #[test]
    fn parse_mixed_input_keeps_only_time_machine_lines() {
        let out = "Snapshots for disk /:\ncom.apple.TimeMachine.2026-05-10-120000.local\ncom.apple.os.update-ABC123\ncom.apple.TimeMachine.bogus.local\n";
        assert_eq!(
            parse_snapshot_names(out),
            vec!["com.apple.TimeMachine.2026-05-10-120000.local".to_string()]
        );
    }

    #[test]
    fn clean_dry_run_does_not_measure_free_space() {
        let runner = Recording {
            calls: Arc::new(Mutex::new(vec![])),
            delete_status: 0,
        };
        let (probe, probe_calls) = scripted_free_space(vec![Some(100), Some(350)]);
        let cleaner = ApfsSnapshotCleaner::new(Box::new(runner))
            .with_mode(SnapshotMode::Delete { all: true })
            .with_free_space(probe);
        let reporter = crate::progress::VerboseProgress::new();
        let result = cleaner
            .clean(true, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert_eq!(result.bytes_freed, 0);
        assert_eq!(probe_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn freed_bytes_is_free_space_delta() {
        assert_eq!(freed_bytes(100, 350), 250);
        assert_eq!(freed_bytes(350, 100), 0);
    }

    #[test]
    fn free_space_delta_treats_a_missing_reading_as_zero() {
        assert_eq!(free_space_delta(Some(100), Some(350)), 250);
        assert_eq!(
            free_space_delta(None, Some(350)),
            0,
            "missing before-reading"
        );
        assert_eq!(
            free_space_delta(Some(100), None),
            0,
            "missing after-reading"
        );
        assert_eq!(free_space_delta(None, None), 0);
    }

    #[test]
    fn sudo_hint_lists_each_failed_date() {
        let hint = sudo_hint(&["2026-05-10-120000".to_string()]);
        assert!(hint.contains("sudo tmutil deletelocalsnapshots 2026-05-10-120000"));
    }

    #[test]
    fn sudo_hint_lists_multiple_dates_on_separate_lines() {
        let hint = sudo_hint(&[
            "2026-05-10-120000".to_string(),
            "2026-05-11-120000".to_string(),
        ]);
        assert!(hint.contains("  sudo tmutil deletelocalsnapshots 2026-05-10-120000\n"));
        assert!(hint.contains("  sudo tmutil deletelocalsnapshots 2026-05-11-120000\n"));
    }

    #[test]
    fn all_flag_deletes_without_terminal() {
        let calls: Calls = Arc::new(Mutex::new(vec![]));
        let runner = Recording {
            calls: Arc::clone(&calls),
            delete_status: 0,
        };
        let cleaner = ApfsSnapshotCleaner::new(Box::new(runner))
            .with_mode(SnapshotMode::Delete { all: true });
        let reporter = crate::progress::VerboseProgress::new();
        // Non-TTY under `cargo test`: the deletion path must run, not the skip path.
        let result = cleaner
            .clean(false, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert_eq!(result.name, "apfs-snapshot");
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                vec!["listlocalsnapshots".to_string(), "/".to_string()],
                vec![
                    "deletelocalsnapshots".to_string(),
                    "2026-05-10-120000".to_string()
                ],
            ]
        );
    }

    #[test]
    fn all_flag_dry_run_never_calls_delete() {
        let calls: Calls = Arc::new(Mutex::new(vec![]));
        let runner = Recording {
            calls: Arc::clone(&calls),
            delete_status: 0,
        };
        let cleaner = ApfsSnapshotCleaner::new(Box::new(runner))
            .with_mode(SnapshotMode::Delete { all: true });
        let reporter = crate::progress::VerboseProgress::new();
        cleaner
            .clean(true, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert!(!calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.contains(&"deletelocalsnapshots".to_string())));
    }

    #[test]
    fn apfs_snapshot_is_never_auto_cleaned() {
        let cleaner = ApfsSnapshotCleaner::new(Box::new(NoSnapshots));
        assert!(!cleaner.auto_clean_allowed());
    }

    #[test]
    fn snapshot_date_rejects_out_of_range_parts() {
        for bad in [
            "com.apple.TimeMachine.2026-99-10-120000.local",
            "com.apple.TimeMachine.2026-12-99-120000.local",
            "com.apple.TimeMachine.2026-12-10-990000.local",
            "com.apple.TimeMachine.2026-12-10-126000.local",
            "com.apple.TimeMachine.2026-12-10-120060.local",
            "com.apple.TimeMachine.2026-00-10-120000.local",
            "com.apple.TimeMachine.2026-12-00-120000.local",
        ] {
            assert_eq!(snapshot_date(bad), None, "{bad}");
        }
    }

    #[test]
    fn snapshot_date_accepts_leap_day_and_bounds() {
        for good in [
            "com.apple.TimeMachine.2024-02-29-235959.local",
            "com.apple.TimeMachine.2026-01-01-000000.local",
            "com.apple.TimeMachine.2026-12-31-235959",
        ] {
            assert!(snapshot_date(good).is_some(), "{good}");
        }
    }

    #[test]
    fn delete_failure_keeps_reason_from_tmutil() {
        let runner = Recording {
            calls: Arc::new(Mutex::new(vec![])),
            delete_status: 1,
        };
        let cleaner = ApfsSnapshotCleaner::new(Box::new(runner));
        let names = vec!["com.apple.TimeMachine.2026-05-10-120000.local".to_string()];
        let report = cleaner.delete_snapshots(&names);
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].0, "2026-05-10-120000");
        assert!(
            report.failed[0].1.contains("must be root"),
            "{:?}",
            report.failed[0]
        );
    }

    #[test]
    fn delete_runner_error_keeps_the_error_as_reason() {
        let cleaner = ApfsSnapshotCleaner::new(Box::new(ErrRunner));
        let names = vec!["com.apple.TimeMachine.2026-05-10-120000.local".to_string()];
        let report = cleaner.delete_snapshots(&names);
        assert!(
            report.failed[0].1.contains("failed to spawn"),
            "{:?}",
            report.failed[0]
        );
    }

    #[test]
    fn clean_all_puts_tmutil_output_into_skipped_reason() {
        let runner = Recording {
            calls: Arc::new(Mutex::new(vec![])),
            delete_status: 1,
        };
        let (probe, _) = scripted_free_space(vec![Some(100), Some(100)]);
        let cleaner = ApfsSnapshotCleaner::new(Box::new(runner))
            .with_mode(SnapshotMode::Delete { all: true })
            .with_free_space(probe);
        let result = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions::default(),
            )
            .unwrap();
        assert_eq!(result.skipped.len(), 1);
        assert!(
            format!("{}", result.skipped[0].reason).contains("must be root"),
            "{:?}",
            result.skipped[0].reason
        );
        assert_eq!(result.exit_code(), 1);
    }

    #[test]
    fn parse_size_decimal_uses_tmutil_convention() {
        assert_eq!(parse_size_decimal("10GB"), Some(10_000_000_000));
        assert_eq!(parse_size_decimal("500MB"), Some(500_000_000));
        assert_eq!(parse_size_decimal("1KB"), Some(1_000));
        assert_eq!(parse_size_decimal("10gb"), Some(10_000_000_000));
        assert_eq!(parse_size_decimal("10GiB"), None, "binary units rejected");
        assert_eq!(parse_size_decimal("abc"), None);
    }

    #[test]
    fn urgency_validation_rejects_out_of_range() {
        assert!(validate_urgency(1));
        assert!(validate_urgency(2));
        assert!(validate_urgency(4));
        assert!(!validate_urgency(0));
        assert!(!validate_urgency(5));
    }

    #[test]
    fn thin_dry_run_never_calls_tmutil() {
        // A runner without any tmutil behavior errors on unexpected programs:
        // Ok(0-freed) proves dry-run made no tmutil call.
        let cleaner = ApfsSnapshotCleaner::new(Box::new(crate::test_helpers::MockRunner::new()))
            .with_mode(SnapshotMode::Thin {
                target_bytes: 10_000_000_000,
                urgency: 2,
            });
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner
            .clean(true, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert_eq!(result.bytes_freed, 0);
        assert!(!result.uses_trash);
    }

    #[test]
    fn thin_without_tmutil_skips_without_erroring() {
        let cleaner = ApfsSnapshotCleaner::new(Box::new(
            crate::test_helpers::MockRunner::new().with_not_found(),
        ))
        .with_mode(SnapshotMode::Thin {
            target_bytes: 10_000_000_000,
            urgency: 2,
        });
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner
            .clean(false, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert_eq!(result.bytes_freed, 0);
    }

    #[test]
    fn thin_reports_free_space_delta_without_going_negative() {
        // tmutil succeeds via the mock; free space "shrinks" (after < before):
        // the freed amount must saturate at 0, not wrap.
        let cleaner = ApfsSnapshotCleaner::new(Box::new(
            crate::test_helpers::MockRunner::new().with_success("tmutil"),
        ))
        .with_mode(SnapshotMode::Thin {
            target_bytes: 10_000_000_000,
            urgency: 2,
        })
        .with_free_space(|| None);
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner
            .clean(false, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert_eq!(result.bytes_freed, 0, "missing readings stay at 0");
        assert!(!result.uses_trash);
    }

    #[test]
    fn thin_rejects_urgency_outside_range() {
        let cleaner = ApfsSnapshotCleaner::new(Box::new(
            crate::test_helpers::MockRunner::new().with_success("tmutil"),
        ))
        .with_mode(SnapshotMode::Thin {
            target_bytes: 10_000_000_000,
            urgency: 5,
        });
        let reporter = crate::progress::DeepSuppressReporter;
        assert!(cleaner
            .clean(false, &reporter, &crate::cleaner::CleanOptions::default())
            .is_err());
    }

    #[test]
    fn parse_size_decimal_rejects_zero_negative_and_non_finite() {
        // A 0 target tells tmutil to thin everything: it must never parse.
        assert_eq!(parse_size_decimal("0GB"), None, "0GB would thin all");
        assert_eq!(parse_size_decimal("0.0GB"), None);
        assert_eq!(parse_size_decimal("-5GB"), None, "negative wraps to 0");
        assert_eq!(parse_size_decimal("-0GB"), None);
        assert_eq!(parse_size_decimal("infGB"), None, "non-finite target");
        assert_eq!(parse_size_decimal("nanGB"), None);
        // Product overflow saturates to u64::MAX = thin-everything.
        assert_eq!(
            parse_size_decimal("1e11GB"),
            None,
            "1e20 saturates to u64::MAX"
        );
        assert_eq!(parse_size_decimal("99999999999GB"), None);
        // Valid specs still parse.
        assert_eq!(parse_size_decimal("10GB"), Some(10_000_000_000));
        assert_eq!(parse_size_decimal("0.5GB"), Some(500_000_000));
    }

    #[test]
    fn parse_size_decimal_rejects_1e10_gb_product() {
        // 1e10GB -> 1e19: passes the old `>= u64::MAX` guard and casts to
        // 10 EB, a thin-everything target. No real thinning target is
        // remotely this large.
        assert_eq!(parse_size_decimal("1e10GB"), None);
    }

    #[test]
    fn parse_size_decimal_rejects_product_casting_just_below_u64_max() {
        // 18446744073.709549GB -> ~1.844674407370955e19, which casts to
        // u64::MAX - 2048: still absurd for a thinning target.
        assert_eq!(parse_size_decimal("18446744073.709549GB"), None);
    }

    #[test]
    fn parse_size_decimal_caps_products_at_one_pb() {
        // The cap is 1 PB (1e15 bytes): at or above is rejected; just below
        // still parses.
        assert_eq!(parse_size_decimal("1e6GB"), None, "1e15 (1 PB) is rejected");
        assert_eq!(
            parse_size_decimal("999999GB"),
            Some(999_999_000_000_000),
            "just under 1 PB still parses"
        );
    }

    #[test]
    fn thin_freed_stays_zero_when_before_reading_is_missing() {
        // free_space failing BEFORE the run and succeeding after must not
        // report the entire free space as freed.
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = AtomicUsize::new(0);
        let cleaner = ApfsSnapshotCleaner::new(Box::new(
            crate::test_helpers::MockRunner::new().with_success("tmutil"),
        ))
        .with_mode(SnapshotMode::Thin {
            target_bytes: 10_000_000_000,
            urgency: 2,
        })
        .with_free_space(move || {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                None // before: fs error
            } else {
                Some(500_000_000_000) // after: full free space
            }
        });
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner
            .clean(false, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert_eq!(
            result.bytes_freed, 0,
            "a missing before-reading must not report the free space as freed"
        );
    }

    #[test]
    fn thin_reports_zero_freed_when_tmutil_exits_nonzero() {
        // PBI 53 pin: a failed thinning must not be read as a successful run
        // whose before/after delta happens to be 0. The scripted probe would
        // report a 250-byte delta if the non-zero exit were not checked.
        let (probe, _) = scripted_free_space(vec![Some(100), Some(350)]);
        let cleaner = ApfsSnapshotCleaner::new(Box::new(
            crate::test_helpers::MockRunner::new().with_exit_code("tmutil", 1 << 8),
        ))
        .with_mode(SnapshotMode::Thin {
            target_bytes: 10_000_000_000,
            urgency: 2,
        })
        .with_free_space(probe);
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner
            .clean(false, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert_eq!(result.bytes_freed, 0, "a failed thinning reclaims nothing");
        assert!(!result.uses_trash);
    }

    #[test]
    fn clean_delete_skips_interactive_select_without_a_terminal() {
        // The per-cleaner non-TTY pin (PBI 99): on a non-TTY stdin the
        // shared select ritual skips the interactive path, so nothing is
        // deleted and the clean never hangs on a hidden prompt. The `--all`
        // bypass needs no terminal and stays as-is.
        if std::io::stdin().is_terminal() {
            // An interactive `cargo test` would otherwise hang on the prompt.
            return;
        }
        let cleaner = ApfsSnapshotCleaner::new(Box::new(
            crate::test_helpers::MockRunner::new()
                .with_stdout("tmutil", "com.apple.TimeMachine.2026-10-01-120000.local\n"),
        ))
        .with_mode(SnapshotMode::Delete { all: false });
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner
            .clean(false, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert_eq!(
            result.bytes_freed, 0,
            "non-terminal stdin must skip the interactive select"
        );
    }

    #[test]
    fn the_select_ritual_flows_through_the_shared_select_path() {
        // PBI 99: the select branch migrates to multi_select_or_skip - the
        // `--all` bypass and the defensive empty check after it stay as-is
        // (a different arm that legitimately keeps the line), so this pin
        // slices the select helper: the prompt must run through the shared
        // select path and dialoguer is never called directly.
        let src = include_str!("apfs_snapshot.rs");
        let start = src
            .find("fn interactive_select(")
            .expect("interactive_select is present");
        let end = src[start..]
            .find("/// Thins local snapshots")
            .map(|i| start + i)
            .unwrap_or(src.len());
        let body = &src[start..end];
        assert!(
            body.contains("multi_select"),
            "the select prompt must run through the shared select path"
        );
        assert!(
            !body.contains("dialoguer::"),
            "the cleaner must not call dialoguer directly (the port owns the prompt)"
        );
    }

    struct PromptDisableGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl PromptDisableGuard {
        fn new() -> Self {
            let lock = crate::context::TEST_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            crate::prompt::set_prompts_disabled(true);
            Self { _lock: lock }
        }
    }

    impl Drop for PromptDisableGuard {
        fn drop(&mut self) {
            crate::prompt::set_prompts_disabled(false);
        }
    }

    #[test]
    fn is_valid_snapshot_date_and_sudo_commands_validate_dates() {
        assert!(is_valid_snapshot_date("2026-05-10-120000"));
        assert!(!is_valid_snapshot_date("2026-99-10-120000"));
        assert!(!is_valid_snapshot_date("2026-05-10-120000; rm -rf /"));
        assert!(!is_valid_snapshot_date("bad"));

        let dates = vec![
            " 2026-05-10-120000 ".to_string(),
            "2026-05-10-120000; rm -rf /".to_string(),
            "2026-05-11-120000".to_string(),
        ];
        let cmds = sudo_commands(&dates);
        assert_eq!(
            cmds,
            vec![
                "sudo tmutil deletelocalsnapshots 2026-05-10-120000".to_string(),
                "sudo tmutil deletelocalsnapshots 2026-05-11-120000".to_string(),
            ]
        );
        let hint = sudo_hint(&dates);
        for cmd in &cmds {
            assert!(hint.contains(&format!("  {cmd}\n")), "{hint}");
        }
        assert!(!hint.contains("rm -rf"), "{hint}");
    }

    #[test]
    fn selectable_items_enumerates_snapshots() {
        let cleaner = ApfsSnapshotCleaner::new(Box::new(TwoSnapshots));
        assert!(cleaner.supports_item_selection());
        let items = cleaner.selectable_items().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "com.apple.TimeMachine.2026-05-10-120000.local");
        assert_eq!(items[0].label, "2026-05-10-120000");
        assert_eq!(items[0].size_bytes, None);
        assert!(items[0].default_selected);
        assert!(items[0].warning.is_some());
    }

    #[test]
    fn selected_items_clean_deletes_only_subset_and_respects_dry_run_and_empty() {
        struct RecordingTwoSnapshots {
            calls: Calls,
        }
        impl CommandRunner for RecordingTwoSnapshots {
            fn run(&self, _: &str, args: &[&str]) -> anyhow::Result<std::process::Output> {
                self.calls
                    .lock()
                    .unwrap()
                    .push(args.iter().map(|s| s.to_string()).collect());
                if args.contains(&"listlocalsnapshots") {
                    Ok(ok_output(
                        b"com.apple.TimeMachine.2026-05-10-120000.local\ncom.apple.TimeMachine.2026-05-11-120000.local\n",
                    ))
                } else {
                    Ok(ok_output(b""))
                }
            }
            fn exists(&self, _: &str) -> bool {
                true
            }
        }

        let calls: Calls = Arc::new(Mutex::new(vec![]));
        let (probe, _) = scripted_free_space(vec![Some(100), Some(350)]);
        let cleaner = ApfsSnapshotCleaner::new(Box::new(RecordingTwoSnapshots {
            calls: Arc::clone(&calls),
        }))
        .with_free_space(probe);

        let dry = cleaner
            .clean(
                true,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions {
                    selected_items: Some(vec![
                        "com.apple.TimeMachine.2026-05-11-120000.local".to_string()
                    ]),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(dry.bytes_freed, 0);

        let empty = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions {
                    selected_items: Some(vec![]),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(empty.bytes_freed, 0);
        assert!(!calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.contains(&"deletelocalsnapshots".to_string())));

        calls.lock().unwrap().clear();
        let real = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions {
                    selected_items: Some(vec![
                        "com.apple.TimeMachine.2026-05-11-120000.local".to_string()
                    ]),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(real.bytes_freed, 250);
        let recorded = calls.lock().unwrap();
        assert_eq!(
            *recorded,
            vec![
                vec!["listlocalsnapshots".to_string(), "/".to_string()],
                vec![
                    "deletelocalsnapshots".to_string(),
                    "2026-05-11-120000".to_string()
                ],
            ]
        );
    }

    #[test]
    fn web_confirmations_emits_urgency_4_only_for_thin_urgency_4() {
        let del = ApfsSnapshotCleaner::new(Box::new(NoSnapshots));
        assert!(del.web_confirmations(None, None).is_empty());

        let thin2 = ApfsSnapshotCleaner::new(Box::new(NoSnapshots)).with_mode(SnapshotMode::Thin {
            target_bytes: 1_000,
            urgency: 2,
        });
        assert!(thin2.web_confirmations(None, None).is_empty());

        let thin4 = ApfsSnapshotCleaner::new(Box::new(NoSnapshots)).with_mode(SnapshotMode::Thin {
            target_bytes: 1_000,
            urgency: 4,
        });
        let reqs = thin4.web_confirmations(None, None);
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].id, "apfs_snapshot_urgency_4");
        assert_eq!(reqs[0].target, "apfs-snapshot");
    }

    #[test]
    fn thin_urgency_4_requires_web_approval_when_non_interactive() {
        let _guard = PromptDisableGuard::new();
        let calls: Calls = Arc::new(Mutex::new(vec![]));
        let (probe, _) = scripted_free_space(vec![Some(100), Some(350)]);
        let cleaner = ApfsSnapshotCleaner::new(Box::new(Recording {
            calls: Arc::clone(&calls),
            delete_status: 0,
        }))
        .with_mode(SnapshotMode::Thin {
            target_bytes: 1_000,
            urgency: 4,
        })
        .with_free_space(probe);

        let refused = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions::default(),
            )
            .unwrap();
        assert_eq!(refused.bytes_freed, 0);
        assert!(calls.lock().unwrap().is_empty());

        let approved = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions {
                    approved_confirmations: vec!["apfs_snapshot_urgency_4".to_string()],
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(approved.bytes_freed, 250);
        assert_eq!(
            *calls.lock().unwrap(),
            vec![vec![
                "thinlocalsnapshots".to_string(),
                "/".to_string(),
                "1000".to_string(),
                "4".to_string()
            ]]
        );
    }
}
