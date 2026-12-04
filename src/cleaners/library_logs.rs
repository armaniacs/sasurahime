use crate::cleaner::{CleanResult, Cleaner, ScanResult, ScanStatus, SelectableItem};
use crate::command::CommandRunner;
use crate::format::dir_size;
use crate::progress::ProgressReporter;
use anyhow::Result;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone)]
pub struct LogEntry {
    pub path: PathBuf,
    pub size: u64,
    pub last_modified: SystemTime,
    pub reasons: Vec<DeleteReason>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DeleteReason {
    Oversized { bytes: u64 },
    Stale { days: u64 },
}

pub const SKIP_DIRS: &[&str] = &["CrashReporter", "DiagnosticReports"];
pub const DEFAULT_KEEP_DAYS: u64 = 90;
pub const DEFAULT_SIZE_THRESHOLD: u64 = 100 * 1024 * 1024;

pub struct LibraryLogsCleaner {
    pub home: PathBuf,
    pub keep_days: u64,
    pub size_threshold: u64,
    pub runner: Box<dyn CommandRunner>,
}

fn entry_last_modified(path: &Path) -> Option<SystemTime> {
    let meta = fs::symlink_metadata(path).ok()?;
    let mtime = meta.modified().ok()?;
    let now = SystemTime::now();
    Some(if mtime > now { now } else { mtime })
}

fn classify_entry(
    _path: &Path,
    size: u64,
    last_modified: SystemTime,
    keep_days: u64,
    size_threshold: u64,
) -> Vec<DeleteReason> {
    let mut reasons = Vec::new();
    if size > size_threshold {
        reasons.push(DeleteReason::Oversized { bytes: size });
    }
    if let Ok(diff) = SystemTime::now().duration_since(last_modified) {
        let days = diff.as_secs() / 86400;
        if days >= keep_days {
            reasons.push(DeleteReason::Stale { days });
        }
    }
    reasons
}

fn scan_logs(dir: &Path, keep_days: u64, size_threshold: u64) -> Vec<LogEntry> {
    let dir = if dir.exists() { dir } else { return vec![] };
    let read = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => return vec![],
    };
    let mut entries = Vec::new();
    for entry in read.flatten() {
        let path = entry.path();
        let file_name = match path.file_name().and_then(|n| n.to_str()) {
            Some(n) => n.to_string(),
            None => continue,
        };
        if file_name.starts_with('.') {
            continue;
        }
        if SKIP_DIRS.contains(&file_name.as_str()) {
            continue;
        }
        let size = dir_size(&path);
        if size == 0 {
            continue;
        }
        let last_modified = match entry_last_modified(&path) {
            Some(t) => t,
            None => continue,
        };
        let reasons = classify_entry(&path, size, last_modified, keep_days, size_threshold);
        if reasons.is_empty() {
            continue;
        }
        entries.push(LogEntry {
            path,
            size,
            last_modified,
            reasons,
        });
    }
    entries
}

// ── Constructor ──

impl LibraryLogsCleaner {
    pub fn new(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self {
            home: home.to_path_buf(),
            keep_days: DEFAULT_KEEP_DAYS,
            size_threshold: DEFAULT_SIZE_THRESHOLD,
            runner,
        }
    }

    fn logs_dir(&self) -> PathBuf {
        self.home.join("Library/Logs")
    }

    pub(crate) fn scan(&self) -> Vec<LogEntry> {
        scan_logs(&self.logs_dir(), self.keep_days, self.size_threshold)
    }

    /// The one dry-run tag printer shared by `clean` and `clean_with_opts`.
    fn reason_tags(reasons: &[DeleteReason]) -> Vec<String> {
        reasons
            .iter()
            .map(|r| match r {
                DeleteReason::Oversized { bytes } => {
                    format!("large {}", crate::format::format_bytes(*bytes))
                }
                DeleteReason::Stale { days } => format!("stale {}d", days),
            })
            .collect()
    }

