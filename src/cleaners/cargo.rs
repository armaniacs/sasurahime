use crate::cleaner::{CleanResult, Cleaner, PerCleanerFilters, ScanResult, ScanStatus};
use crate::command::CommandRunner;
use crate::format::dir_size;
use crate::progress::ProgressReporter;
use anyhow::Result;
use std::path::{Path, PathBuf};

pub const CARGO_SUBDIRS: &[&str] = &["registry/cache", "registry/src", "git/db", "git/checkouts"];

pub struct CargoCleaner {
    home: PathBuf,
    runner: Box<dyn CommandRunner>,
    older_than_days: Option<u32>,
    larger_than_mb: Option<u64>,
}

impl CargoCleaner {
    pub fn new(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self {
            home: home.to_path_buf(),
            runner,
            older_than_days: None,
            larger_than_mb: None,
        }
    }

    pub fn with_older_than(mut self, days: u32) -> Self {
        self.older_than_days = Some(days);
        self
    }

    pub fn with_larger_than(mut self, mb: u64) -> Self {
        self.larger_than_mb = Some(mb);
        self
    }

    pub fn with_config(self, config: &crate::config::Config) -> Self {
        let mut c = self;
        if let Some(pcc) = config.per_cleaner.get("cargo") {
            if let Some(d) = pcc.older_than_days {
                c = c.with_older_than(d);
            }
            if let Some(m) = pcc.larger_than_mb {
                c = c.with_larger_than(m);
            }
        }
        c
    }

    fn cargo_dirs(&self) -> Vec<PathBuf> {
        CARGO_SUBDIRS
            .iter()
            .map(|s| self.home.join(".cargo").join(s))
            .collect()
    }

    fn effective_filters(&self, opts: &crate::cleaner::CleanOptions) -> (Option<u32>, Option<u64>) {
        let older = match (self.older_than_days, opts.older_than_days) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let larger = match (self.larger_than_mb, opts.larger_than_mb) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        (older, larger)
    }
}

