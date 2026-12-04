use crate::cleaner::{
    CleanResult, Cleaner, ConfirmationRequirement, ScanResult, ScanStatus, SelectableItem,
};
use crate::command::CommandRunner;
use crate::format::dir_size;
use crate::progress::ProgressReporter;
use anyhow::Result;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XcodeSubcategory {
    DerivedData,
    Archives,
}

impl XcodeSubcategory {
    pub fn all() -> Vec<Self> {
        vec![Self::DerivedData, Self::Archives]
    }

    /// `#[allow(dead_code)]`: used in tests (detect_subcategories test).
    #[allow(dead_code)]
    pub fn path(&self, home: &Path) -> PathBuf {
        match self {
            Self::DerivedData => home.join("Library/Developer/Xcode/DerivedData"),
            Self::Archives => home.join("Library/Developer/Xcode/Archives"),
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        // One parse for every accepted spelling (PBI 59): the CLI's `--sub`
        // spellings and the TUI display names both resolve here, so `main`'s
        // seam no longer needs a second display-name re-match.
        match s {
            "derived-data" | "deriveddata" | "DerivedData" => Some(Self::DerivedData),
            "archives" | "Archives" => Some(Self::Archives),
            _ => None,
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::DerivedData => "DerivedData",
            Self::Archives => "Archives",
        }
    }
}

pub struct SubcategoryInfo {
    pub sub: XcodeSubcategory,
    pub path: PathBuf,
    pub size: u64,
}

pub struct XcodeCleaner {
    derived_data: PathBuf,
    archives: PathBuf,
    runner: Box<dyn CommandRunner>,
    subs: Option<Vec<XcodeSubcategory>>,
}

impl XcodeCleaner {
    pub fn new(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self {
            derived_data: home.join("Library/Developer/Xcode/DerivedData"),
            archives: home.join("Library/Developer/Xcode/Archives"),
            runner,
            subs: None,
        }
    }

    pub fn with_subcategories(mut self, subs: Vec<XcodeSubcategory>) -> Self {
        self.subs = Some(subs);
        self
    }

    pub fn detect_subcategories(&self) -> Vec<SubcategoryInfo> {
        XcodeSubcategory::all()
            .into_iter()
            .map(|sub| {
                let path = match sub {
                    XcodeSubcategory::DerivedData => self.derived_data.clone(),
                    XcodeSubcategory::Archives => self.archives.clone(),
                };
                let size = if path.exists() { dir_size(&path) } else { 0 };
                SubcategoryInfo { sub, path, size }
            })
            .collect()
    }

    /// Returns true if an Xcode process is currently running.
    pub fn is_xcode_running(&self) -> bool {
        self.runner
            .run("pgrep", &["-x", "Xcode"])
            .map(|o| o.status.success())
            .unwrap_or(false)
    }
}

impl Cleaner for XcodeCleaner {
    fn risk(&self) -> crate::cleaner::Risk {
        crate::cleaner::Risk::Safe
    }

    fn name(&self) -> &'static str {
        "xcode"
    }

    fn sub_targets(&self) -> Vec<(&'static str, u64)> {
        self.detect_subcategories()
            .into_iter()
            .filter(|info| info.size > 0)
            .map(|info| (info.sub.display_name(), info.size))
            .collect()
    }

    fn supports_item_selection(&self) -> bool {
        true
    }

    fn selectable_items(&self) -> Result<Vec<SelectableItem>> {
        let xcode_running = self.is_xcode_running();
        Ok(self
            .detect_subcategories()
            .into_iter()
            .filter(|info| info.size > 0)
            .map(|info| {
                let running = info.sub == XcodeSubcategory::DerivedData && xcode_running;
                let name = info.sub.display_name().to_string();
                SelectableItem {
                    id: name.clone(),
                    label: name,
                    detail: None,
                    size_bytes: Some(info.size),
                    default_selected: info.sub == XcodeSubcategory::DerivedData,
                    running,
                    warning: if running {
                        Some("Xcode が実行中です".to_string())
                    } else {
                        None
                    },
                }
            })
            .collect())
    }

