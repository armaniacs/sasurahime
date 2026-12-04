use crate::cleaner::{CleanResult, Cleaner, ScanResult, ScanStatus, SelectableItem};
use crate::command::CommandRunner;
use crate::format::{dir_size, parse_size_str, SizeUnits};
use crate::progress::ProgressReporter;
use anyhow::Result;
use std::path::{Path, PathBuf};

pub struct OllamaCleaner {
    models_dir: PathBuf,
    runner: Box<dyn CommandRunner>,
}

#[derive(Debug, Clone)]
pub struct OllamaModel {
    pub name: String,
    pub size: u64,
}

impl OllamaCleaner {
    pub fn new(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self {
            models_dir: home.join(".ollama/models"),
            runner,
        }
    }

    pub fn list_models(&self) -> Result<Vec<OllamaModel>> {
        if !self.runner.exists("ollama") {
            return Ok(vec![]);
        }
        let output = self.runner.run("ollama", &["list"])?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut models = Vec::new();
        for line in stdout.lines().skip(1) {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 3 {
                let name = parts[0].to_string();
                // PBI-51: `parse_model_size` returns `None` for unparseable
                // sizes (e.g. an "unknown" SIZE column from a future or
                // localized `ollama list`). Defaulting to 0 bytes here is
                // deliberate, not a silent fallback: `ollama list` output is
                // best-effort and must not fail the whole listing, and a 0
                // keeps `total_size()` sums and freed-bytes reports sane — a
                // zero-size row simply contributes nothing and is never
                // preferred over a parseable size.
                let size = parse_model_size(parts.get(2).unwrap_or(&"0B")).unwrap_or(0);
                models.push(OllamaModel { name, size });
            }
        }
        Ok(models)
    }

    fn total_size(&self) -> u64 {
        if let Ok(models) = self.list_models() {
            let cli_total: u64 = models.iter().map(|m| m.size).sum();
            if cli_total > 0 {
                return cli_total;
            }
        }
        if self.models_dir.exists() {
            dir_size(&self.models_dir)
        } else {
            0
        }
    }
}

/// Parses a model size string from `ollama list` output (e.g. "4.7GB") into
/// bytes using binary units. Returns `None` for unparseable input.
///
/// PBI-51: this used to be a weak local copy of brew's parser that silently
/// returned 0 for garbage via `unwrap_or(0.0)`; it now delegates to the shared
/// [`crate::format::parse_size_str`] and surfaces the failure as `None` so the
/// caller can decide the default explicitly.
fn parse_model_size(s: &str) -> Option<u64> {
    parse_size_str(s, SizeUnits::Binary)
}

impl Cleaner for OllamaCleaner {
    fn risk(&self) -> crate::cleaner::Risk {
        crate::cleaner::Risk::Safe
    }

    fn interactive_gated(&self) -> bool {
        // PBI-52's gate below: the per-model selection must stay
        // interactive, so a non-TTY run (including `--yes`) skips this
        // cleaner. Declared so run_auto names it in the skipped-targets
        // notice (PBI 60).
        true
    }

    fn is_available(&self) -> bool {
        self.runner.exists("ollama")
    }

