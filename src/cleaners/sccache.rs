//! The sccache compiler-cache target (PBI 2026-12-06-03):
//! `~/Library/Caches/Mozilla.sccache` as one directory unit, deleted via
//! the Trash seam like every other path cleaner. The cache is purely
//! regenerable (a compiler cache), but the classification stays Moderate:
//! multi-gigabyte compiler caches are never cleaned unattended.

use crate::cleaner::{
    CleanOptions, CleanResult, Cleaner, PerCleanerFilters, Risk, ScanResult, ScanStatus,
};
use crate::cleaners::age;
use crate::cleaners::generic::meets_size_filter;
use crate::command::CommandRunner;
use crate::config::Config;
use crate::format::dir_size;
use crate::progress::ProgressReporter;
use anyhow::Result;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub struct SccacheCleaner {
    dir: PathBuf,
    runner: Box<dyn CommandRunner>,
    /// Skip the entry when its mtime is newer than this many days.
    older_than_days: Option<u32>,
    /// Skip the entry when its total size is below this many MiB.
    larger_than_mb: Option<u64>,
}

impl SccacheCleaner {
    pub fn new(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self {
            dir: home.join("Library/Caches/Mozilla.sccache"),
            runner,
            older_than_days: None,
            larger_than_mb: None,
        }
    }

    /// Skip the entry when its mtime is newer than `days` days.
    pub fn with_older_than(mut self, days: u32) -> Self {
        self.older_than_days = Some(days);
        self
    }

    /// Skip the entry when its total size is below `mb` MiB.
    pub fn with_larger_than(mut self, mb: u64) -> Self {
        self.larger_than_mb = Some(mb);
        self
    }

    /// Apply per-cleaner config filters from the parsed config file.
    /// Looks up `sccache` in `config.per_cleaner` (the same `[cleaner.<name>]`
    /// contract the generic path cleaners honour).
    pub fn with_config(self, config: &Config) -> Self {
        if let Some(pcc) = config.per_cleaner.get(self.name()) {
            let mut c = self;
            if let Some(days) = pcc.older_than_days {
                c = c.with_older_than(days);
            }
            if let Some(mb) = pcc.larger_than_mb {
                c = c.with_larger_than(mb);
            }
            c
        } else {
            self
        }
    }

    fn filters(&self) -> (Option<u32>, Option<u64>) {
        (self.older_than_days, self.larger_than_mb)
    }

    /// The newest file mtime anywhere under the cache dir. Directory mtime
    /// alone cannot judge activity: cache hits do not create or delete
    /// entries, so a hot cache with a stable file set looks "old" by its
    /// top dir alone. Only read when an age filter is actually set.
    fn newest_mtime(dir: &Path) -> Option<SystemTime> {
        // Via the shared walker seam: same policy as the old hand-rolled
        // walk (no symlink following, unreadable entries skipped) —
        // `walk_files` already yields regular files only.
        crate::walker::walk_files(dir, None)
            .iter()
            .filter_map(|e| e.metadata().ok())
            .filter_map(|m| m.modified().ok())
            .max()
    }

    /// The age gate: without a filter everything passes; with one, the
    /// newest contained mtime must clear it (an unreadable or empty tree
    /// fails closed out of the scan).
    fn age_ok(&self, older_than_days: Option<u32>) -> bool {
        match older_than_days {
            None => true,
            Some(days) => Self::newest_mtime(&self.dir)
                .is_some_and(|t| age::is_older_than(t, SystemTime::now(), days)),
        }
    }
}