    fn web_confirmations(
        &self,
        selected_items: Option<&[String]>,
        sub: Option<&str>,
    ) -> Vec<ConfirmationRequirement> {
        let targets_derived_data = if let Some(items) = selected_items {
            items
                .iter()
                .any(|item| XcodeSubcategory::parse(item) == Some(XcodeSubcategory::DerivedData))
        } else if let Some(s) = sub {
            XcodeSubcategory::parse(s) == Some(XcodeSubcategory::DerivedData)
        } else {
            self.subs
                .as_ref()
                .is_none_or(|subs| subs.contains(&XcodeSubcategory::DerivedData))
        };
        if targets_derived_data && self.derived_data.exists() && self.is_xcode_running() {
            vec![ConfirmationRequirement {
                id: "xcode_running".to_string(),
                target: "xcode".to_string(),
                title: "Xcode 実行中の確認".to_string(),
                message: "Xcode が起動中です。DerivedData を削除すると実行中のビルドに問題が生じる可能性があります。続行しますか？".to_string(),
            }]
        } else {
            vec![]
        }
    }

    fn detect(&self) -> ScanResult {
        if let Some(ref subs) = self.subs {
            let total: u64 = subs
                .iter()
                .map(|sub| {
                    let path = match sub {
                        XcodeSubcategory::DerivedData => &self.derived_data,
                        XcodeSubcategory::Archives => &self.archives,
                    };
                    if path.exists() {
                        dir_size(path)
                    } else {
                        0
                    }
                })
                .sum();
            let mut r = ScanResult::new(
                self.name(),
                if total > 0 {
                    ScanStatus::Pruneable(total)
                } else {
                    ScanStatus::NotFound
                },
            );
            if crate::context::is_verbose() {
                r = r.with_target(format!("{:?}", subs));
            }
            return r;
        }
        if !self.derived_data.exists() {
            return ScanResult::new(self.name(), ScanStatus::NotFound);
        }
        let bytes = dir_size(&self.derived_data);
        let mut r = ScanResult::new(
            self.name(),
            if bytes > 0 {
                ScanStatus::Pruneable(bytes)
            } else {
                ScanStatus::Clean
            },
        );
        if crate::context::is_verbose() {
            r = r.with_target(self.derived_data.to_string_lossy().to_string());
        }
        r
    }

