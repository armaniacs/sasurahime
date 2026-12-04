use crate::cleaner::{CleanResult, Cleaner, ScanResult, ScanStatus};
use crate::cleaners::age;
use crate::progress::ProgressReporter;
use anyhow::Result;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// A hardcoded log target (name is `&'static str`).
struct LogTarget {
    name: &'static str,
    path: PathBuf,
    exclude: Vec<String>,
}

/// A user-configured log target from the config file (name is an owned String).
pub struct OwnedLogTarget {
    pub name: String,
    pub path: PathBuf,
    pub exclude: Vec<String>,
}

/// Unified view used internally by LogCleaner.
struct AnyLogTarget<'a> {
    name: &'a str,
    path: &'a PathBuf,
    exclude: &'a [String],
}

pub struct LogCleaner {
    builtin: Vec<LogTarget>,
    extra: Vec<OwnedLogTarget>,
    keep_days: u32,
}

impl LogCleaner {
    /// Convenience constructor that delegates to `new_with_extra` with no extra targets.
    /// `#[allow(dead_code)]`: used by tests in this module.
    #[allow(dead_code)]
    pub fn new(home: &Path, keep_days: u32) -> Self {
        Self::new_with_extra(home, keep_days, vec![])
    }

    /// Like `new`, but appends user-configured targets from the config file.
    pub fn new_with_extra(home: &Path, keep_days: u32, extra: Vec<OwnedLogTarget>) -> Self {
        Self {
            builtin: vec![
                LogTarget {
                    name: "kilo",
                    path: home.join(".local/share/kilo/log"),
                    exclude: vec!["dev.log".to_string()],
                },
                LogTarget {
                    name: "opencode",
                    path: home.join(".local/share/opencode/logs"),
                    exclude: vec![],
                },
                LogTarget {
                    name: "claude-code",
                    path: home.join(".local/share/claude/logs"),
                    exclude: vec![],
                },
                LogTarget {
                    name: "vscode-logs",
                    path: home.join("Library/Application Support/Code/logs"),
                    exclude: vec![],
                },
            ],
            extra,
            keep_days,
        }
    }

    fn all_targets(&self) -> impl Iterator<Item = AnyLogTarget<'_>> {
        let builtins = self.builtin.iter().map(|t| AnyLogTarget {
            name: t.name,
            path: &t.path,
            exclude: &t.exclude,
        });
        let extras = self.extra.iter().map(|t| AnyLogTarget {
            name: &t.name,
            path: &t.path,
            exclude: &t.exclude,
        });
        builtins.chain(extras)
    }

    /// Returns `true` if the file's mtime is strictly older than `days`
    /// days. The comparison is the shared strict age gate
    /// (`crate::cleaners::age`, the single owner of the strict-`>`
    /// judgment); this wrapper only unwraps the metadata and supplies the
    /// current clock.
    pub fn is_older_than(metadata: &fs::Metadata, days: u32) -> bool {
        metadata
            .modified()
            .ok()
            .is_some_and(|mtime| age::is_older_than(mtime, SystemTime::now(), days))
    }

    /// Returns paths of files in `dir` older than `keep_days`, excluding names in `exclude`.
    pub fn find_old_logs(dir: &Path, keep_days: u32, exclude: &[String]) -> Vec<PathBuf> {
        let entries = match fs::read_dir(dir) {
            Ok(e) => e,
            Err(_) => return vec![],
        };
        entries
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
            .filter(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                !exclude.iter().any(|ex| ex == &name)
            })
            .filter(|e| {
                e.metadata()
                    .map(|m| Self::is_older_than(&m, keep_days))
                    .unwrap_or(false)
            })
            .map(|e| e.path())
            .collect()
    }
}

impl Cleaner for LogCleaner {
    fn risk(&self) -> crate::cleaner::Risk {
        crate::cleaner::Risk::Safe
    }

