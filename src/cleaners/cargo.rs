use crate::cleaner::{CleanResult, Cleaner, ScanResult, ScanStatus};
use crate::command::CommandRunner;
use crate::format::dir_size;
use crate::progress::ProgressReporter;
use anyhow::Result;
use std::path::{Path, PathBuf};

pub struct CargoCleaner {
    home: PathBuf,
    runner: Box<dyn CommandRunner>,
    target_cache: std::sync::OnceLock<Vec<(PathBuf, u64)>>,
}

impl CargoCleaner {
    pub fn new(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self {
            home: home.to_path_buf(),
            runner,
            target_cache: std::sync::OnceLock::new(),
        }
    }

    /// Returns the cached target dirs, computing them on first call.
    fn get_target_dirs(&self) -> &Vec<(PathBuf, u64)> {
        self.target_cache
            .get_or_init(|| Self::find_target_dirs(&self.home))
    }

    fn find_target_dirs(home: &Path) -> Vec<(PathBuf, u64)> {
        let mut targets = vec![];
        for entry in walkdir::WalkDir::new(home)
            .max_depth(5)
            .follow_links(false)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            let fname = entry.file_name().to_string_lossy();
            if fname == "target" && entry.file_type().is_dir() {
                let path = entry.path();
                if path.components().any(|c| c.as_os_str() == ".cargo") {
                    continue;
                }
                let size = dir_size(path);
                targets.push((path.to_path_buf(), size));
            }
        }
        targets
    }
}

impl Cleaner for CargoCleaner {
    fn name(&self) -> &'static str {
        "cargo"
    }

    fn detect(&self) -> ScanResult {
        let reg = self.home.join(".cargo/registry/cache");
        let reg_size = if reg.exists() {
            let s = dir_size(&reg);
            log::info!("[cargo] registry cache: {}", crate::format::format_bytes(s));
            s
        } else {
            0
        };

        let targets = self.get_target_dirs();
        let target_size: u64 = targets.iter().map(|(_, s)| s).sum();
        if !targets.is_empty() {
            log::info!("[cargo] found {} target/ directory(ies)", targets.len());
        }

        let total = reg_size + target_size;
        let mut r = ScanResult::new(
            self.name(),
            if total > 0 {
                ScanStatus::Pruneable(total)
            } else {
                ScanStatus::Clean
            },
        );
        if crate::context::is_verbose() {
            // Report the Cargo registry cache as primary target.
            r = r.with_target(reg.to_string_lossy().to_string());
        }
        r
    }

    fn clean(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        opts: &crate::cleaner::CleanOptions,
    ) -> Result<CleanResult> {
        let reg = self.home.join(".cargo/registry/cache");
        // Registry first, then the target dirs, in one ledger call: the
        // registry's single delete rides the same per-entry contracts as
        // the target dirs, and now gets the standard progress too.
        let mut items: Vec<(PathBuf, u64)> = Vec::new();
        if reg.exists() {
            items.push((reg.clone(), dir_size(&reg)));
        }
        let targets = self.get_target_dirs();
        items.extend(targets.iter().cloned());

        if dry_run {
            if reg.exists() {
                let size = dir_size(&reg);
                println!(
                    "[dry-run] [cargo] would remove registry cache: {} ({})",
                    reg.display(),
                    crate::format::format_bytes(size)
                );
            }
            for (path, size) in targets.iter() {
                println!(
                    "[dry-run] [cargo] would remove target dir: {} ({})",
                    path.display(),
                    crate::format::format_bytes(*size)
                );
            }
            return Ok(crate::trash::planned_result(
                self.name(),
                &items,
                opts.trash_mode == crate::trash::TrashMode::Trash,
            ));
        }

        // The delete ledger owns the per-item contracts (progress, skip
        // records, freed sums, CleanResult assembly); a fatal per-item
        // error no longer aborts the remaining deletions.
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
    fn find_target_dirs_empty_home_returns_empty() {
        let tmp = TempDir::new().unwrap();
        let result = CargoCleaner::find_target_dirs(tmp.path());
        assert!(result.is_empty());
    }

    #[test]
    fn find_target_dirs_finds_single_target_dir() {
        let tmp = TempDir::new().unwrap();
        let target = tmp.path().join("my-project/target");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("dummy.o"), b"x").unwrap();
        let result = CargoCleaner::find_target_dirs(tmp.path());
        assert_eq!(result.len(), 1);
        assert!(result[0].0.ends_with("my-project/target"));
    }

    #[test]
    fn find_target_dirs_excludes_cargo_registry() {
        let tmp = TempDir::new().unwrap();
        // Create .cargo/registry (should be excluded)
        let reg = tmp.path().join(".cargo/registry/cache/pkg");
        fs::create_dir_all(&reg).unwrap();
        fs::write(reg.join("dummy.crate"), b"x").unwrap();
        // And a real project target dir
        let real = tmp.path().join("my-project/target");
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join("dummy.o"), b"x").unwrap();

        let result = CargoCleaner::find_target_dirs(tmp.path());
        assert!(!result.is_empty());
        for (path, _) in &result {
            assert!(
                !path.to_string_lossy().contains(".cargo"),
                "paths containing .cargo must be excluded: {}",
                path.display()
            );
        }
    }

    #[test]
    fn find_target_dirs_respects_max_depth() {
        let tmp = TempDir::new().unwrap();
        // Create a shallow target dir at depth 2
        let shallow = tmp.path().join("a/target");
        fs::create_dir_all(&shallow).unwrap();
        fs::write(shallow.join("x.o"), b"x").unwrap();
        // Create a deep target dir at depth 6 (beyond max_depth=5)
        let deep = tmp.path().join("a/b/c/d/e/target");
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("y.o"), b"x").unwrap();

        let result = CargoCleaner::find_target_dirs(tmp.path());
        assert!(
            result.iter().any(|(p, _)| p.ends_with("a/target")),
            "shallow target at depth 2 should be found"
        );
        assert!(
            !result.iter().any(|(p, _)| p.ends_with("a/b/c/d/e/target")),
            "deep target at depth 6 must be excluded by max_depth=5"
        );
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
        let reg = tmp.path().join(".cargo/registry/cache/pkg");
        fs::create_dir_all(&reg).unwrap();
        fs::write(reg.join("dummy.crate"), vec![0u8; 1024]).unwrap();
        let target = tmp.path().join("project/target");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("dummy.o"), vec![0u8; 2048]).unwrap();
        let reg_size = dir_size(&tmp.path().join(".cargo/registry/cache"));
        let target_size = dir_size(&target);
        assert!(reg_size > 0 && target_size > 0);
        let expected = reg_size + target_size;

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
        assert!(reg.join("dummy.crate").exists(), "dry-run deletes nothing");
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
        assert!(reg.join("dummy.crate").exists(), "dry-run deletes nothing");
    }

    #[test]
    fn detect_sums_four_fixed_paths_and_ignores_target_dirs() {
        let tmp = tempfile::TempDir::new().unwrap();
        // ~/.cargo layout under fake HOME
        for sub in ["registry/cache/pkg", "registry/src/pkg", "git/db/repo", "git/checkouts/co"] {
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
}