    fn print_dry_run(&self, entries: &[LogEntry]) {
        println!(
            "[library-logs] dry-run: {} cleanable entries",
            entries.len()
        );
        for e in entries {
            let tags: Vec<String> = e
                .reasons
                .iter()
                .map(|r| match r {
                    DeleteReason::Oversized { bytes } => {
                        format!("large {}", crate::format::format_bytes(*bytes))
                    }
                    DeleteReason::Stale { days } => format!("stale {}d", days),
                })
                .collect();
            println!(
                "  would remove: {}  [{}]",
                e.path.display(),
                tags.join(", ")
            );
        }
    }

    /// The one delete loop shared by `clean` and `clean_with_opts`. ORs the
    /// seam-resolved trash truth across every deletion and records every
    /// failure (skippable or fatal) into the skipped channel instead of
    /// aborting the run. The loop itself lives in the shared
    /// `crate::trash::delete_entries`.
    fn delete_entries(
        &self,
        entries: &[LogEntry],
        reporter: &dyn ProgressReporter,
        mode: crate::trash::TrashMode,
        remeasure: bool,
    ) -> Result<CleanResult> {
        // PBI 97: freed is the delete-time dir_size (the interactive select
        // can wait unbounded), so the select path re-measures right before
        // the deletion (`remeasure = true`). The `--all` branch has no
        // select window between the scan and this loop, so it passes
        // `remeasure = false` and reuses the fresh scan-time size instead of
        // paying a redundant second walk per entry. The ledger keeps its
        // caller-owned size contract (it never re-walks a path).
        let items: Vec<(std::path::PathBuf, u64)> = entries
            .iter()
            .map(|e| {
                let size = if remeasure {
                    crate::format::dir_size(&e.path)
                } else {
                    e.size
                };
                (e.path.clone(), size)
            })
            .collect();
        Ok(crate::trash::delete_entries(
            self.name(),
            self.runner.as_ref(),
            reporter,
            mode,
            &items,
        ))
    }
}

// ── Cleaner trait ──

impl Cleaner for LibraryLogsCleaner {
    fn risk(&self) -> crate::cleaner::Risk {
        crate::cleaner::Risk::Safe
    }

    fn interactive_gated(&self) -> bool {
        // The interactive select below is the only prompt this cleaner has:
        // without `opts.all` (what `--yes` runs) a non-TTY run skips here.
        // Declared so run_auto names it in the skipped-targets notice
        // (PBI 60).
        true
    }