    fn name(&self) -> &'static str {
        "ollama"
    }

    fn detect(&self) -> ScanResult {
        let bytes = self.total_size();
        if bytes == 0 {
            return ScanResult::new(self.name(), ScanStatus::NotFound);
        }
        let mut r = ScanResult::new(self.name(), ScanStatus::Pruneable(bytes));
        if crate::context::is_verbose() {
            r = r.with_target(self.models_dir.to_string_lossy().to_string());
        }
        r
    }

    fn supports_item_selection(&self) -> bool {
        true
    }

    fn selectable_items(&self) -> Result<Vec<SelectableItem>> {
        if self.runner.exists("ollama") {
            if let Ok(models) = self.list_models() {
                if !models.is_empty() {
                    return Ok(models
                        .into_iter()
                        .map(|m| SelectableItem {
                            id: m.name.clone(),
                            label: m.name,
                            detail: Some("ollama rm".into()),
                            size_bytes: Some(m.size),
                            default_selected: true,
                            running: false,
                            warning: None,
                        })
                        .collect());
                }
            }
        }
        if self.models_dir.exists() {
            let size = dir_size(&self.models_dir);
            if size > 0 {
                return Ok(vec![SelectableItem {
                    id: "models-dir".into(),
                    label: "models (~/.ollama/models)".into(),
                    detail: Some("ディレクトリ削除".into()),
                    size_bytes: Some(size),
                    default_selected: false,
                    running: false,
                    warning: None,
                }]);
            }
        }
        Ok(vec![])
    }

    fn clean(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        opts: &crate::cleaner::CleanOptions,
    ) -> Result<CleanResult> {
        if let Some(ref ids) = opts.selected_items {
            if ids.is_empty() {
                return Ok(CleanResult::empty(self.name()));
            }
            if self.runner.exists("ollama") {
                let models = self.list_models()?;
                if !models.is_empty() {
                    let selected: Vec<OllamaModel> = models
                        .into_iter()
                        .filter(|m| ids.iter().any(|id| id == &m.name))
                        .collect();
                    if selected.is_empty() {
                        return Ok(CleanResult::empty(self.name()));
                    }
                    if dry_run {
                        // `ollama rm` never uses the Trash, so the planned
                        // claim stays `false` — the same truth the real
                        // run's ledger closure reports (PBI 43).
                        let bytes_freed = selected.iter().map(|m| m.size).sum();
                        return Ok(CleanResult::freed(self.name(), bytes_freed, false));
                    }
                    return Ok(self.delete_models(&selected, reporter));
                }
            }
            if self.models_dir.exists() {
                let size = dir_size(&self.models_dir);
                if size > 0 && ids.iter().any(|id| id == "models-dir") {
                    if dry_run {
                        // The fallback delete rides the seam with
                        // opts.trash_mode, so the planned claim resolves
                        // the same way.
                        return Ok(CleanResult::freed(
                            self.name(),
                            size,
                            opts.trash_mode == crate::trash::TrashMode::Trash,
                        ));
                    }
                    return self.clean_fallback(false, opts.trash_mode, reporter);
                }
            }
            return Ok(CleanResult::empty(self.name()));
        }

        if self.runner.exists("ollama") {
            let models = self.list_models()?;
            if models.is_empty() {
                if self.models_dir.exists() && dir_size(&self.models_dir) > 0 {
                    return self.clean_fallback(dry_run, opts.trash_mode, reporter);
                }
                println!("[ollama] no models found");
                return Ok(CleanResult::empty(self.name()));
            }

            if dry_run {
                println!("[ollama] dry-run: {} models", models.len());
                for m in &models {
                    println!(
                        "  would remove: {} ({})",
                        m.name,
                        crate::format::format_bytes(m.size)
                    );
                }
                // The plan's bytes ride the result so
                // the web/GUI previews report a real estimate. The
                // deletion is `ollama rm` (never the Trash), so the
                // planned claim stays `false` — the same truth a real run
                // reports.
                let bytes_freed = models.iter().map(|m| m.size).sum();
                return Ok(CleanResult::freed(self.name(), bytes_freed, false));
            }

            // PBI-52: ollama is classified `Risk::Safe`, so `--yes` selects it
            // for unattended cleaning, but the `MultiSelect::interact()` below
            // fails on a non-TTY stdin with an obscure dialoguer error - a
            // Safe-classified target could never be cleaned by `--yes`. The
            // port owns the non-TTY resolution (PBI 75): on a non-TTY stdin
            // it prints the standard remedy once and returns None, and the
            // clean skips instead of hanging on a hidden prompt.
            let items: Vec<String> = models
                .iter()
                .map(|m| format!("{:<24}  {}", m.name, crate::format::format_bytes(m.size)))
                .collect();
            let defaults: Vec<bool> = vec![true; models.len()];

            println!("\nOllama models in ~/.ollama/models/:\n");
            let Some(selections) =
                crate::prompt::multi_select_or_skip("ollama", reporter, None, &items, &defaults)?
            else {
                return Ok(CleanResult::empty(self.name()));
            };

            let selected: Vec<OllamaModel> =
                selections.into_iter().map(|i| models[i].clone()).collect();
            return Ok(self.delete_models(&selected, reporter));
        }

        self.clean_fallback(dry_run, opts.trash_mode, reporter)
    }
}