impl Cleaner for CargoCleaner {
    fn name(&self) -> &'static str {
        "cargo"
    }

    fn per_cleaner_filters(&self) -> PerCleanerFilters {
        PerCleanerFilters::Both
    }

    fn detect(&self) -> ScanResult {
        let mut total = 0u64;
        for d in self.cargo_dirs() {
            if d.exists() {
                total += crate::scan_cache::cached_dir_size(&d);
            }
        }
        let mut r = ScanResult::new(
            self.name(),
            if total > 0 {
                ScanStatus::Pruneable(total)
            } else {
                ScanStatus::Clean
            },
        );
        if crate::context::is_verbose() {
            r = r.with_target(
                self.home
                    .join(".cargo/registry/cache")
                    .to_string_lossy()
                    .to_string(),
            );
        }
        r
    }

    fn clean(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        opts: &crate::cleaner::CleanOptions,
    ) -> Result<CleanResult> {
        use crate::cleaners::generic::{meets_age_filter, meets_size_filter};
        let (older, larger) = self.effective_filters(opts);
        let mut items: Vec<(PathBuf, u64)> = Vec::new();
        for d in self.cargo_dirs() {
            if !d.exists() {
                continue;
            }
            let age_ok = std::fs::metadata(&d)
                .map(|m| meets_age_filter(&m, older))
                .unwrap_or(false);
            if !age_ok {
                if let Some(days) = older {
                    println!("Skipped {}: younger than {} day(s)", d.display(), days);
                }
                continue;
            }
            let size = dir_size(&d);
            if !meets_size_filter(size, larger) {
                if let Some(mb) = larger {
                    println!("Skipped {}: smaller than {} MB", d.display(), mb);
                }
                continue;
            }
            if dry_run {
                println!(
                    "[dry-run] [cargo] would remove: {} ({})",
                    d.display(),
                    crate::format::format_bytes(size)
                );
            }
            items.push((d, size));
        }
        if dry_run {
            return Ok(crate::trash::planned_result(
                self.name(),
                &items,
                opts.trash_mode == crate::trash::TrashMode::Trash,
            ));
        }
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
    use crate::command::SystemCommandRunner;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn detect_includes_primary_target_when_verbose() {
        let _guard = crate::test_helpers::VerboseGuard::new();
        let tmp = TempDir::new().unwrap();
        // Create registry cache so the cleaner reports Pruneable
        let reg = tmp.path().join(".cargo/registry/cache/pkg");
        fs::create_dir_all(&reg).unwrap();
        fs::write(reg.join("dummy.crate"), b"x").unwrap();

        let cleaner = CargoCleaner::new(tmp.path(), Box::new(SystemCommandRunner));
        let result = cleaner.detect();
        assert!(
            result.primary_target.is_some(),
            "primary_target should be set when verbose"
        );
        assert!(
            result
                .primary_target
                .as_deref()
                .unwrap()
                .contains(".cargo/registry/cache"),
            "target should point to registry cache"
        );
    }

    #[test]
    fn detect_omits_primary_target_when_not_verbose() {
        let _guard = crate::test_helpers::VerboseGuard::with_value(false);
        let tmp = TempDir::new().unwrap();
        let reg = tmp.path().join(".cargo/registry/cache/pkg");
        fs::create_dir_all(&reg).unwrap();
        fs::write(reg.join("dummy.crate"), b"x").unwrap();

        let cleaner = CargoCleaner::new(tmp.path(), Box::new(SystemCommandRunner));
        let result = cleaner.detect();
        assert!(result.primary_target.is_none());
    }

    #[test]
    fn clean_records_skipped_entry_when_the_trash_backend_refuses() {
        // Failure-path coverage (review 2026-10-29): cargo deletes via
        // safe_delete directly, so a skipped Trash move must be recorded as
        // a SkippedEntry and never summed - the same PBI 53/59 convention
        // the command cleaners pin. The trash backend override makes the
        // platform move refuse deterministically.
        let _backend = crate::trash::TrashBackendOverrideGuard::set();
        let tmp = TempDir::new().unwrap();
        let reg = tmp.path().join(".cargo/registry/cache/pkg");
        fs::create_dir_all(&reg).unwrap();
        fs::write(reg.join("dummy.crate"), b"x").unwrap();

        let cleaner = CargoCleaner::new(tmp.path(), Box::new(SystemCommandRunner));
        let r = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions::default(),
            )
            .unwrap();
        assert_eq!(r.bytes_freed, 0, "a skipped entry is never summed");
        assert_eq!(r.skipped.len(), 1, "the refused move is a skip");
        assert_eq!(r.skipped[0].path, tmp.path().join(".cargo/registry/cache"));
        assert!(
            matches!(&r.skipped[0].reason, crate::cleaner::SkipCause::Delete(_)),
            "the seam's typed refusal rides in the skip: {:?}",
            r.skipped[0].reason
        );
        assert_eq!(r.exit_code(), 1, "all-skipped reports failure");
        assert!(reg.exists(), "the cache dir is untouched");
    }

    #[test]
    fn dry_run_reports_planned_bytes_without_deleting() {
        let tmp = TempDir::new().unwrap();
        // 4 fixed ~/.cargo paths; a stray project target/ must be ignored.
        for sub in [
            "registry/cache/pkg",
            "registry/src/pkg",
            "git/db/repo",
            "git/checkouts/co",
        ] {
            let d = tmp.path().join(".cargo").join(sub);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("blob.bin"), vec![0u8; 1024]).unwrap();
        }
        let target = tmp.path().join("project/target");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("dummy.o"), vec![0u8; 2048]).unwrap();
        let expected: u64 = ["registry/cache", "registry/src", "git/db", "git/checkouts"]
            .iter()
            .map(|s| dir_size(&tmp.path().join(".cargo").join(s)))
            .sum();
        assert!(expected > 0);

        let cleaner = CargoCleaner::new(tmp.path(), Box::new(SystemCommandRunner));
        let r = cleaner
            .clean(
                true,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions::default(),
            )
            .unwrap();
        assert_eq!(r.bytes_freed, expected);
        assert!(r.uses_trash, "default opts resolve to Trash mode");
        for sub in [
            "registry/cache/pkg",
            "registry/src/pkg",
            "git/db/repo",
            "git/checkouts/co",
        ] {
            assert!(
                tmp.path()
                    .join(".cargo")
                    .join(sub)
                    .join("blob.bin")
                    .exists(),
                "dry-run deletes nothing"
            );
        }
        assert!(target.join("dummy.o").exists(), "dry-run deletes nothing");

        let perm_opts = crate::cleaner::CleanOptions {
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let r_perm = cleaner
            .clean(true, &crate::progress::DeepSuppressReporter, &perm_opts)
            .unwrap();
        assert_eq!(r_perm.bytes_freed, expected);
        assert!(!r_perm.uses_trash);
        for sub in [
            "registry/cache/pkg",
            "registry/src/pkg",
            "git/db/repo",
            "git/checkouts/co",
        ] {
            assert!(
                tmp.path()
                    .join(".cargo")
                    .join(sub)
                    .join("blob.bin")
                    .exists(),
                "dry-run deletes nothing"
            );
        }
    }

    #[test]
    fn detect_sums_four_fixed_paths_and_ignores_target_dirs() {
        let tmp = tempfile::TempDir::new().unwrap();
        // ~/.cargo layout under fake HOME
        for sub in [
            "registry/cache/pkg",
            "registry/src/pkg",
            "git/db/repo",
            "git/checkouts/co",
        ] {
            let d = tmp.path().join(".cargo").join(sub);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("blob.bin"), vec![0u8; 1024]).unwrap();
        }
        // A stale project target/ that must NOT be counted anymore
        let target = tmp.path().join("myproj/target");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("big.o"), vec![0u8; 8192]).unwrap();

        let cleaner = CargoCleaner::new(tmp.path(), Box::new(crate::command::SystemCommandRunner));
        let result = cleaner.detect();
        let expect: u64 = ["registry/cache", "registry/src", "git/db", "git/checkouts"]
            .iter()
            .map(|s| crate::format::dir_size(&tmp.path().join(".cargo").join(s)))
            .sum();
        assert_eq!(result.bytes_for_test(), expect);
        assert!(result.bytes_for_test() < expect + 8192);
    }

    #[test]
    fn dry_run_honors_older_than_filter_without_skipped_entries() {
        // Pin: `clean --older-than 30 --dry-run` keeps a fresh registry/src
        // out of the plan (println-only skip, no SkippedEntry) and reports
        // old-paths-only bytes (PBI Scenario 3).
        fn touch(path: &Path, stamp: &str) {
            let status = std::process::Command::new("touch")
                .args(["-t", stamp])
                .arg(path)
                .status()
                .unwrap();
            assert!(status.success());
        }
        fn touch_days_ago(path: &Path, days: u64) {
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs()
                - days * 86_400;
            let (y, mo, d, h, mi) = epoch_to_touch(secs);
            touch(path, &format!("{y:04}{mo:02}{d:02}{h:02}{mi:02}"));
        }

        let tmp = TempDir::new().unwrap();
        for sub in [
            "registry/cache/pkg",
            "registry/src/pkg",
            "git/db/repo",
            "git/checkouts/co",
        ] {
            let d = tmp.path().join(".cargo").join(sub);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("blob.bin"), vec![0u8; 1024]).unwrap();
        }
        let cargo_home = tmp.path().join(".cargo");
        // Old paths: clearly older than 30 days; registry/src stays fresh
        // (2 days old) so the age gate filters it out.
        for sub in ["registry/cache", "git/db", "git/checkouts"] {
            touch(&cargo_home.join(sub), "202001010000");
        }
        touch_days_ago(&cargo_home.join("registry/src"), 2);

        let expected_old: u64 = ["registry/cache", "git/db", "git/checkouts"]
            .iter()
            .map(|s| dir_size(&cargo_home.join(s)))
            .sum();
        let filtered: u64 = dir_size(&cargo_home.join("registry/src"));
        let total: u64 = expected_old + filtered;
        assert!(expected_old > 0 && filtered > 0);

        let cleaner = CargoCleaner::new(tmp.path(), Box::new(SystemCommandRunner));
        let opts = crate::cleaner::CleanOptions {
            older_than_days: Some(30),
            trash_mode: crate::trash::TrashMode::Trash,
            ..Default::default()
        };
        let r = cleaner
            .clean(true, &crate::progress::DeepSuppressReporter, &opts)
            .unwrap();
        assert_eq!(
            r.bytes_freed, expected_old,
            "dry-run plan must sum old paths only"
        );
        assert_eq!(
            r.bytes_freed + filtered,
            total,
            "the fresh registry/src must be absent from the plan"
        );
        assert!(
            r.skipped.is_empty(),
            "filter skips are println-only, never SkippedEntry: {:?}",
            r.skipped
        );
        for sub in [
            "registry/cache/pkg",
            "registry/src/pkg",
            "git/db/repo",
            "git/checkouts/co",
        ] {
            assert!(
                cargo_home.join(sub).join("blob.bin").exists(),
                "dry-run deletes nothing"
            );
        }

        // Mirror: a size gate above the ~1KiB fixtures filters everything.
        let size_opts = crate::cleaner::CleanOptions {
            larger_than_mb: Some(1),
            trash_mode: crate::trash::TrashMode::Trash,
            ..Default::default()
        };
        let r_size = cleaner
            .clean(true, &crate::progress::DeepSuppressReporter, &size_opts)
            .unwrap();
        assert_eq!(r_size.bytes_freed, 0, "all paths are smaller than 1 MB");
        assert!(r_size.skipped.is_empty());
    }

    /// Formats seconds since epoch as a `touch -t` stamp parts (YYYYMMDDHHMM).
    fn epoch_to_touch(secs: u64) -> (u64, u64, u64, u64, u64) {
        let days = secs / 86_400;
        let rem = secs % 86_400;
        let (h, mi) = (rem / 3600, (rem % 3600) / 60);
        // Civil-from-days (Howard Hinnant's algorithm).
        let z = days as i64 + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = if m <= 2 { y + 1 } else { y };
        (y as u64, m as u64, d as u64, h, mi)
    }
}