    fn clean(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        opts: &crate::cleaner::CleanOptions,
    ) -> Result<CleanResult> {
        let subs: Vec<XcodeSubcategory> = match (&self.subs, &opts.selected_items) {
            (Some(ref s), _) => s.clone(),
            (None, Some(ref items)) => {
                let mut parsed = Vec::new();
                for item in items {
                    if let Some(sub) = XcodeSubcategory::parse(item) {
                        if !parsed.contains(&sub) {
                            parsed.push(sub);
                        }
                    }
                }
                if parsed.is_empty() {
                    return Ok(CleanResult::empty(self.name()));
                }
                parsed
            }
            (None, None) => vec![XcodeSubcategory::DerivedData],
        };

        if !(dry_run && opts.selected_items.is_some())
            && subs.contains(&XcodeSubcategory::DerivedData)
            && self.derived_data.exists()
            && self.is_xcode_running()
        {
            log::warn!("Xcode is running. DerivedData deletion may cause issues.");
            let web_approved = opts
                .approved_confirmations
                .iter()
                .any(|id| id == "xcode_running");
            // The mid-clean check prompts on stderr (warnings above), sharing
            // the interactive y/N skeleton; aborting mid-clean yields an
            // empty result instead of returning early. The is_interactive
            // short-circuit keeps runs that cannot be asked off stdin (the
            // web server disables prompts at boot): they abort
            // deterministically instead of blocking a job thread on the
            // launching terminal or declining by EOF accident.
            if !web_approved
                && (!crate::prompt::is_interactive()
                    || !crate::interactive::confirm("Continue? [y/N] ", &mut std::io::stderr())?)
            {
                println!("Aborted.");
                return Ok(CleanResult::empty(self.name()));
            }
        }

        let mut total_freed = 0u64;
        // OR-in across every deletion: the ledger's outcomes carry the
        // seam-resolved truth.
        let mut uses_trash = false;
        let mut all_skipped: Vec<crate::cleaner::SkippedEntry> = Vec::new();

        for sub in subs {
            let (dir, label, ledger_label) = match sub {
                XcodeSubcategory::DerivedData => {
                    (&self.derived_data, "DerivedData", "xcode/DerivedData")
                }
                XcodeSubcategory::Archives => (&self.archives, "Archives", "xcode/Archives"),
            };

            if !dir.exists() {
                println!("Xcode {label}: not found, skipping");
                continue;
            }

            let entries = match fs::read_dir(dir) {
                Ok(e) => e,
                Err(_) => continue,
            };

            // The caller owns the per-item size computation; the ledger
            // owns the per-item contracts (progress, skip records, freed
            // sums).
            let items: Vec<(PathBuf, u64)> = entries
                .filter_map(|e| e.ok())
                .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                .map(|e| {
                    let p = e.path();
                    (p.clone(), dir_size(&p))
                })
                .collect();

            if items.is_empty() {
                continue;
            }

            if dry_run {
                for (path, size) in &items {
                    let entry_name = path.file_name().unwrap_or_default().to_string_lossy();
                    println!(
                        "[dry-run] would remove: {label}/{entry_name} ({})",
                        crate::format::format_bytes(*size)
                    );
                    // The whole plan rides the result
                    // (not just the web-selected subset), so every preview
                    // reports a real estimate.
                    total_freed += *size;
                }
                continue;
            }

            // One ledger call per subcategory, so the progress label and
            // total stay per-subcategory; the caller merges the results
            // into the single xcode CleanResult. A fatal per-item error no
            // longer aborts the remaining deletions.
            let result = crate::trash::delete_ledger(
                ledger_label,
                reporter,
                &items,
                crate::trash::seam_delete(self.runner.as_ref(), opts.trash_mode),
            );
            total_freed += result.bytes_freed;
            uses_trash |= result.uses_trash;
            all_skipped.extend(result.skipped);
        }

        if dry_run {
            // The planned claim matches what the ledger
            // runs above would resolve from opts.trash_mode — never a
            // fabricated `false` just because nothing was deleted yet.
            uses_trash = total_freed > 0 && opts.trash_mode == crate::trash::TrashMode::Trash;
        }

        Ok(CleanResult {
            name: self.name(),
            bytes_freed: total_freed,
            uses_trash,
            skipped: all_skipped,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::MockRunner;
    use tempfile::TempDir;

    struct PgrepRunner {
        running: bool,
    }
    impl CommandRunner for PgrepRunner {
        fn run(&self, _: &str, _: &[&str]) -> anyhow::Result<std::process::Output> {
            use std::os::unix::process::ExitStatusExt;
            let status = std::process::ExitStatus::from_raw(if self.running { 0 } else { 256 });
            Ok(std::process::Output {
                status,
                stdout: vec![],
                stderr: vec![],
            })
        }
        fn exists(&self, _: &str) -> bool {
            true
        }
    }

    #[test]
    fn detect_not_found_when_missing() {
        let tmp = TempDir::new().unwrap();
        let cleaner = XcodeCleaner::new(tmp.path(), Box::new(MockRunner::new().with_not_found()));
        assert!(matches!(cleaner.detect().status, ScanStatus::NotFound));
    }

    #[test]
    fn detect_pruneable_when_content_exists() {
        let tmp = TempDir::new().unwrap();
        let derived = tmp
            .path()
            .join("Library/Developer/Xcode/DerivedData/ProjectA");
        fs::create_dir_all(&derived).unwrap();
        fs::write(derived.join("f"), b"x").unwrap();

        let cleaner = XcodeCleaner::new(tmp.path(), Box::new(MockRunner::new().with_not_found()));
        assert!(matches!(cleaner.detect().status, ScanStatus::Pruneable(_)));
    }

    #[test]
    fn subcategory_all_returns_two() {
        let all = XcodeSubcategory::all();
        assert_eq!(all.len(), 2);
        assert!(all.contains(&XcodeSubcategory::DerivedData));
        assert!(all.contains(&XcodeSubcategory::Archives));
    }

    #[test]
    fn subcategory_path_derived_data() {
        let home = Path::new("/Users/test");
        let p = XcodeSubcategory::DerivedData.path(home);
        assert!(p.ends_with("Library/Developer/Xcode/DerivedData"));
    }

    #[test]
    fn subcategory_path_archives() {
        let home = Path::new("/Users/test");
        let p = XcodeSubcategory::Archives.path(home);
        assert!(p.ends_with("Library/Developer/Xcode/Archives"));
    }

    #[test]
    fn from_str_derived_data_variants() {
        assert_eq!(
            XcodeSubcategory::parse("derived-data"),
            Some(XcodeSubcategory::DerivedData)
        );
        assert_eq!(
            XcodeSubcategory::parse("deriveddata"),
            Some(XcodeSubcategory::DerivedData)
        );
    }

    #[test]
    fn from_str_archives() {
        assert_eq!(
            XcodeSubcategory::parse("archives"),
            Some(XcodeSubcategory::Archives)
        );
    }

    #[test]
    fn from_str_invalid_returns_none() {
        assert_eq!(XcodeSubcategory::parse("invalid"), None);
        assert_eq!(XcodeSubcategory::parse("simulators"), None);
    }

    #[test]
    fn display_name_is_readable() {
        assert_eq!(XcodeSubcategory::DerivedData.display_name(), "DerivedData");
        assert_eq!(XcodeSubcategory::Archives.display_name(), "Archives");
    }

    #[test]
    fn detect_subcategories_returns_correct_sizes() {
        let tmp = TempDir::new().unwrap();
        let dd = tmp.path().join("Library/Developer/Xcode/DerivedData");
        fs::create_dir_all(dd.join("ProjectA")).unwrap();
        fs::write(dd.join("ProjectA").join("f"), b"x").unwrap();

        let cleaner = XcodeCleaner::new(tmp.path(), Box::new(MockRunner::new().with_not_found()));
        let infos = cleaner.detect_subcategories();
        assert_eq!(infos.len(), 2);
        let dd_info = infos
            .iter()
            .find(|i| i.sub == XcodeSubcategory::DerivedData)
            .unwrap();
        assert!(dd_info.size > 0, "DerivedData should have size > 0");
        let archives_info = infos
            .iter()
            .find(|i| i.sub == XcodeSubcategory::Archives)
            .unwrap();
        assert_eq!(archives_info.size, 0, "Archives should be size 0");
    }

    #[test]
    fn sub_targets_returns_only_existing_subcategories() {
        let tmp = TempDir::new().unwrap();
        let dd = tmp.path().join("Library/Developer/Xcode/DerivedData");
        fs::create_dir_all(dd.join("ProjectA")).unwrap();
        fs::write(dd.join("ProjectA").join("f"), b"x").unwrap();
        // Archives not created — should be filtered out

        let cleaner = XcodeCleaner::new(tmp.path(), Box::new(MockRunner::new().with_not_found()));
        let targets = cleaner.sub_targets();
        assert_eq!(targets.len(), 1, "only DerivedData should appear");
        assert_eq!(targets[0].0, "DerivedData");
        assert!(targets[0].1 > 0, "should have size > 0");
    }

    #[test]
    fn sub_targets_filters_zero_size_entries() {
        let tmp = TempDir::new().unwrap();
        // Neither DerivedData nor Archives exist
        let cleaner = XcodeCleaner::new(tmp.path(), Box::new(MockRunner::new().with_not_found()));
        let targets = cleaner.sub_targets();
        assert!(
            targets.is_empty(),
            "no subcategories should appear when none exist"
        );
    }

    #[test]
    fn clean_selected_subcategory_only_deletes_that_one() {
        // Pin permanent deletion: the Global compat delegator resolves to the
        // default trash mode otherwise, whose backend is TCC-blocked in this
        // sandbox (bytes_freed 0). The test must pin the mode it needs instead
        // of depending on ambient global state.
        let tmp = TempDir::new().unwrap();
        let dd = tmp.path().join("Library/Developer/Xcode/DerivedData");
        let arch = tmp.path().join("Library/Developer/Xcode/Archives");
        fs::create_dir_all(dd.join("P")).unwrap();
        fs::write(dd.join("P").join("f"), b"x").unwrap();
        fs::create_dir_all(arch.join("A")).unwrap();
        fs::write(arch.join("A").join("f"), b"x").unwrap();

        let cleaner = XcodeCleaner::new(tmp.path(), Box::new(PgrepRunner { running: false }))
            .with_subcategories(vec![XcodeSubcategory::DerivedData]);
        let reporter = crate::progress::VerboseProgress::new();
        let opts = crate::cleaner::CleanOptions {
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let result = cleaner.clean(false, &reporter, &opts).unwrap();
        assert!(result.bytes_freed > 0, "should have freed bytes");
        assert!(
            !dd.join("P").exists(),
            "DerivedData subdirectory should be removed"
        );
        assert!(arch.exists(), "Archives should still exist");
    }

    #[test]
    fn is_xcode_running_reflects_pgrep_result() {
        let tmp = TempDir::new().unwrap();
        let cleaner_running =
            XcodeCleaner::new(tmp.path(), Box::new(PgrepRunner { running: true }));
        let cleaner_stopped =
            XcodeCleaner::new(tmp.path(), Box::new(PgrepRunner { running: false }));
        assert!(cleaner_running.is_xcode_running());
        assert!(!cleaner_stopped.is_xcode_running());
    }

    #[test]
    fn clean_aborts_deterministically_while_prompts_are_disabled() {
        // The web server boots with prompts disabled (server::serve): the
        // mid-clean check must then abort WITHOUT reading stdin — a blocked
        // y/N read would hang the job thread on the launching terminal, and
        // an EOF decline would only abort by accident. On a TTY runner this
        // test hangs if the is_interactive short-circuit is removed (ask_yn
        // waits for a line); on a non-TTY runner the empty-result assertions
        // pin the abort contract either way. The clean call sits between the
        // set and the reset with no unwrap, so a failed assert cannot leak
        // the process-global flag into other tests.
        let tmp = TempDir::new().unwrap();
        let dd = tmp.path().join("Library/Developer/Xcode/DerivedData");
        fs::create_dir_all(dd.join("P")).unwrap();
        fs::write(dd.join("P").join("f"), b"x").unwrap();
        let cleaner = XcodeCleaner::new(tmp.path(), Box::new(PgrepRunner { running: true }));
        crate::prompt::set_prompts_disabled(true);
        let result = cleaner.clean(
            false,
            &crate::progress::VerboseProgress::new(),
            &crate::cleaner::CleanOptions::default(),
        );
        crate::prompt::set_prompts_disabled(false);
        let result = result.expect("the abort path is not an error");
        assert_eq!(result.bytes_freed, 0, "the abort frees nothing");
        assert!(result.skipped.is_empty(), "the abort records no skips");
        assert!(dd.join("P").exists(), "DerivedData must survive the abort");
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
    fn selectable_items_reflects_non_zero_subcategories_and_running_state() {
        let tmp = TempDir::new().unwrap();
        let dd = tmp.path().join("Library/Developer/Xcode/DerivedData");
        let arch = tmp.path().join("Library/Developer/Xcode/Archives");
        fs::create_dir_all(dd.join("P")).unwrap();
        fs::write(dd.join("P/f"), vec![0u8; 64]).unwrap();
        fs::create_dir_all(arch.join("A")).unwrap();
        fs::write(arch.join("A/f"), vec![0u8; 32]).unwrap();

        let running_cleaner =
            XcodeCleaner::new(tmp.path(), Box::new(PgrepRunner { running: true }));
        assert!(running_cleaner.supports_item_selection());
        let items = running_cleaner.selectable_items().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "DerivedData");
        assert!(items[0].default_selected);
        assert!(items[0].running);
        assert!(items[0].warning.is_some());
        assert_eq!(items[1].id, "Archives");
        assert!(!items[1].default_selected);
        assert!(!items[1].running);
        assert!(items[1].warning.is_none());

        let stopped_cleaner =
            XcodeCleaner::new(tmp.path(), Box::new(PgrepRunner { running: false }));
        let stopped_items = stopped_cleaner.selectable_items().unwrap();
        assert!(!stopped_items[0].running);
        assert!(stopped_items[0].warning.is_none());
    }

    #[test]
    fn web_confirmations_gates_derived_data_when_xcode_running() {
        let tmp = TempDir::new().unwrap();
        let dd = tmp.path().join("Library/Developer/Xcode/DerivedData");
        fs::create_dir_all(dd.join("P")).unwrap();
        fs::write(dd.join("P/f"), b"x").unwrap();

        let running = XcodeCleaner::new(tmp.path(), Box::new(PgrepRunner { running: true }));
        let dd_sel = [String::from("DerivedData")];
        let arch_sel = [String::from("Archives")];
        assert_eq!(running.web_confirmations(Some(&dd_sel), None).len(), 1);
        assert_eq!(
            running.web_confirmations(Some(&dd_sel), None)[0].id,
            "xcode_running"
        );
        assert_eq!(
            running.web_confirmations(None, Some("derived-data")).len(),
            1
        );
        assert_eq!(running.web_confirmations(None, None).len(), 1);
        assert!(running.web_confirmations(Some(&arch_sel), None).is_empty());
        assert!(running.web_confirmations(None, Some("archives")).is_empty());

        let stopped = XcodeCleaner::new(tmp.path(), Box::new(PgrepRunner { running: false }));
        assert!(stopped.web_confirmations(None, None).is_empty());
    }

    #[test]
    fn selected_items_clean_preview_subset_and_confirmation_gating() {
        let _guard = PromptDisableGuard::new();
        let tmp = TempDir::new().unwrap();
        let dd = tmp.path().join("Library/Developer/Xcode/DerivedData");
        let arch = tmp.path().join("Library/Developer/Xcode/Archives");
        fs::create_dir_all(dd.join("P")).unwrap();
        fs::write(dd.join("P/f"), vec![0u8; 64]).unwrap();
        fs::create_dir_all(arch.join("A")).unwrap();
        fs::write(arch.join("A/f"), vec![0u8; 32]).unwrap();
        let expected_dd = dir_size(&dd);
        let expected_arch = dir_size(&arch);

        let cleaner = XcodeCleaner::new(tmp.path(), Box::new(PgrepRunner { running: true }));
        let dry = cleaner
            .clean(
                true,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions {
                    selected_items: Some(vec!["DerivedData".to_string()]),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(dry.bytes_freed, expected_dd);
        assert!(dd.join("P").exists());

        let empty = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions {
                    trash_mode: crate::trash::TrashMode::Permanent,
                    selected_items: Some(vec![]),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(empty.bytes_freed, 0);

        let arch_only = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions {
                    trash_mode: crate::trash::TrashMode::Permanent,
                    selected_items: Some(vec!["Archives".to_string()]),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(arch_only.bytes_freed, expected_arch);
        assert!(!arch.join("A").exists());
        assert!(dd.join("P").exists());

        let aborted = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions {
                    trash_mode: crate::trash::TrashMode::Permanent,
                    selected_items: Some(vec!["DerivedData".to_string()]),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(aborted.bytes_freed, 0);
        assert!(dd.join("P").exists());

        let approved = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions {
                    trash_mode: crate::trash::TrashMode::Permanent,
                    selected_items: Some(vec!["DerivedData".to_string()]),
                    approved_confirmations: vec!["xcode_running".to_string()],
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(approved.bytes_freed, expected_dd);
        assert!(!dd.join("P").exists());
    }
}