impl OllamaCleaner {
    fn delete_models(
        &self,
        selected: &[OllamaModel],
        reporter: &dyn ProgressReporter,
    ) -> CleanResult {
        let items: Vec<(PathBuf, u64)> = selected
            .iter()
            .map(|m| (self.models_dir.join(&m.name), m.size))
            .collect();

        // The CLI deletion rides the same delete ledger as the
        // path-based cleaners: this closure is the CLI adapter
        // (`ollama rm`), and a failure keeps its prose reason — never
        // disguised as a DeleteError (the ledger records it as
        // SkippedEntry(SkipCause::Reason)). `ollama rm` never uses the
        // Trash, so a successful deletion reports uses_trash false
        // (PBI 43 truth).
        crate::trash::delete_ledger(self.name(), reporter, &items, |path: &Path, _size: u64| {
            let name = path
                .strip_prefix(&self.models_dir)
                .unwrap_or(path)
                .to_string_lossy()
                .to_string();
            match Self::remove_model(self.runner.as_ref(), &name) {
                Ok(()) => Ok(crate::trash::DeletionOutcome::Deleted { uses_trash: false }),
                Err(reason) => Ok(crate::trash::DeletionOutcome::SkippedReason(reason)),
            }
        })
    }

    /// Removes a model, checking the exit code (PBI 53): a non-zero exit
    /// or a spawn error must not count as a successful removal.
    fn remove_model(runner: &dyn CommandRunner, name: &str) -> std::result::Result<(), String> {
        match runner.run("ollama", &["rm", name]) {
            Ok(o) if o.status.success() => Ok(()),
            Ok(o) => Err(format!(
                "ollama rm exited with {}",
                o.status.code().unwrap_or(-1)
            )),
            Err(err) => Err(format!("{err:#}")),
        }
    }