    fn name(&self) -> &'static str {
        "library-logs"
    }

    fn detect(&self) -> ScanResult {
        let dir = self.logs_dir();
        if !dir.exists() {
            return ScanResult::new(self.name(), ScanStatus::NotFound);
        }
        let entries = self.scan();
        let total: u64 = entries.iter().map(|e| e.size).sum();
        let mut r = ScanResult::new(
            self.name(),
            if total > 0 {
                ScanStatus::Pruneable(total)
            } else {
                ScanStatus::Clean
            },
        );
        if crate::context::is_verbose() {
            r = r.with_target(self.logs_dir().to_string_lossy().to_string());
        }
        r
    }

    /// One body for both entry points. `opts.all` switches between the
    /// interactive selection and the non-interactive process-everything run.
    /// The global `older_than_days` combines with the cleaner's own recency
    /// heuristic (the stricter wins: the LARGER day count) and `opts.trash_mode`
    /// is the resolved deletion mode.
    fn supports_item_selection(&self) -> bool {
        true
    }

    fn selectable_items(&self) -> Result<Vec<SelectableItem>> {
        Ok(self
            .scan()
            .into_iter()
            .filter_map(|e| {
                let file_name = e.path.file_name()?.to_str()?.to_string();
                let detail = Self::reason_tags(&e.reasons).join(", ");
                Some(SelectableItem {
                    id: file_name.clone(),
                    label: file_name,
                    detail: Some(detail),
                    size_bytes: Some(e.size),
                    default_selected: true,
                    running: false,
                    warning: None,
                })
            })
            .collect())
    }

    fn clean(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        opts: &crate::cleaner::CleanOptions,
    ) -> Result<CleanResult> {
        let dir = self.logs_dir();
        if !dir.exists() {
            return Ok(CleanResult::empty(self.name()));
        }

        // Stricter wins: a global older-than filter raises the day floor.
        let keep_days = opts
            .older_than_days
            .map_or(self.keep_days, |days| self.keep_days.max(u64::from(days)));

        let entries = scan_logs(&dir, keep_days, self.size_threshold);

        if let Some(ref ids) = opts.selected_items {
            if ids.is_empty() {
                return Ok(CleanResult::empty(self.name()));
            }
            let selected: Vec<LogEntry> = entries
                .into_iter()
                .filter(|e| {
                    e.path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| ids.iter().any(|id| id == n))
                })
                .collect();
            if selected.is_empty() {
                return Ok(CleanResult::empty(self.name()));
            }
            if dry_run {
                // The trash claim matches what the
                // ledger run below would resolve from opts.trash_mode.
                let bytes_freed = selected.iter().map(|e| e.size).sum();
                return Ok(CleanResult::freed(
                    self.name(),
                    bytes_freed,
                    opts.trash_mode == crate::trash::TrashMode::Trash,
                ));
            }
            return self.delete_entries(&selected, reporter, opts.trash_mode, true);
        }
        if entries.is_empty() {
            println!("[library-logs] nothing to clean");
            return Ok(CleanResult::empty(self.name()));
        }

        if dry_run {
            self.print_dry_run(&entries);
            // The plan's bytes ride the result for the
            // web/GUI previews; the trash claim matches the ledger run
            // (delete_entries with opts.trash_mode).
            let items: Vec<(std::path::PathBuf, u64)> =
                entries.iter().map(|e| (e.path.clone(), e.size)).collect();
            return Ok(crate::trash::planned_result(
                self.name(),
                &items,
                opts.trash_mode == crate::trash::TrashMode::Trash,
            ));
        }

        let mode = opts.trash_mode;

        if opts.all {
            // Non-interactive run: process every scanned entry. No select
            // window sits between the scan above and this loop, so the
            // scan-time sizes are passed through (remeasure = false).
            self.delete_entries(&entries, reporter, mode, false)
        } else {
            // The interactive select is the only prompt this cleaner has:
            // multi_select_or_skip owns both skips - the port's non-TTY
            // remedy and the empty-selection skip - so the clean skips
            // instead of hanging on a hidden prompt. The `--all` branch
            // above needs no terminal at all.
            let Some(selected) = self.interactive_select(reporter, &entries)? else {
                return Ok(CleanResult::empty(self.name()));
            };
            let result = self.delete_entries(&selected, reporter, mode, true)?;
            println!(
                "[library-logs] total freed: {}",
                crate::format::format_bytes(result.bytes_freed)
            );
            Ok(result)
        }
    }
}

// ── Interactive selection ──