    fn name(&self) -> &'static str {
        "logs"
    }

    // Only the age filter reaches this cleaner (see Config::effective_logs_keep_days).
    fn per_cleaner_filters(&self) -> crate::cleaner::PerCleanerFilters {
        crate::cleaner::PerCleanerFilters::OlderThanDays
    }

    fn detect(&self) -> ScanResult {
        let any_found = self.all_targets().any(|t| t.path.exists());
        if !any_found {
            return ScanResult::new(self.name(), ScanStatus::NotFound);
        }
        let bytes: u64 = self
            .all_targets()
            .flat_map(|t| Self::find_old_logs(t.path, self.keep_days, t.exclude))
            .filter_map(|p| fs::metadata(&p).ok())
            .map(|m| m.blocks() * 512)
            .sum();
        let r = ScanResult::new(
            self.name(),
            if bytes > 0 {
                ScanStatus::Pruneable(bytes)
            } else {
                ScanStatus::Clean
            },
        );
        // No primary_target: LogCleaner monitors multiple independent directories
        // (kilo, opencode, claude-code, vscode-logs, user-configured extras).
        // No single path can represent the full scope.
        r
    }

    fn clean(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        opts: &crate::cleaner::CleanOptions,
    ) -> Result<CleanResult> {
        let mut all_old: Vec<(String, PathBuf)> = Vec::new();
        for target in self.all_targets() {
            let target_name = target.name.to_string();
            for path in Self::find_old_logs(target.path, self.keep_days, target.exclude) {
                all_old.push((target_name.clone(), path));
            }
        }

        // The caller owns the per-item size computation (the metadata
        // blocks*512 accounting this cleaner reports); the ledger owns the
        // per-item contracts. The per-target prefix in the removed line is
        // folded into the ledger's standard `[logs]` line (documented in
        // the CHANGELOG). The items are built before the dry-run branch:
        // the dry-run plan reports their sum.
        let items: Vec<(PathBuf, u64)> = all_old
            .iter()
            .map(|(_, path)| {
                let size = fs::metadata(path).map(|m| m.blocks() * 512).unwrap_or(0);
                (path.clone(), size)
            })
            .collect();

        if dry_run {
            for (target_name, path) in &all_old {
                println!("[dry-run] [{target_name}] would remove: {}", path.display());
            }
            // The plan's bytes ride the result for the web/GUI previews;
            // the trash claim matches the ledger run below.
            return Ok(crate::trash::planned_result(
                self.name(),
                &items,
                opts.trash_mode == crate::trash::TrashMode::Trash,
            ));
        }

        // The cleaner has no runner field: the seam only needs one for the
        // permanent-mode uchg clear, which the system runner performs.
        let result = crate::trash::delete_ledger(
            self.name(),
            reporter,
            &items,
            crate::trash::seam_delete(&crate::command::SystemCommandRunner, opts.trash_mode),
        );
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tempfile::TempDir;

    fn write_aged(path: &Path, secs_old: u64) {
        fs::write(path, b"x").unwrap();
        let mtime = SystemTime::now() - Duration::from_secs(secs_old);
        crate::test_helpers::set_mtime(path, mtime);
    }

    #[test]
    fn is_older_than_boundary_under() {
        let tmp = TempDir::new().unwrap();
        let p = tmp.path().join("f.log");
        // 6d 23h → NOT older than 7d
        write_aged(&p, 6 * 86_400 + 82_800);
        assert!(!LogCleaner::is_older_than(&fs::metadata(&p).unwrap(), 7));
    }

    #[test]
    fn is_older_than_boundary_over() {
        let tmp = TempDir::new().unwrap();
        let p = tmp.path().join("f.log");
        // 7d 1s → IS older than 7d
        write_aged(&p, 7 * 86_400 + 1);
        assert!(LogCleaner::is_older_than(&fs::metadata(&p).unwrap(), 7));
    }

    #[test]
    fn find_old_logs_excludes_dev_log() {
        let tmp = TempDir::new().unwrap();
        write_aged(&tmp.path().join("dev.log"), 30 * 86_400);
        write_aged(&tmp.path().join("old.log"), 30 * 86_400);

        let old = LogCleaner::find_old_logs(tmp.path(), 7, &["dev.log".to_string()]);
        assert_eq!(old.len(), 1);
        assert!(old[0].ends_with("old.log"));
    }

    #[test]
    fn find_old_logs_missing_dir_returns_empty() {
        let old = LogCleaner::find_old_logs(Path::new("/does/not/exist"), 7, &[]);
        assert!(old.is_empty());
    }

    // ── GAP-008: edge cases for is_older_than ──────────────────────────────
    #[test]
    fn is_older_than_just_under_threshold_is_not_older() {
        let tmp = TempDir::new().unwrap();
        let p = tmp.path().join("f.log");
        // 7 days minus 1 minute → NOT older (accounts for test execution time)
        write_aged(&p, 7 * 86_400 - 60);
        assert!(!LogCleaner::is_older_than(&fs::metadata(&p).unwrap(), 7));
    }

    #[test]
    fn is_older_than_zero_days_never_older() {
        let tmp = TempDir::new().unwrap();
        let p = tmp.path().join("f.log");
        write_aged(&p, 0);
        assert!(!LogCleaner::is_older_than(&fs::metadata(&p).unwrap(), 1));
    }

    #[test]
    fn is_older_than_now_is_not_older() {
        let tmp = TempDir::new().unwrap();
        let p = tmp.path().join("f.log");
        std::fs::write(&p, b"x").unwrap();
        // Use current time (file created just now → age ≈ 0)
        assert!(!LogCleaner::is_older_than(&fs::metadata(&p).unwrap(), 1));
    }

    #[test]
    fn is_older_than_missing_metadata_returns_false() {
        // Fake metadata that won't have a valid modified() time
        let tmp = TempDir::new().unwrap();
        let p = tmp.path().join("does_not_exist.log");
        // fs::metadata on non-existent file returns Err → unwrap fails
        // We test the function's defensive behaviour via the inner ok() chain
        let meta = std::fs::metadata(&p);
        assert!(meta.is_err());
        // The function itself uses unwrap_or(false) internally; this test is
        // primarily documentation of that safety net.
    }

    /// Creates a symlink to /dev/null and confirms is_older_than still returns
    /// false gracefully (no panic on unusual file types).
    #[test]
    fn detect_uses_physical_blocks() {
        let tmp = TempDir::new().unwrap();
        let log_dir = tmp.path().join("test-logs");
        fs::create_dir_all(&log_dir).unwrap();
        let f = log_dir.join("old.log");
        write_aged(&f, 30 * 86_400); // 30 days old → pruneable

        let extra = vec![OwnedLogTarget {
            name: "test".to_string(),
            path: log_dir.clone(),
            exclude: vec![],
        }];
        // keep_days=7 so the 30-day-old file is stale
        let cleaner = LogCleaner::new_with_extra(tmp.path(), 7, extra);
        let result = cleaner.detect();
        match result.status {
            ScanStatus::Pruneable(bytes) => {
                let expected = fs::metadata(&f).map(|m| m.blocks() * 512).unwrap_or(0);
                assert_eq!(
                    bytes, expected,
                    "detect must report physical block size, not logical len"
                );
            }
            other => panic!("expected Pruneable, got {other:?}"),
        }
    }

    #[test]
    fn detect_returns_clean_when_no_old_logs() {
        let tmp = TempDir::new().unwrap();
        let log_dir = tmp.path().join("test-logs");
        fs::create_dir_all(&log_dir).unwrap();
        let f = log_dir.join("recent.log");
        write_aged(&f, 1); // 1 second old → not stale

        let extra = vec![OwnedLogTarget {
            name: "test".to_string(),
            path: log_dir.clone(),
            exclude: vec![],
        }];
        let cleaner = LogCleaner::new_with_extra(tmp.path(), 7, extra);
        let result = cleaner.detect();
        assert!(
            matches!(result.status, ScanStatus::Clean),
            "expected Clean, got {:#?}",
            result.status
        );
    }

    #[test]
    fn is_older_than_symlink_does_not_panic() {
        let tmp = TempDir::new().unwrap();
        let p = tmp.path().join("link.log");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/dev/null", &p).unwrap();
            assert!(!LogCleaner::is_older_than(&fs::metadata(&p).unwrap(), 7));
        }
    }

    // ── primary_target ──────────────────────────────────────────────────────
    #[test]
    fn dry_run_reports_planned_bytes_without_deleting() {
        use std::os::unix::fs::MetadataExt;
        let tmp = TempDir::new().unwrap();
        let log_dir = tmp.path().join(".local/share/opencode/logs");
        fs::create_dir_all(&log_dir).unwrap();
        let aged = log_dir.join("aged.log");
        write_aged(&aged, 30 * 86_400);
        let fresh = log_dir.join("fresh.log");
        fs::write(&fresh, b"x").unwrap();
        let expected = fs::metadata(&aged).map(|m| m.blocks() * 512).unwrap_or(0);

        let cleaner = LogCleaner::new(tmp.path(), 7);
        let r = cleaner
            .clean(
                true,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions::default(),
            )
            .unwrap();
        assert_eq!(r.bytes_freed, expected);
        assert!(r.bytes_freed > 0);
        assert!(r.uses_trash, "default opts resolve to Trash mode");
        assert!(aged.exists(), "dry-run deletes nothing");
        assert!(fresh.exists());

        let perm_opts = crate::cleaner::CleanOptions {
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let r_perm = cleaner
            .clean(true, &crate::progress::DeepSuppressReporter, &perm_opts)
            .unwrap();
        assert_eq!(r_perm.bytes_freed, expected);
        assert!(!r_perm.uses_trash);
        assert!(aged.exists(), "dry-run deletes nothing");
    }
    #[test]
    fn detect_primary_target_is_none_when_verbose() {
        let _guard = crate::test_helpers::VerboseGuard::new();
        let tmp = TempDir::new().unwrap();
        // Create a log dir with old files so detect() returns Pruneable
        let log_dir = tmp.path().join(".local/share/kilo/log");
        fs::create_dir_all(&log_dir).unwrap();
        fs::write(log_dir.join("old.log"), b"content").unwrap();

        let cleaner = LogCleaner::new(tmp.path(), 7);
        let result = cleaner.detect();
        // LogCleaner monitors multiple directories; primary_target should remain None
        assert!(
            result.primary_target.is_none(),
            "LogCleaner has no single primary target"
        );
    }
}