    fn clean_fallback(
        &self,
        dry_run: bool,
        mode: crate::trash::TrashMode,
        reporter: &dyn ProgressReporter,
    ) -> Result<CleanResult> {
        let dir = &self.models_dir;
        if !dir.exists() {
            return Ok(CleanResult::empty(self.name()));
        }
        let size = dir_size(dir);
        if dry_run {
            println!(
                "[ollama] would remove: {} ({})",
                dir.display(),
                crate::format::format_bytes(size)
            );
            // The plan's bytes ride the result for the
            // web/GUI previews; the trash claim matches the ledger run
            // below (delete_entries with this mode).
            return Ok(crate::trash::planned_result(
                self.name(),
                &[(dir.to_path_buf(), size)],
                mode == crate::trash::TrashMode::Trash,
            ));
        }
        // The fallback delete rides the delete ledger (PBI 77): progress_init
        // runs with items.len() (PBI 68) and the deletion ticks, a fatal
        // per-item error is recorded as a SkippedEntry (prose reason) via
        // the seam's scope tripwire instead of aborting the clean, and
        // freed/uses_trash follow the ledger contract (freed only sums
        // successes, uses_trash is the OR-in of the outcomes).
        Ok(crate::trash::delete_entries(
            self.name(),
            self.runner.as_ref(),
            reporter,
            mode,
            &[(dir.to_path_buf(), size)],
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::CommandRunner;
    use std::io::IsTerminal;
    use std::os::unix::process::ExitStatusExt;

    // ── ledger migration (PBI 77) ──

    /// A reporter that records the progress calls, so the threading of the
    /// reporter into the fallback delete ledger is observable.
    struct RecordingReporter {
        inits: std::sync::Mutex<Vec<(String, usize)>>,
        ticks: std::sync::Mutex<Vec<(PathBuf, usize, u64)>>,
    }

    impl Default for RecordingReporter {
        fn default() -> Self {
            Self {
                inits: std::sync::Mutex::new(Vec::new()),
                ticks: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    impl crate::progress::ProgressReporter for RecordingReporter {
        fn show_spinner(&self) -> bool {
            false
        }
        fn progress_init(&self, label: &str, total: usize) {
            self.inits.lock().unwrap().push((label.to_string(), total));
        }
        fn progress_tick(&self, path: &Path, current: usize, size_bytes: u64) {
            self.ticks
                .lock()
                .unwrap()
                .push((path.to_path_buf(), current, size_bytes));
        }
        fn progress_finish(&self) {}
    }

    /// An ollama-not-installed cleaner over a populated models dir: the
    /// fallback delete is the only seam this setup owns.
    fn fallback_cleaner(tmp: &tempfile::TempDir) -> OllamaCleaner {
        std::fs::create_dir_all(tmp.path().join(".ollama/models")).unwrap();
        std::fs::write(tmp.path().join(".ollama/models/keep.bin"), vec![0u8; 1024]).unwrap();
        OllamaCleaner::new(tmp.path(), Box::new(MockOllamaRunner::not_installed()))
    }

    impl MockOllamaRunner {
        /// A runner that reports ollama as not installed, so the clean runs
        /// the fallback delete.
        fn not_installed() -> crate::test_helpers::MockRunner {
            crate::test_helpers::MockRunner::new().with_not_found()
        }
    }

    #[test]
    fn clean_fallback_threads_the_reporter_into_the_ledger() {
        // The fallback delete rides the delete ledger: progress_init carries
        // the label and items.len() (PBI 68) and the deletion ticks. Before
        // the ledger migration the reporter had no path into clean_fallback,
        // so the progress tick was structurally absent.
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaner = fallback_cleaner(&tmp);
        let reporter = RecordingReporter::default();
        let opts = crate::cleaner::CleanOptions {
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let r = cleaner.clean(false, &reporter, &opts).unwrap();
        let inits = reporter.inits.lock().unwrap();
        assert_eq!(
            *inits,
            vec![("ollama".to_string(), 1)],
            "progress_init runs once with the label and items.len()"
        );
        let ticks = reporter.ticks.lock().unwrap();
        assert_eq!(ticks.len(), 1, "one tick per deleted entry: {ticks:?}");
        assert_eq!(ticks[0].0, tmp.path().join(".ollama/models"));
        assert!(r.bytes_freed > 0, "the fallback delete freed bytes");
        assert!(!tmp.path().join(".ollama/models/keep.bin").exists());
    }

    #[test]
    fn clean_fallback_records_an_unsafe_models_dir_as_a_skipped_entry() {
        // The `safe_delete(...)?` direct call propagated a fatal per-item
        // error with `?`, aborting the whole clean, and the hand-rolled
        // bookkeeping recorded nothing for it. The ledger records the
        // refusal as a SkippedEntry (prose reason) and the run completes:
        // exit 1 rides the skip record. A tempdir under /tmp never passes
        // is_safe_delete_target (the canonicalized path starts with
        // /private/tmp).
        let tmp = tempfile::TempDir::new_in("/tmp").unwrap();
        let cleaner = fallback_cleaner(&tmp);
        let opts = crate::cleaner::CleanOptions {
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let r = cleaner
            .clean(false, &crate::progress::DeepSuppressReporter, &opts)
            .expect("a fatal per-item error must not abort the clean");
        assert_eq!(r.bytes_freed, 0, "a refused path frees nothing");
        assert!(
            tmp.path().join(".ollama/models/keep.bin").exists(),
            "the unsafe dir must survive"
        );
        assert_eq!(
            r.skipped.len(),
            1,
            "the refusal must be recorded as a SkippedEntry: {:?}",
            r.skipped
        );
        assert_eq!(r.skipped[0].path, tmp.path().join(".ollama/models"));
        assert!(
            matches!(&r.skipped[0].reason, crate::cleaner::SkipCause::Reason(reason) if reason.contains("refusing to delete unsafe path")),
            "the seam refusal rides as prose: {:?}",
            r.skipped[0].reason
        );
        assert_eq!(
            r.exit_code(),
            1,
            "the refusal must surface through the exit code"
        );
    }

    struct MockOllamaRunner {
        list_output: String,
    }
    impl CommandRunner for MockOllamaRunner {
        fn run(&self, program: &str, args: &[&str]) -> Result<std::process::Output> {
            assert_eq!(program, "ollama");
            if args == ["list"] {
                Ok(std::process::Output {
                    status: std::process::ExitStatus::from_raw(0),
                    stdout: self.list_output.as_bytes().to_vec(),
                    stderr: vec![],
                })
            } else if args.first() == Some(&"rm") {
                Ok(std::process::Output {
                    status: std::process::ExitStatus::from_raw(0),
                    stdout: vec![],
                    stderr: vec![],
                })
            } else {
                panic!("unexpected args: {args:?}");
            }
        }
        fn exists(&self, program: &str) -> bool {
            program == "ollama"
        }
    }

    #[test]
    fn list_models_parses_ollama_output() {
        let output = "NAME\tID\tSIZE\tMODIFIED\nllama3.2:3b\tabc123\t2.0GB\t2 days ago\n";
        let runner = MockOllamaRunner {
            list_output: output.to_string(),
        };
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaner = OllamaCleaner::new(tmp.path(), Box::new(runner));
        let models = cleaner.list_models().unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].name, "llama3.2:3b");
        assert_eq!(models[0].size, (2.0_f64 * 1_073_741_824.0) as u64);
    }

    // PBI-51: `parse_model_size` now returns `Option<u64>` (explicit `None`
    // handling instead of a silent 0), so the assertions wrap the value in
    // `Some`; the parsed bytes are unchanged.
    #[test]
    fn parse_model_size_gb() {
        assert_eq!(
            parse_model_size("4.7GB"),
            Some((4.7_f64 * 1_073_741_824.0) as u64)
        );
    }

    #[test]
    fn parse_model_size_mb() {
        assert_eq!(
            parse_model_size("234MB"),
            Some((234.0_f64 * 1_048_576.0) as u64)
        );
    }

    // PBI-51: garbage input must surface as `None` (handled explicitly at the
    // `list_models` call site), not a silent 0 from `unwrap_or(0.0)`.
    #[test]
    fn parse_model_size_garbage_returns_none() {
        assert_eq!(parse_model_size("unknown"), None);
        assert_eq!(parse_model_size(""), None);
        assert_eq!(parse_model_size("12.3.4GB"), None);
    }

    #[test]
    fn list_models_garbage_size_defaults_to_zero_explicitly() {
        let output = "NAME\tID\tSIZE\tMODIFIED\nllama3.2:3b\tabc123\tunknown\t2 days ago\n";
        let runner = MockOllamaRunner {
            list_output: output.to_string(),
        };
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaner = OllamaCleaner::new(tmp.path(), Box::new(runner));
        let models = cleaner.list_models().unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].name, "llama3.2:3b");
        // Explicit call-site default (see comment in `list_models`): an
        // unparseable SIZE column contributes 0 bytes, never a mis-parse.
        assert_eq!(models[0].size, 0);
    }

    // ── PBI 53: exit-code verification for `ollama rm` ──

    #[test]
    fn remove_model_reports_nonzero_exit() {
        let runner = crate::test_helpers::MockRunner::new().with_exit_code("ollama", 1 << 8);
        let err = OllamaCleaner::remove_model(&runner, "llama3.2:3b").unwrap_err();
        assert!(
            err.contains("exited with 1"),
            "the exit code must surface in the reason, got {err}"
        );
    }

    #[test]
    fn remove_model_reports_spawn_failure() {
        let runner = crate::test_helpers::MockRunner::new().with_failure("ollama");
        let err = OllamaCleaner::remove_model(&runner, "llama3.2:3b").unwrap_err();
        assert!(
            err.contains("failed to spawn"),
            "the spawn failure must surface in the reason, got {err}"
        );
    }

    #[test]
    fn clean_skips_interactive_select_without_a_terminal() {
        // The per-cleaner non-TTY pin (PBI 99): on a non-TTY stdin the
        // shared select ritual skips the interactive path, so nothing is
        // deleted and the clean never hangs on a hidden prompt.
        if std::io::stdin().is_terminal() {
            // An interactive `cargo test` would otherwise hang on the prompt.
            return;
        }
        let runner = MockOllamaRunner {
            list_output: "NAME\tID\tSIZE\tMODIFIED\nllama3.2:3b\tabc123\t2.0GB\t2 days ago\n"
                .to_string(),
        };
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaner = OllamaCleaner::new(tmp.path(), Box::new(runner));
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
    }

    struct RecordingOllamaRunner {
        list_output: String,
        calls: std::sync::Mutex<Vec<Vec<String>>>,
    }

    impl CommandRunner for RecordingOllamaRunner {
        fn run(&self, program: &str, args: &[&str]) -> Result<std::process::Output> {
            assert_eq!(program, "ollama");
            self.calls
                .lock()
                .unwrap()
                .push(args.iter().map(|s| s.to_string()).collect());
            if args == ["list"] {
                Ok(std::process::Output {
                    status: std::process::ExitStatus::from_raw(0),
                    stdout: self.list_output.as_bytes().to_vec(),
                    stderr: vec![],
                })
            } else if args.first() == Some(&"rm") {
                Ok(std::process::Output {
                    status: std::process::ExitStatus::from_raw(0),
                    stdout: vec![],
                    stderr: vec![],
                })
            } else {
                panic!("unexpected args: {args:?}");
            }
        }
        fn exists(&self, program: &str) -> bool {
            program == "ollama"
        }
    }

    #[test]
    fn selectable_items_enumerates_cli_models_and_falls_back_to_models_dir() {
        let tmp = tempfile::TempDir::new().unwrap();
        let runner = RecordingOllamaRunner {
            list_output: "NAME\tID\tSIZE\tMODIFIED\nllama3.2:3b\tabc\t2.0GB\t2 days ago\ncodellama:7b\tdef\t4.0GB\t1 day ago\n".to_string(),
            calls: std::sync::Mutex::new(vec![]),
        };
        let cleaner = OllamaCleaner::new(tmp.path(), Box::new(runner));
        assert!(cleaner.supports_item_selection());
        let items = cleaner.selectable_items().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "llama3.2:3b");
        assert_eq!(items[0].detail.as_deref(), Some("ollama rm"));
        assert!(items[0].default_selected);
        assert_eq!(items[1].id, "codellama:7b");

        let fallback = fallback_cleaner(&tmp);
        let expected_fb = dir_size(&tmp.path().join(".ollama/models"));
        let fb_items = fallback.selectable_items().unwrap();
        assert_eq!(fb_items.len(), 1);
        assert_eq!(fb_items[0].id, "models-dir");
        assert!(!fb_items[0].default_selected);
        assert_eq!(fb_items[0].size_bytes, Some(expected_fb));
    }

    #[test]
    fn selected_items_clean_dry_run_and_subset_delete() {
        let tmp = tempfile::TempDir::new().unwrap();
        let list_output = "NAME\tID\tSIZE\tMODIFIED\nllama3.2:3b\tabc\t2.0GB\t2 days ago\ncodellama:7b\tdef\t4.0GB\t1 day ago\n";
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Vec<String>>::new()));

        struct SharedRunner {
            list_output: String,
            calls: std::sync::Arc<std::sync::Mutex<Vec<Vec<String>>>>,
        }
        impl CommandRunner for SharedRunner {
            fn run(&self, program: &str, args: &[&str]) -> Result<std::process::Output> {
                assert_eq!(program, "ollama");
                self.calls
                    .lock()
                    .unwrap()
                    .push(args.iter().map(|s| s.to_string()).collect());
                if args == ["list"] {
                    Ok(std::process::Output {
                        status: std::process::ExitStatus::from_raw(0),
                        stdout: self.list_output.as_bytes().to_vec(),
                        stderr: vec![],
                    })
                } else {
                    Ok(std::process::Output {
                        status: std::process::ExitStatus::from_raw(0),
                        stdout: vec![],
                        stderr: vec![],
                    })
                }
            }
            fn exists(&self, program: &str) -> bool {
                program == "ollama"
            }
        }

        let cleaner = OllamaCleaner::new(
            tmp.path(),
            Box::new(SharedRunner {
                list_output: list_output.to_string(),
                calls: std::sync::Arc::clone(&calls),
            }),
        );

        let dry = cleaner
            .clean(
                true,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions {
                    selected_items: Some(vec!["llama3.2:3b".to_string()]),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(dry.bytes_freed, (2.0_f64 * 1_073_741_824.0) as u64);
        assert!(calls
            .lock()
            .unwrap()
            .iter()
            .all(|args| args.first().map(String::as_str) != Some("rm")));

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

        calls.lock().unwrap().clear();
        let real = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions {
                    selected_items: Some(vec!["llama3.2:3b".to_string()]),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(real.bytes_freed, (2.0_f64 * 1_073_741_824.0) as u64);
        assert!(!real.uses_trash);
        let recorded = calls.lock().unwrap();
        assert!(recorded.contains(&vec!["rm".to_string(), "llama3.2:3b".to_string()]));
        assert!(!recorded.contains(&vec!["rm".to_string(), "codellama:7b".to_string()]));
    }

    #[test]
    fn selected_items_fallback_deletes_only_when_models_dir_selected() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaner = fallback_cleaner(&tmp);
        let expected_fb = dir_size(&tmp.path().join(".ollama/models"));
        let ignored = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions {
                    trash_mode: crate::trash::TrashMode::Permanent,
                    selected_items: Some(vec!["other".to_string()]),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(ignored.bytes_freed, 0);
        assert!(tmp.path().join(".ollama/models/keep.bin").exists());

        let deleted = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions {
                    trash_mode: crate::trash::TrashMode::Permanent,
                    selected_items: Some(vec!["models-dir".to_string()]),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(deleted.bytes_freed, expected_fb);
        assert!(!tmp.path().join(".ollama/models/keep.bin").exists());
    }
}