impl LibraryLogsCleaner {
    fn interactive_select(
        &self,
        reporter: &dyn ProgressReporter,
        entries: &[LogEntry],
    ) -> Result<Option<Vec<LogEntry>>> {
        let items: Vec<String> = entries
            .iter()
            .map(|e| {
                let name = e.path.file_name().and_then(|n| n.to_str()).unwrap_or("?");
                let tags: Vec<String> = e
                    .reasons
                    .iter()
                    .map(|r| match r {
                        DeleteReason::Oversized { bytes } => {
                            format!("large {}", crate::format::format_bytes(*bytes))
                        }
                        DeleteReason::Stale { days } => format!("stale {}d", days),
                    })
                    .collect();
                format!(
                    "{:<24}  {}  [{}]",
                    name,
                    crate::format::format_bytes(e.size),
                    tags.join(", ")
                )
            })
            .collect();

        let defaults: Vec<bool> = vec![true; entries.len()];

        println!("\nCleanable log directories in ~/Library/Logs/:\n");
        let picks =
            crate::prompt::multi_select_or_skip("library-logs", reporter, None, &items, &defaults)?;
        Ok(picks.map(|selections| selections.into_iter().map(|i| entries[i].clone()).collect()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::set_mtime;
    use std::fs;
    use std::io::IsTerminal;
    use std::time::Duration;
    use tempfile::TempDir;

    fn logs_dir(tmp: &TempDir) -> PathBuf {
        let d = tmp.path().join("Library/Logs");
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn oversized_entry_triggers_large_reason() {
        let tmp = TempDir::new().unwrap();
        let logs = logs_dir(&tmp);
        let f = logs.join("crash.log");
        fs::write(&f, b"xx").unwrap();
        let results = scan_logs(&logs, DEFAULT_KEEP_DAYS, 1);
        let entry = results.iter().find(|e| e.path == f).unwrap();
        assert!(entry
            .reasons
            .iter()
            .any(|r| matches!(r, DeleteReason::Oversized { .. })));
    }

    #[test]
    fn stale_entry_triggers_stale_reason() {
        let tmp = TempDir::new().unwrap();
        let logs = logs_dir(&tmp);
        let f = logs.join("old.log");
        fs::write(&f, b"xx").unwrap();
        let past = SystemTime::now() - Duration::from_secs(200 * 86400);
        set_mtime(&f, past);
        let results = scan_logs(&logs, 90, u64::MAX);
        let entry = results.iter().find(|e| e.path == f).unwrap();
        assert!(entry
            .reasons
            .iter()
            .any(|r| matches!(r, DeleteReason::Stale { days: 200 })));
    }

    #[test]
    fn entry_under_threshold_has_no_reason() {
        let tmp = TempDir::new().unwrap();
        let logs = logs_dir(&tmp);
        fs::write(logs.join("small.log"), b"tiny").unwrap();
        let results = scan_logs(&logs, 9999, u64::MAX);
        assert!(results.is_empty());
    }

    #[test]
    fn skip_dirs_excluded() {
        let tmp = TempDir::new().unwrap();
        let logs = logs_dir(&tmp);
        for name in &["CrashReporter", "DiagnosticReports"] {
            let d = logs.join(name);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("crash.log"), b"xx").unwrap();
        }
        let results = scan_logs(&logs, DEFAULT_KEEP_DAYS, 1);
        assert!(results.is_empty());
    }

    #[test]
    fn dot_entries_excluded() {
        let tmp = TempDir::new().unwrap();
        let logs = logs_dir(&tmp);
        fs::write(logs.join(".hidden"), b"data").unwrap();
        let results = scan_logs(&logs, DEFAULT_KEEP_DAYS, 1);
        assert!(results.is_empty());
    }

    #[test]
    fn future_mtime_does_not_trigger_stale() {
        let tmp = TempDir::new().unwrap();
        let logs = logs_dir(&tmp);
        let f = logs.join("future.log");
        fs::write(&f, b"xx").unwrap();
        let future = SystemTime::now() + Duration::from_secs(3600);
        set_mtime(&f, future);
        let results = scan_logs(&logs, 1, u64::MAX);
        assert!(results.is_empty(), "future mtime must not trigger stale");
    }

    #[test]
    fn classify_entry_oversized_only() {
        let reasons = classify_entry(Path::new("/tmp"), 200, SystemTime::now(), 90, 100);
        assert!(reasons.contains(&DeleteReason::Oversized { bytes: 200 }));
        assert!(!reasons
            .iter()
            .any(|r| matches!(r, DeleteReason::Stale { .. })));
    }

    #[test]
    fn classify_entry_stale_only() {
        let old = SystemTime::now() - Duration::from_secs(100 * 86400);
        let reasons = classify_entry(Path::new("/tmp"), 1, old, 90, u64::MAX);
        assert!(reasons
            .iter()
            .any(|r| matches!(r, DeleteReason::Stale { days: 100 })));
    }

    #[test]
    fn classify_entry_no_reasons() {
        let reasons = classify_entry(Path::new("/tmp"), 1, SystemTime::now(), 90, u64::MAX);
        assert!(reasons.is_empty());
    }

    #[test]
    fn scan_missing_dir_returns_empty() {
        let tmp = TempDir::new().unwrap();
        let results = scan_logs(tmp.path().join("nonexistent").as_ref(), 90, 100);
        assert!(results.is_empty());
    }

    #[test]
    fn zero_size_entry_skipped() {
        let tmp = TempDir::new().unwrap();
        let logs = logs_dir(&tmp);
        let f = logs.join("empty.log");
        fs::write(&f, b"").unwrap();
        let results = scan_logs(&logs, 1, 1);
        assert!(results.is_empty(), "zero-size entry should be skipped");
    }

    #[test]
    fn clean_all_via_opts_processes_all_entries() {
        // The default opts carry the Trash mode, so the claim is only
        // deterministic when the run actually deletes (in a TCC-restricted
        // sandbox the Trash move is denied and every deletion comes back
        // skipped, which is what the assertion then checks).
        let tmp = TempDir::new().unwrap();
        let logs = logs_dir(&tmp);
        fs::write(logs.join("test.log"), b"x").unwrap();
        let past = SystemTime::now() - Duration::from_secs(200 * 86400);
        set_mtime(&logs.join("test.log"), past);

        let runner = crate::test_helpers::MockRunner::new().with_success("chflags");
        let cleaner = LibraryLogsCleaner::new(tmp.path(), Box::new(runner));
        let opts = crate::cleaner::CleanOptions {
            all: true,
            ..Default::default()
        };
        let result = cleaner
            .clean(false, &crate::progress::DeepSuppressReporter, &opts)
            .unwrap();
        assert!(
            result.bytes_freed > 0,
            "clean_with_opts(all=true) should process all entries"
        );
        assert!(result.uses_trash, "LibraryLogsCleaner should use trash");
    }

    #[test]
    fn clean_via_trait_processes_entries_with_interactive() {
        let tmp = TempDir::new().unwrap();
        let logs = logs_dir(&tmp);
        fs::write(logs.join("big.log"), b"x".repeat(200)).unwrap();
        let runner = crate::test_helpers::MockRunner::new().with_success("chflags");
        let cleaner = LibraryLogsCleaner::new(tmp.path(), Box::new(runner));
        let result = cleaner
            .clean(
                true,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions::default(),
            )
            .unwrap();
        // dry run should succeed without interactive prompt
        assert_eq!(result.bytes_freed, 0);
    }

    #[test]
    fn clean_all_via_opts_merges_older_than_days_stricter_wins() {
        let tmp = TempDir::new().unwrap();
        let logs = logs_dir(&tmp);
        fs::write(logs.join("aged.log"), b"x").unwrap();
        let past = SystemTime::now() - Duration::from_secs(200 * 86400);
        set_mtime(&logs.join("aged.log"), past);

        let runner = crate::test_helpers::MockRunner::new().with_success("chflags");
        let cleaner = LibraryLogsCleaner::new(tmp.path(), Box::new(runner));
        // Cleaner heuristic: 90 days; global filter: 300 days. The stricter
        // wins (the LARGER day count), so a 200d entry must be kept.
        let opts = crate::cleaner::CleanOptions {
            all: true,
            older_than_days: Some(300),
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let result = cleaner
            .clean(false, &crate::progress::DeepSuppressReporter, &opts)
            .unwrap();
        assert_eq!(
            result.bytes_freed, 0,
            "a 200d entry is younger than the merged 300d floor"
        );
        assert!(
            logs.join("aged.log").exists(),
            "an entry younger than the stricter floor must be kept"
        );
    }

    #[test]
    fn clean_all_via_opts_honors_pinned_trash_mode() {
        let tmp = TempDir::new().unwrap();
        let logs = logs_dir(&tmp);
        fs::write(logs.join("aged.log"), b"x").unwrap();
        let past = SystemTime::now() - Duration::from_secs(200 * 86400);
        set_mtime(&logs.join("aged.log"), past);

        let runner = crate::test_helpers::MockRunner::new().with_success("chflags");
        let cleaner = LibraryLogsCleaner::new(tmp.path(), Box::new(runner));
        let opts = crate::cleaner::CleanOptions {
            all: true,
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let result = cleaner
            .clean(false, &crate::progress::DeepSuppressReporter, &opts)
            .unwrap();
        assert!(result.bytes_freed > 0, "the pinned mode still deletes");
        assert!(
            !result.uses_trash,
            "a pinned Permanent mode must never claim trash"
        );
        assert!(
            !logs.join("aged.log").exists(),
            "the pinned mode decides the deletion"
        );
    }

    #[test]
    fn clean_skips_interactive_select_without_a_terminal() {
        if std::io::stdin().is_terminal() {
            // An interactive `cargo test` would otherwise hang on the prompt.
            return;
        }
        let tmp = TempDir::new().unwrap();
        let logs = logs_dir(&tmp);
        fs::write(logs.join("aged.log"), b"x").unwrap();
        let past = SystemTime::now() - Duration::from_secs(200 * 86400);
        set_mtime(&logs.join("aged.log"), past);

        let runner = crate::test_helpers::MockRunner::new().with_success("chflags");
        let cleaner = LibraryLogsCleaner::new(tmp.path(), Box::new(runner));
        let result = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions::default(),
            )
            .unwrap();
        assert_eq!(
            result.bytes_freed, 0,
            "non-terminal stdin must skip the interactive select"
        );
        assert!(
            logs.join("aged.log").exists(),
            "nothing is deleted without a terminal"
        );
    }

    #[test]
    fn delete_entries_freed_is_remeasured_after_the_scan_drifts() {
        // PBI 97 drift pin: freed must be the delete-time dir_size. The
        // interactive select can wait on a human for unbounded time, so
        // writes that land between the scan and the deletion (logs grow
        // and rotate while the screen is being read) must be reflected;
        // LogEntry.size is the scan-time value.
        let tmp = TempDir::new().unwrap();
        let logs = logs_dir(&tmp);
        let app = logs.join("com.example.app");
        fs::create_dir_all(app.join("logs")).unwrap();
        fs::write(app.join("logs/a.log"), vec![1u8; 20_000]).unwrap();
        let runner = crate::test_helpers::MockRunner::new().with_success("chflags");
        let cleaner = LibraryLogsCleaner::new(tmp.path(), Box::new(runner));
        let entries = scan_logs(&logs, DEFAULT_KEEP_DAYS, 1);
        assert_eq!(entries.len(), 1, "fixture: one log dir entry");
        let scan_time_size = entries[0].size;

        // The log dir grows inside a subdirectory: the top-level mtime is
        // untouched, the same fixture shape the PBI 93 drift pins use for
        // the persistent cache drift.
        fs::write(app.join("logs/b.log"), vec![1u8; 4096]).unwrap();
        let drifted = dir_size(&app);
        assert!(
            drifted > scan_time_size,
            "fixture: the log dir must have grown after the scan ({drifted} <= {scan_time_size})"
        );

        let r = cleaner
            .delete_entries(
                &entries,
                &crate::progress::DeepSuppressReporter,
                crate::trash::TrashMode::Permanent,
                true,
            )
            .unwrap();
        assert!(!app.exists());
        assert_eq!(
            r.bytes_freed, drifted,
            "freed must be the delete-time measurement, not the scan-time size"
        );
        assert!(r.skipped.is_empty());
    }

    #[test]
    fn selectable_items_and_selected_clean_respect_subset() {
        let tmp = TempDir::new().unwrap();
        let logs = logs_dir(&tmp);
        let a = logs.join("old-a.log");
        let b = logs.join("old-b.log");
        fs::write(&a, vec![1u8; 1024]).unwrap();
        fs::write(&b, vec![2u8; 2048]).unwrap();
        let past = SystemTime::now() - Duration::from_secs(200 * 86400);
        set_mtime(&a, past);
        set_mtime(&b, past);

        let expected_a = crate::format::dir_size(&a);
        let cl = LibraryLogsCleaner::new(
            tmp.path(),
            Box::new(crate::test_helpers::MockRunner::new().with_success("chflags")),
        );
        assert!(cl.supports_item_selection());
        let items = cl.selectable_items().unwrap();
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|i| i.default_selected));

        let opts = crate::cleaner::CleanOptions {
            selected_items: Some(vec!["old-a.log".into()]),
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let dry = cl
            .clean(true, &crate::progress::DeepSuppressReporter, &opts)
            .unwrap();
        assert_eq!(dry.bytes_freed, expected_a);
        assert!(a.exists() && b.exists());

        let res = cl
            .clean(false, &crate::progress::DeepSuppressReporter, &opts)
            .unwrap();
        assert_eq!(res.bytes_freed, expected_a);
        assert!(!a.exists());
        assert!(b.exists());

        let empty_opts = crate::cleaner::CleanOptions {
            selected_items: Some(vec![]),
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let empty = cl
            .clean(false, &crate::progress::DeepSuppressReporter, &empty_opts)
            .unwrap();
        assert_eq!(empty.bytes_freed, 0);
        assert!(b.exists());
    }
}