impl Cleaner for SccacheCleaner {
    fn name(&self) -> &'static str {
        "sccache"
    }

    fn risk(&self) -> Risk {
        Risk::Moderate
    }

    fn per_cleaner_filters(&self) -> PerCleanerFilters {
        PerCleanerFilters::Both
    }

    fn advisory(&self) -> Option<String> {
        Some(
            "sccache compiler cache (Mozilla.sccache). Safe to delete; it rebuilds on the next compile."
                .to_string(),
        )
    }

    fn detect(&self) -> ScanResult {
        let make_result = |status| {
            let mut r = ScanResult::new(self.name(), status);
            if crate::context::is_verbose() {
                r.primary_target = Some(self.dir.to_string_lossy().to_string());
            }
            r
        };
        if !self.dir.exists() {
            return make_result(ScanStatus::NotFound);
        }
        let (older_than_days, larger_than_mb) = self.filters();
        if !self.age_ok(older_than_days) {
            return make_result(ScanStatus::NotFound);
        }
        let size = crate::scan_cache::cached_dir_size(&self.dir);
        if !meets_size_filter(size, larger_than_mb) {
            return make_result(ScanStatus::NotFound);
        }
        make_result(if size > 0 {
            ScanStatus::Pruneable(size)
        } else {
            ScanStatus::Clean
        })
    }

    fn clean(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        opts: &CleanOptions,
    ) -> Result<CleanResult> {
        // The global filters are the user's explicit intent and combine
        // with the cleaner's own config (the stricter value wins), the
        // same contract the generic path cleaners honour.
        let older = match (self.older_than_days, opts.older_than_days) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let larger = match (self.larger_than_mb, opts.larger_than_mb) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let mut items: Vec<(PathBuf, u64)> = Vec::new();
        if self.dir.exists() {
            let age_ok = self.age_ok(older);
            let size = dir_size(&self.dir);
            if age_ok && meets_size_filter(size, larger) {
                items.push((self.dir.clone(), size));
                if dry_run {
                    println!("[dry-run] would remove: {}", self.dir.display());
                }
            }
        }
        if dry_run {
            return Ok(crate::trash::planned_result(
                self.name(),
                &items,
                opts.trash_mode == crate::trash::TrashMode::Trash,
            ));
        }
        // The directory deletes as one unit through the delete ledger:
        // the seam's scope tripwire refuses unsafe paths at deletion
        // time and the ledger records the refusal as a skipped entry.
        Ok(crate::trash::delete_ledger(
            self.name(),
            reporter,
            &items,
            crate::trash::seam_delete(self.runner.as_ref(), opts.trash_mode),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cleaner::SkipCause;

    fn write_sized(dir: &Path, name: &str, bytes: usize) {
        std::fs::write(dir.join(name), vec![0u8; bytes]).unwrap();
    }

    fn make_old(path: &Path) {
        let status = std::process::Command::new("touch")
            .args(["-t", "202001010000"])
            .arg(path)
            .status()
            .unwrap();
        assert!(status.success());
    }

    // ── C6 walker-migration parity golden ──

    #[test]
    fn walker_parity_newest_mtime_ignores_symlinks() {
        // Pins pre-migration output: a symlink to a fresh outside file is
        // not a file entry (`file_type().is_file()` is false for links),
        // so it never counts as cache activity. Must hold before AND
        // after the `walk_files` migration.
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("Library/Caches/Mozilla.sccache");
        std::fs::create_dir_all(&dir).unwrap();
        write_sized(&dir, "old.bin", 4096);
        make_old(&dir.join("old.bin"));
        write_sized(tmp.path(), "outside.bin", 4096);
        std::os::unix::fs::symlink(tmp.path().join("outside.bin"), dir.join("link.bin"))
            .unwrap();

        let newest = SccacheCleaner::newest_mtime(&dir).expect("must have an mtime");
        let old_mtime = std::fs::metadata(dir.join("old.bin"))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(
            newest, old_mtime,
            "a symlinked fresh file must not count as cache activity"
        );
    }

    #[test]
    fn resolves_to_mozilla_sccache_under_library_caches() {
        let cleaner = SccacheCleaner::new(
            Path::new("/Users/someone"),
            Box::new(crate::command::SystemCommandRunner),
        );
        assert_eq!(
            cleaner.dir,
            PathBuf::from("/Users/someone/Library/Caches/Mozilla.sccache")
        );
        assert_eq!(cleaner.name(), "sccache");
    }

    #[test]
    fn risk_is_moderate_never_unattended() {
        let cleaner = SccacheCleaner::new(
            Path::new("/nonexistent"),
            Box::new(crate::command::SystemCommandRunner),
        );
        assert_eq!(cleaner.risk(), Risk::Moderate);
        assert!(!cleaner.auto_clean_allowed());
        assert!(cleaner.is_available());
    }

    #[test]
    fn detect_is_not_found_when_missing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaner =
            SccacheCleaner::new(tmp.path(), Box::new(crate::command::SystemCommandRunner));
        assert!(matches!(cleaner.detect().status, ScanStatus::NotFound));
    }

    #[test]
    fn detect_is_pruneable_with_content() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("Library/Caches/Mozilla.sccache");
        std::fs::create_dir_all(&dir).unwrap();
        write_sized(&dir, "cache.bin", 4096);

        let cleaner =
            SccacheCleaner::new(tmp.path(), Box::new(crate::command::SystemCommandRunner));
        let result = cleaner.detect();
        assert!(matches!(result.status, ScanStatus::Pruneable(_)));
        assert_eq!(result.bytes_for_test(), crate::format::dir_size(&dir));
    }

    #[test]
    fn age_filter_reads_cache_activity_not_the_dir_mtime() {
        // A hot cache with a stable file set: the top dir looks old, but
        // a fresh hit inside means activity. The age gate must read the
        // newest contained mtime, not the directory's own.
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("Library/Caches/Mozilla.sccache");
        std::fs::create_dir_all(&dir).unwrap();
        write_sized(&dir, "old.bin", 4096);
        write_sized(&dir, "fresh-hit.bin", 4096);
        make_old(&dir.join("old.bin"));
        // The top dir itself looks old: the age gate must still see the
        // fresh hit inside it.
        make_old(&dir);

        let stale = SccacheCleaner::new(tmp.path(), Box::new(crate::command::SystemCommandRunner))
            .with_older_than(30);
        assert!(
            matches!(
                stale.detect().status,
                ScanStatus::NotFound | ScanStatus::Clean
            ),
            "a recently-hit cache is not stale"
        );

        make_old(&dir.join("fresh-hit.bin"));
        let idle = SccacheCleaner::new(tmp.path(), Box::new(crate::command::SystemCommandRunner))
            .with_older_than(30);
        assert!(
            matches!(
                idle.detect().status,
                ScanStatus::Pruneable(_) | ScanStatus::Clean
            ),
            "a fully idle cache passes the age gate"
        );
    }

    #[test]
    fn clean_removes_the_dir_unit_and_keeps_siblings() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("Library/Caches/Mozilla.sccache");
        let sibling = tmp.path().join("Library/Caches/OtherApp");
        std::fs::create_dir_all(&dir).unwrap();
        write_sized(&dir, "cache.bin", 4096);
        std::fs::create_dir_all(&sibling).unwrap();
        write_sized(&sibling, "keep.bin", 8);

        let cleaner =
            SccacheCleaner::new(tmp.path(), Box::new(crate::command::SystemCommandRunner));
        let reporter = crate::progress::DeepSuppressReporter;
        let opts = crate::cleaner::CleanOptions {
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let result = cleaner.clean(false, &reporter, &opts).unwrap();
        assert!(!dir.exists(), "the sccache dir must be removed");
        assert!(
            sibling.join("keep.bin").exists(),
            "sibling caches must survive"
        );
        assert!(result.bytes_freed > 0);
        assert!(!result.uses_trash);
    }

    #[test]
    fn dry_run_deletes_nothing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("Library/Caches/Mozilla.sccache");
        std::fs::create_dir_all(&dir).unwrap();
        write_sized(&dir, "cache.bin", 4096);

        let cleaner =
            SccacheCleaner::new(tmp.path(), Box::new(crate::command::SystemCommandRunner));
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner
            .clean(true, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert!(dir.join("cache.bin").exists(), "dry-run must not delete");
        assert_eq!(
            result.bytes_freed,
            crate::format::dir_size(&dir),
            "the dry-run plan carries the estimate"
        );
    }

    #[test]
    fn age_filter_keeps_a_fresh_cache() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("Library/Caches/Mozilla.sccache");
        std::fs::create_dir_all(&dir).unwrap();
        write_sized(&dir, "fresh.bin", 4096);

        let cleaner =
            SccacheCleaner::new(tmp.path(), Box::new(crate::command::SystemCommandRunner))
                .with_older_than(30);
        assert!(
            matches!(cleaner.detect().status, ScanStatus::NotFound),
            "a fresh cache is filtered out of detect"
        );
        let reporter = crate::progress::DeepSuppressReporter;
        let opts = crate::cleaner::CleanOptions {
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        cleaner.clean(false, &reporter, &opts).unwrap();
        assert!(dir.exists(), "a fresh cache must survive clean");
    }

    #[test]
    fn size_filter_keeps_a_small_cache() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("Library/Caches/Mozilla.sccache");
        std::fs::create_dir_all(&dir).unwrap();
        write_sized(&dir, "tiny.bin", 8);
        make_old(&dir);

        let cleaner =
            SccacheCleaner::new(tmp.path(), Box::new(crate::command::SystemCommandRunner))
                .with_larger_than(1024);
        assert!(
            matches!(cleaner.detect().status, ScanStatus::NotFound),
            "a sub-threshold cache is filtered out of detect"
        );
    }

    #[test]
    fn global_filters_combine_stricter() {
        // The global older_than_days=30 must keep an 8-day-old cache even
        // though the cleaner itself carries no age filter.
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("Library/Caches/Mozilla.sccache");
        std::fs::create_dir_all(&dir).unwrap();
        write_sized(&dir, "cache.bin", 4096);
        let eight_days_ago =
            std::time::SystemTime::now() - std::time::Duration::from_secs(8 * 86_400);
        crate::test_helpers::set_mtime(&dir, eight_days_ago);
        crate::test_helpers::set_mtime(&dir.join("cache.bin"), eight_days_ago);

        let cleaner =
            SccacheCleaner::new(tmp.path(), Box::new(crate::command::SystemCommandRunner));
        let reporter = crate::progress::DeepSuppressReporter;
        let opts = crate::cleaner::CleanOptions {
            older_than_days: Some(30),
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        cleaner.clean(false, &reporter, &opts).unwrap();
        assert!(
            dir.exists(),
            "the global age filter must keep an 8-day-old cache under a sweep-30"
        );
    }

    #[test]
    fn unsafe_path_is_a_skipped_entry_not_a_deletion() {
        // A path outside the safe scope is refused by the seam and rides
        // as a prose SkippedEntry; the run continues with exit 1.
        let cleaner = SccacheCleaner {
            dir: PathBuf::from("/etc/hosts"),
            runner: Box::new(crate::test_helpers::MockRunner::new().with_success("chflags")),
            older_than_days: None,
            larger_than_mb: None,
        };
        let reporter = crate::progress::DeepSuppressReporter;
        let opts = crate::cleaner::CleanOptions {
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let result = cleaner.clean(false, &reporter, &opts).unwrap();
        assert_eq!(result.bytes_freed, 0);
        assert_eq!(result.skipped.len(), 1);
        assert!(
            matches!(&result.skipped[0].reason, SkipCause::Reason(reason) if reason.contains("refusing to delete unsafe path")),
            "the seam refusal rides as prose: {:?}",
            result.skipped[0].reason
        );
        assert_eq!(result.exit_code(), 1);
    }
}
