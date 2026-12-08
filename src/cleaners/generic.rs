use crate::cleaner::{
    CleanCancelled, CleanOptions, CleanResult, Cleaner, ConfirmationRequirement, PerCleanerFilters,
    Risk, RunningState, ScanResult, ScanStatus, SkipCause, SkippedEntry,
};
use crate::cleaners::age;
#[cfg(test)]
use crate::command::SystemCommandRunner;
use crate::command::{warn_tool_failure, CommandRunner};
use crate::config::Config;
use crate::disk_image::{
    colima_candidates, docker_desktop_candidates, DiskImageNotice, COLIMA_REMEDY, DOCKER_REMEDY,
};
use crate::format::dir_size;
use crate::progress::ProgressReporter;
use crate::prompt::{self, CleanPrompt};
use crate::safety::resolve_env_dir;
use anyhow::Result;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

// Module responsibility boundary (PBI 57): this module carries the two
// CLI-tool cleaner shapes — `CliCleaner` (a tool run with an optional
// detect-dir fallback) and `PathCleaner` (a filesystem path with a size
// threshold). They are different responsibilities, so a split into two
// modules was considered; it was deliberately NOT done here because the
// constructor correspondence test (`constructors_have_matching_primary_...`
// and the per-target dispatch table in `main.rs`) fixes the pair's boundary:
// every named constructor exists on both types and a split would move the
// pairs apart without removing any coupling. The deletion-safety policy
// (PBI 57) and the CLI-fallback adapter now live in their own modules
// (`crate::safety`, `crate::cli_fallback`), so this file no longer carries
// those two responsibilities.

/// Second-confirmation explanation for the colima fallback full delete (PBI
/// 2026-12-06-06). The fallback removes the whole `~/.colima` tree — VM disk
/// images included — while the tool that could prune safely is gone, so one
/// confirm is not enough once real disk images exist (the A9 high-risk
/// finding). Prints above the one-line Confirm prompt, so it never carries
/// the prompt text itself (the dialoguer one-line rule the first confirm
/// already follows).
const COLIMA_FULL_DELETE_SECOND_CONFIRM: &str = "Second confirmation: VM disk images still exist under ~/.colima, so a full delete destroys ALL containers, images and volumes and cannot be undone. The cache-only path (`colima prune --all --force`) needs the tool itself: reinstall colima to prune instead of deleting the whole tree. Declining keeps everything.";

/// Refusal line when the second confirmation cannot be answered (PBI
/// 2026-12-06-06): the TUI suppression and the prompts-disabled web boot both
/// resolve `confirm_on_tty` to `None`, and `None` must refuse — otherwise the
/// suppression would open a one-confirm loophole around the double gate.
const COLIMA_SECOND_CONFIRM_SKIP: &str =
    "[colima] full VM-disk delete needs a second confirmation - skipping. Run `sasurahime clean colima` interactively.";

/// A cleaner that delegates the actual cleaning to an external CLI tool
/// (`program args`). When constructed with a `detect_dir`, the size is
/// measured from the filesystem and a missing tool falls back to deleting
/// that directory (when `fallback_delete` is set).
pub struct CliCleaner {
    display_name: &'static str,
    program: &'static str,
    args: &'static [&'static str],
    /// Commands run after the main one. Each entry is (program, args,
    /// failure remedy). A failure is non-fatal: it prints a warning and
    /// the remedy, then the clean continues.
    extra_commands: Vec<(&'static str, &'static [&'static str], Option<&'static str>)>,
    detect_dir: Option<PathBuf>,
    runner: Box<dyn CommandRunner>,
    /// Optional confirmation prompt shown before cleaning on an interactive TTY.
    /// Explanation printed above the confirm prompt. The Confirm prompt
    /// itself is a short "Proceed?" line — a long Confirm prompt wraps, and
    /// dialoguer only clears one terminal line, doubling the message.
    confirm_message: Option<&'static str>,
    /// If true and the CLI tool is not found, fall back to deleting detect_dir directly.
    fallback_delete: bool,
    /// Sparse VM disk image that pruning inside the VM may not shrink.
    notice: Option<DiskImageNotice>,
    /// Risk classification (defaults to Moderate via `new`).
    risk: Risk,
}

/// A cleaner that removes a fixed list of directories, with optional age and
/// size filters. Never invokes the target tool; the runner is only used for
/// `chflags`.
pub struct PathCleaner {
    display_name: &'static str,
    dirs: Vec<PathBuf>,
    runner: Box<dyn CommandRunner>,
    /// Skip entries with mtime newer than this many days (None = no filter).
    older_than_days: Option<u32>,
    /// Skip entries with total size below this many MiB (None = no filter).
    larger_than_mb: Option<u64>,
    /// Risk classification (defaults to Moderate via `new`).
    risk: Risk,
}

impl CliCleaner {
    fn new(
        display_name: &'static str,
        program: &'static str,
        args: &'static [&'static str],
        runner: Box<dyn CommandRunner>,
    ) -> Self {
        Self {
            display_name,
            program,
            args,
            extra_commands: Vec::new(),
            detect_dir: None,
            runner,
            confirm_message: None,
            fallback_delete: false,
            notice: None,
            risk: Risk::Moderate,
        }
    }

    fn with_detect_dir(
        display_name: &'static str,
        program: &'static str,
        args: &'static [&'static str],
        detect_dir: PathBuf,
        runner: Box<dyn CommandRunner>,
    ) -> Self {
        Self {
            detect_dir: Some(detect_dir),
            ..Self::new(display_name, program, args, runner)
        }
    }

    pub fn with_notice(mut self, notice: DiskImageNotice) -> Self {
        self.notice = Some(notice);
        self
    }

    /// Override the risk classification (default Moderate).
    pub fn with_risk(mut self, risk: Risk) -> Self {
        self.risk = risk;
        self
    }

    /// Add commands run after the main one. Each entry is (program, args,
    /// failure remedy); the remedy prints when the command fails. Extras
    /// run only for cleaners constructed with a detect_dir — the
    /// no-detect-dir clean branch never executes them.
    pub fn with_extra_commands(
        mut self,
        cmds: Vec<(&'static str, &'static [&'static str], Option<&'static str>)>,
    ) -> Self {
        self.extra_commands.extend(cmds);
        self
    }
}

impl PathCleaner {
    fn new(display_name: &'static str, dirs: Vec<PathBuf>, runner: Box<dyn CommandRunner>) -> Self {
        Self {
            display_name,
            dirs,
            runner,
            older_than_days: None,
            larger_than_mb: None,
            risk: Risk::Moderate,
        }
    }

    /// Override the risk classification (default Moderate).
    pub fn with_risk(mut self, risk: Risk) -> Self {
        self.risk = risk;
        self
    }
}

impl CliCleaner {
    // ── CLI-delegating cleaners (external tool does the cleaning) ──

    pub fn bun(runner: Box<dyn CommandRunner>) -> Self {
        Self::new("bun", "bun", &["pm", "cache", "rm"], runner)
    }

    pub fn go(runner: Box<dyn CommandRunner>) -> Self {
        Self::new("go", "go", &["clean", "-cache"], runner)
    }

    pub fn pip(runner: Box<dyn CommandRunner>) -> Self {
        Self::new("pip", "pip", &["cache", "purge"], runner)
    }

    pub fn npm(runner: Box<dyn CommandRunner>) -> Self {
        Self::new("npm", "npm", &["cache", "clean", "--force"], runner)
    }

    pub fn yarn(runner: Box<dyn CommandRunner>) -> Self {
        Self::new("yarn", "yarn", &["cache", "clean"], runner)
    }

    pub fn pnpm(runner: Box<dyn CommandRunner>) -> Self {
        Self::new("pnpm", "pnpm", &["store", "prune"], runner)
    }

    pub fn deno(runner: Box<dyn CommandRunner>) -> Self {
        Self::new("deno", "deno", &["cache", "-r"], runner)
    }

    pub fn pipx(runner: Box<dyn CommandRunner>) -> Self {
        Self::new("pipx", "pipx", &["cache", "purge"], runner)
    }

    pub fn docker(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self::new("docker", "docker", &["system", "prune", "-f"], runner).with_notice(
            DiskImageNotice::new("docker", docker_desktop_candidates(home), DOCKER_REMEDY),
        )
    }

    pub fn orbstack(runner: Box<dyn CommandRunner>) -> Self {
        Self::new("orbstack", "orb", &["prune"], runner)
    }

    pub fn gem(runner: Box<dyn CommandRunner>) -> Self {
        Self::new("gem", "gem", &["cleanup"], runner)
    }

    pub fn bundle(runner: Box<dyn CommandRunner>) -> Self {
        Self::new("bundle", "bundle", &["clean"], runner)
    }

    pub fn dotnet(runner: Box<dyn CommandRunner>) -> Self {
        Self::new(
            "dotnet",
            "dotnet",
            &["nuget", "locals", "all", "--clear"],
            runner,
        )
    }

    pub fn simulator(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self::with_detect_dir(
            "simulator",
            "xcrun",
            &["simctl", "delete", "unavailable"],
            home.join("Library/Developer/CoreSimulator"),
            runner,
        )
    }

    pub fn colima_prune(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self {
            confirm_message: Some(
                "Prunes cached Colima assets and asks the running VM to discard unused disk blocks (fstrim); no containers, images or volumes are deleted. If colima is not found, the ~/.colima directory (including its VM disk) is deleted instead.",
            ),
            fallback_delete: true,
            ..Self::with_detect_dir(
                "colima",
                "colima",
                &["prune", "--all", "--force"],
                home.join(".colima"),
                runner,
            )
            // Prune only clears colima's downloaded-asset cache; the space
            // the detection measures lives in the VM's sparse disk images,
            // which shrink only when the VM discards unused blocks.
            // Non-fatal: with the VM stopped the remedy prints and the
            // prune-only freed bytes are still reported.
            .with_extra_commands(vec![(
                "colima",
                &["ssh", "--", "sudo", "fstrim", "-av"],
                Some(COLIMA_REMEDY),
            )])
            .with_risk(Risk::Risky)
        }
        .with_notice(DiskImageNotice::new(
            "colima",
            colima_candidates(home),
            COLIMA_REMEDY,
        ))
    }

    pub fn cocoapods(runner: Box<dyn CommandRunner>) -> Self {
        Self::new("cocoapods", "pod", &["cache", "clean", "--all"], runner)
    }

    pub fn maven(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self::with_detect_dir(
            "maven",
            "mvn",
            &["dependency:purge-local-repository"],
            home.join(".m2/repository"),
            runner,
        )
    }

    pub fn conda(runner: Box<dyn CommandRunner>) -> Self {
        Self::new("conda", "conda", &["clean", "--all", "-y"], runner)
    }

    pub fn flutter(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        let cache = resolve_env_dir("PUB_CACHE", "", home.join(".pub-cache"), "flutter");
        Self::with_detect_dir("flutter", "dart", &["pub", "cache", "clean"], cache, runner)
    }

    pub fn poetry(runner: Box<dyn CommandRunner>) -> Self {
        Self::new("poetry", "poetry", &["cache", "clear", "--all"], runner)
    }
}

impl PathCleaner {
    // ── path-based cleaners (fixed directory list, optional filters) ──

    pub fn node_gyp(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self::new(
            "node-gyp",
            vec![
                home.join(".cache/node-gyp"),
                home.join("Library/Caches/node-gyp"),
            ],
            runner,
        )
    }

    pub fn spm_cache(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        let cache = home.join("Library/Caches/org.swift.swiftpm");
        Self::new("spm", vec![cache], runner)
    }

    pub fn trash(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self::new("trash", vec![home.join(".Trash")], runner)
    }

    pub fn downloads(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self::new("downloads", vec![home.join("Downloads")], runner)
            .with_older_than(30)
            .with_risk(Risk::Manual)
    }

    pub fn cargo_registry(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self::new(
            "cargo-registry",
            vec![home.join(".cargo/registry/cache")],
            runner,
        )
    }

    pub fn vscode_extensions(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self::new(
            "vscode-extensions",
            vec![home.join(".vscode/extensions")],
            runner,
        )
    }

    pub fn terraform(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        let cache = resolve_env_dir(
            "TF_PLUGIN_CACHE_DIR",
            "",
            home.join(".terraform.d/plugin-cache"),
            "terraform",
        );
        Self::new("terraform", vec![cache], runner)
    }

    pub fn volta(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self::new("volta", vec![home.join(".volta/cache")], runner)
    }

    pub fn sbt(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self::new(
            "sbt",
            vec![home.join(".sbt"), home.join(".ivy2/cache")],
            runner,
        )
    }

    pub fn tree_sitter(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self::new("tree-sitter", vec![home.join(".cache/tree-sitter")], runner)
    }

    pub fn act(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        let cache_dir = resolve_env_dir("ACT_CACHE_DIR", "", home.join(".cache/act"), "act");
        Self::new("act", vec![cache_dir], runner).with_risk(Risk::Safe)
    }
}

impl PathCleaner {
    /// Create a `DeleteDirs` cleaner with a given display name and target path.
    /// The runner is a no-op since path cleaners never invoke target commands.
    #[cfg(test)]
    pub fn delete_dirs(name: &'static str, path: PathBuf) -> Self {
        Self::new(name, vec![path], Box::new(SystemCommandRunner))
    }

    /// Apply an age filter: only entries with mtime older than `days` days
    /// will be included in detect/clean.
    pub fn with_older_than(mut self, days: u32) -> Self {
        self.older_than_days = Some(days);
        self
    }

    /// Apply a size filter: only entries with total size >= `mb` MiB
    /// will be included in detect/clean.
    pub fn with_larger_than(mut self, mb: u64) -> Self {
        self.larger_than_mb = Some(mb);
        self
    }

    /// Apply per-cleaner config filters from the parsed config file.
    /// Looks up `self.name()` in `config.per_cleaner` and applies
    /// `older_than_days` and `larger_than_mb` if present.
    pub fn with_config(self, config: &Config) -> Self {
        let name = self.name();
        if let Some(pcc) = config.per_cleaner.get(name) {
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

    fn primary_target_display(&self) -> Option<String> {
        self.dirs.first().map(|d| d.to_string_lossy().to_string())
    }
}

impl CliCleaner {
    fn primary_target_display(&self) -> Option<String> {
        self.detect_dir
            .as_ref()
            .map(|d| d.to_string_lossy().to_string())
    }
}

impl Cleaner for CliCleaner {
    fn per_cleaner_filters(&self) -> PerCleanerFilters {
        PerCleanerFilters::None
    }

    fn is_available(&self) -> bool {
        self.detect_dir.is_some() && self.fallback_delete || self.runner.exists(self.program)
    }

    fn advisory(&self) -> Option<String> {
        self.notice.as_ref().and_then(|n| n.render())
    }

    fn risk(&self) -> Risk {
        self.risk
    }

    fn name(&self) -> &'static str {
        self.display_name
    }

    fn detect(&self) -> ScanResult {
        let make_result = |status| {
            let mut r = ScanResult::new(self.name(), status);
            if crate::context::is_verbose() {
                r.primary_target = self.primary_target_display();
            }
            r
        };

        match &self.detect_dir {
            Some(detect_dir) => {
                if !detect_dir.exists()
                    || (!self.runner.exists(self.program) && !self.fallback_delete)
                {
                    return make_result(ScanStatus::NotFound);
                }
                let bytes = crate::scan_cache::cached_dir_size(detect_dir);
                make_result(if bytes > 0 {
                    ScanStatus::Pruneable(bytes)
                } else {
                    ScanStatus::Clean
                })
            }
            None => {
                if !self.runner.exists(self.program) {
                    return make_result(ScanStatus::NotFound);
                }
                // The tool is installed but detect cannot measure a byte count
                // without running it: report unknown instead of a lying 0 B.
                make_result(ScanStatus::Unknown)
            }
        }
    }

    /// Cleans with the run's options: `opts.trash_mode` is the resolved
    /// deletion mode for the fallback delete, so the seam outcome and the
    /// actual deletion can never disagree (the `CleanOptions` contract).
    fn web_confirmations(
        &self,
        _selected_items: Option<&[String]>,
        _sub: Option<&str>,
    ) -> Vec<ConfirmationRequirement> {
        if self.confirm_message.is_some() {
            vec![ConfirmationRequirement {
                id: format!("{}_full_delete", self.name()),
                target: self.name().to_string(),
                title: format!("{} の削除確認", self.display_name),
                message: format!(
                    "{} のコンテナ・キャッシュデータをすべて削除します。必要なコンテナが動作中でないか確認してください。",
                    self.display_name
                ),
            }]
        } else {
            vec![]
        }
    }

    fn clean(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        opts: &CleanOptions,
    ) -> Result<CleanResult> {
        let web_approved = self.confirm_message.is_some()
            && opts
                .approved_confirmations
                .iter()
                .any(|c| c == &format!("{}_full_delete", self.name()));
        self.clean_with_mode(dry_run, reporter, opts.trash_mode, web_approved)
    }
}

impl CliCleaner {
    /// The dispatcher (PBI 81): the confirm gate and the routing between
    /// the two internal seams below — `run_tool` (the external tool does
    /// the cleaning) and `fallback_delete_dir` (the tool is gone, delete
    /// the detect_dir tree). The external seam (`Cleaner::clean` and this
    /// private body's signature) is unchanged, and the only caller of this
    /// body is `clean()` above.
    ///
    /// The confirm gate runs here, once, before either seam: it covers the
    /// tool run and the fallback delete alike, and still runs before any
    /// dry-run print (a TTY `clean colima --dry-run` prompts, unchanged).
    /// Skipped when running under the interactive TUI (which already
    /// asked for confirmation) or when stdin is not a terminal.
    /// PBI 69 (WHY the skip is not enough): the TUI's suppression
    /// means the user already confirmed on a terminal, but a
    /// non-TTY stdin means the confirm cannot be shown at all.
    /// When this cleaner's destructive action (see the fallback
    /// delete below) is reachable on that non-TTY stdin, the
    /// refusal gate there stops it instead — colima's full
    /// deletion may only run on a TTY where the confirm was
    /// actually answered.
    fn clean_with_mode(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        mode: crate::trash::TrashMode,
        web_approved: bool,
    ) -> Result<CleanResult> {
        let program = self.program;
        let args = self.args;
        if let Some(msg) = &self.confirm_message {
            // The gate rides the port (PBI 81): the TTY resolution, the
            // TUI-suppression check, the explanation placement, and the
            // one-line Confirm prompt are owned by prompt.rs. None = the
            // confirm could not be shown — proceed silently, and the
            // non-TTY floor at the fallback delete (below) still refuses
            // the deletion. PBI 69 (WHY the silent proceed is not
            // enough): the TUI's suppression means the user already
            // confirmed on a terminal, but a non-TTY stdin means the
            // confirm cannot be shown at all. When this cleaner's
            // destructive action is reachable on that non-TTY stdin, the
            // refusal gate there stops it instead — colima's full
            // deletion may only run on a TTY where the confirm was
            // actually answered.
            if let Some(confirmed) = CleanPrompt::confirm_on_tty(reporter, msg)? {
                if !confirmed {
                    println!("{}: cancelled", self.display_name);
                    eprintln!("  $ {program} {}", args.join(" "));
                    return Err(anyhow::Error::from(CleanCancelled));
                }
            }
        }
        match &self.detect_dir {
            // The tool is gone and the fallback delete is reachable:
            // concept B.
            Some(detect_dir)
                if !self.runner.exists(program) && self.fallback_delete && detect_dir.exists() =>
            {
                self.fallback_delete_dir(dry_run, detect_dir, reporter, mode, web_approved)
            }
            // Concept A: the external tool does the cleaning — run_tool
            // also owns the not-found skip and the dry-run prints for both
            // shapes.
            detect_dir => self.run_tool(dry_run, detect_dir.as_deref()),
        }
    }

    /// Concept A (PBI 81): the external tool does the cleaning. Nothing is
    /// deleted here — the freed delta over the detect_dir is filesystem
    /// measurement only. `detect_dir` is `None` for the plain cache-prune
    /// cleaners (bun/go/pip/...), `Some` for the ones that measure a delta
    /// and run the extra follow-up commands: extras run only for cleaners
    /// constructed with a detect_dir (the `with_extra_commands` contract).
    /// The seam claims no trash and takes no mode — it never deletes — and
    /// a non-zero exit is warn+continue (fatal only when the tool cannot
    /// be spawned). The reporter is not needed either: there is no prompt
    /// and no delete-ledger progress on this path.
    fn run_tool(&self, dry_run: bool, detect_dir: Option<&Path>) -> Result<CleanResult> {
        let program = self.program;
        let args = self.args;
        if !self.runner.exists(program) {
            println!("{}: not found, skipping", self.display_name);
            return Ok(CleanResult::empty(self.name()));
        }
        if dry_run {
            println!("[dry-run] would run: {program} {}", args.join(" "));
            if let Some(detect_dir) = detect_dir {
                let size_before = if detect_dir.exists() {
                    dir_size(detect_dir)
                } else {
                    0
                };
                if size_before > 0 {
                    println!(
                        "[dry-run] would free: {}",
                        crate::format::format_bytes(size_before)
                    );
                }
            }
            return Ok(CleanResult::empty(self.name()));
        }
        println!("$ {program} {}", args.join(" "));
        // Measure the sparse disk image before any command runs: the
        // after-clean notice must diff the pre-clean allocation.
        let image_before = self.notice.as_ref().map_or(0, |n| n.physical_total());
        let size_before = match detect_dir {
            Some(detect_dir) if detect_dir.exists() => dir_size(detect_dir),
            _ => 0,
        };
        // PBI 2026-12-06-06 (colima ordered teardown): probe the running
        // state first — the stop/branch decision rides on `colima status`
        // with the fail-closed pgrep guard behind it — and record a racing
        // brew service as a skipped entry instead of competing with it.
        // Both probes are read-only. Non-colima cleaners skip all of this,
        // so their call sequence is byte-identical.
        let colima_state = if self.is_colima() {
            Some(self.colima_running_state())
        } else {
            None
        };
        let mut colima_skips: Vec<SkippedEntry> = Vec::new();
        if self.is_colima() {
            if let Some(skip) = self.colima_brew_service_skip() {
                eprintln!("[{}] {}", self.display_name, skip.reason);
                colima_skips.push(skip);
            }
        }
        let output = self.runner.run(program, args)?;
        let success = output.status.success();
        if !success {
            let _ = warn_tool_failure(
                &mut std::io::stderr(),
                self.display_name,
                program,
                args,
                &output,
                None,
            );
            // A failed prune over a measurable tree is a half-complete run:
            // keep warn+continue (fatal only when the tool cannot be
            // spawned) but say so in the skip channel instead of reporting a
            // clean success. With nothing measurable the old warn-only
            // contract stays, so tool-missing-shaped runs keep their code.
            if self.is_colima() && size_before > 0 {
                if let Some(detect_dir) = detect_dir {
                    let reason = "colima prune failed; the VM disk was left untouched - see the warning above";
                    eprintln!("[{}] {reason}", self.display_name);
                    colima_skips.push(SkippedEntry {
                        path: detect_dir.to_path_buf(),
                        reason: SkipCause::Reason(reason.to_string()),
                    });
                }
            }
        }
        let mut freed = 0;
        if let Some(detect_dir) = detect_dir {
            // A stopped VM cannot discard blocks: skip the fstrim follow-up
            // explicitly (prune-only result) instead of failing into it.
            // An Unknown VM is held the same way: trimming against
            // unconfirmed liveness risks racing a live VM, so prune-only
            // plus an explicit re-run note — never a silent trim.
            // The destructive stop/delete/uninstall steps from the field
            // recipe stay manual: this cleaner never runs them, it only
            // refuses to race a live VM and to trim a stopped or
            // unverifiable one.
            let fstrim_hold: Option<&str> = match colima_state {
                Some(RunningState::Stopped) => Some("colima VM is stopped (`colima status` reports no live VM): ran prune only, skipped fstrim - start the VM and re-run to discard disk blocks"),
                Some(RunningState::Unknown) => Some("colima liveness unknown (`colima status` and pgrep both inconclusive): ran prune only, skipped fstrim - re-run to discard disk blocks once the VM state is certain"),
                _ => None,
            };
            for (extra_program, extra_args, remedy) in &self.extra_commands {
                if let Some(reason) = fstrim_hold {
                    if self.is_colima() && *extra_program == "colima" {
                        eprintln!("[{}] {reason}", self.display_name);
                        colima_skips.push(SkippedEntry {
                            path: detect_dir.to_path_buf(),
                            reason: SkipCause::Reason(reason.to_string()),
                        });
                        continue;
                    }
                }
                println!("$ {extra_program} {}", extra_args.join(" "));
                match self.runner.run(extra_program, extra_args) {
                    Ok(output) if !output.status.success() => {
                        let _ = warn_tool_failure(
                            &mut std::io::stderr(),
                            self.display_name,
                            extra_program,
                            extra_args,
                            &output,
                            *remedy,
                        );
                        if self.is_colima() && size_before > 0 {
                            let reason = "colima fstrim failed after prune (half-complete): disk blocks were not discarded - start the VM and re-run";
                            eprintln!("[{}] {reason}", self.display_name);
                            colima_skips.push(SkippedEntry {
                                path: detect_dir.to_path_buf(),
                                reason: SkipCause::Reason(reason.to_string()),
                            });
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        // A spawn failure has no Output to relay, so this
                        // wording stays here instead of the shared helper.
                        eprintln!(
                            "[{}] warning: `{} {}` failed: {e}",
                            self.display_name,
                            extra_program,
                            extra_args.join(" ")
                        );
                        if let Some(remedy) = remedy {
                            eprintln!("[{}] {remedy}", self.display_name);
                        }
                        if self.is_colima() && size_before > 0 {
                            let reason = "colima fstrim could not run after prune (half-complete): disk blocks were not discarded - start the VM and re-run";
                            eprintln!("[{}] {reason}", self.display_name);
                            colima_skips.push(SkippedEntry {
                                path: detect_dir.to_path_buf(),
                                reason: SkipCause::Reason(reason.to_string()),
                            });
                        }
                    }
                }
            }
            let size_after = if detect_dir.exists() {
                dir_size(detect_dir)
            } else {
                0
            };
            freed = size_before.saturating_sub(size_after);
            if freed > 0 {
                println!("Freed: {}", crate::format::format_bytes(freed));
            }
        }
        self.maybe_print_after_clean_notice(success, image_before);
        let mut result = CleanResult::freed(self.name(), freed, false);
        result.skipped.extend(colima_skips);
        Ok(result)
    }

    /// The success-only after-clean notice (PBI 81): the disk-image notice
    /// diffs the pre-clean allocation (`image_before`, measured before any
    /// command runs) against the current physical total. The notice must
    /// stay live on the detect_dir clean path: `Freed:` measures the cache
    /// directory, not the VM's sparse disk image, and fstrim only reclaims
    /// unused blocks — the image file itself often does not shrink, which
    /// is exactly what the message reports (with the remedy when it does
    /// not). Success-only, same on both former branches; colima is the
    /// only cleaner with both a detect_dir and a notice.
    fn maybe_print_after_clean_notice(&self, success: bool, image_before: u64) {
        if !success {
            return;
        }
        if let Some(msg) = self
            .notice
            .as_ref()
            .and_then(|n| n.after_clean_message(image_before, n.physical_total()))
        {
            println!("{msg}");
        }
    }

    /// Concept B (PBI 81): the tool is gone — delete the detect_dir tree.
    /// Carries the PBI 69 non-TTY refusal gate (below), the TOCTOU
    /// revalidation, and the seam-truth CleanResult. `mode` is the run's
    /// resolved deletion mode (the CleanOptions contract): only this seam
    /// receives it, so the seam outcome and the actual deletion can never
    /// disagree.
    fn fallback_delete_dir(
        &self,
        dry_run: bool,
        detect_dir: &Path,
        reporter: &dyn ProgressReporter,
        mode: crate::trash::TrashMode,
        web_approved: bool,
    ) -> Result<CleanResult> {
        let size_before = if detect_dir.exists() {
            dir_size(detect_dir)
        } else {
            0
        };
        if dry_run {
            println!(
                "[dry-run] would remove: {} ({} bytes)",
                detect_dir.display(),
                crate::format::format_bytes(size_before)
            );
            // Only this file-origin path can size its plan; the tool branch stays at
            // the not-computed 0.
            // PBI 2026-12-06-06: name the double gate up front while VM
            // disks exist, plus the cache-only alternative for the plan.
            if self.is_colima() && self.colima_vm_disk_exists() {
                println!(
                    "[colima] note: VM disk images exist, so the real delete needs two confirmations (declining keeps everything). The cache-only alternative is reinstalling colima and running `colima prune --all --force`."
                );
            }
            return Ok(crate::trash::planned_result(
                self.name(),
                &[(detect_dir.to_path_buf(), size_before)],
                mode == crate::trash::TrashMode::Trash,
            ));
        }
        // PBI 69 (WHY): this fallback delete removes the
        // whole detect_dir tree — for colima, ~/.colima
        // including the VM's disk images. That full
        // deletion is the destructive action this
        // cleaner's confirm exists for, and it must only
        // run on a TTY: a non-TTY stdin cannot show the
        // confirm (the gate above silently skips it), so
        // refuse here with the standard remedy instead of
        // deleting unconfirmed — the same non-TTY floor
        // as ios-backup and apfs-snapshot. Only cleaners
        // that declare a confirm are gated: the run-CLI
        // path (a real `colima prune`) is a tool
        // invocation, not the deletion.
        if self.confirm_message.is_some() && !web_approved && !prompt::is_interactive() {
            let _ = crate::prompt::write_not_a_terminal_remedy(
                &mut std::io::stderr(),
                self.display_name,
            );
            return Ok(CleanResult::empty(self.name()));
        }
        // PBI 2026-12-06-06: the fallback removes the whole ~/.colima tree,
        // VM disks included. While disk images exist that full delete needs a
        // SECOND explicit answer on top of the gate above: the TUI
        // suppression and the prompts-disabled boot both resolve the ask to
        // None, and None refuses here — otherwise the suppression would open
        // a one-confirm loophole around the double gate. Web approval already
        // is an explicit check, so it bypasses the second ask.
        if self.is_colima() && !web_approved && self.colima_vm_disk_exists() {
            eprintln!(
                "[colima] VM disk images still exist under {}: declining keeps everything.",
                detect_dir.display()
            );
            match CleanPrompt::confirm_on_tty(reporter, COLIMA_FULL_DELETE_SECOND_CONFIRM)? {
                Some(true) => {}
                Some(false) => {
                    println!("{}: cancelled", self.display_name);
                    return Err(anyhow::Error::from(CleanCancelled));
                }
                None => {
                    eprintln!("{COLIMA_SECOND_CONFIRM_SKIP}");
                    return Ok(CleanResult::empty(self.name()));
                }
            }
        }
        // There is no caller-side unsafe-path guard here anymore: the
        // seam's scope tripwire refuses the same paths at deletion
        // time, and the ledger records the refusal as a skipped
        // entry (prose reason) and continues — the skip channel
        // and the deleted-path audit trail stay consistent with
        // every other ledger user.
        Ok(crate::trash::delete_entries(
            self.display_name,
            self.runner.as_ref(),
            reporter,
            mode,
            &[(detect_dir.to_path_buf(), size_before)],
        ))
    }
}

impl CliCleaner {
    // ── PBI 2026-12-06-06: colima ordered full delete ──
    //
    // Scope decision (recorded): the destructive stop/delete/uninstall steps
    // from the field recipe stay manual — this cleaner never runs `colima
    // stop`, `colima delete`, or `brew uninstall`. What it orders is the safe
    // teardown it owns: running-state probe → brew-services awareness →
    // prune → fstrim-or-explicit-skip, with the whole-tree fallback last
    // behind the VM-disk check and the double confirmation. Turning `clean
    // colima` into an uninstaller would contradict the prune contract the
    // confirm message and the registry risk table pin (`Risk::Risky`,
    // never unattended).

    /// Whether this cleaner is the colima ordered-teardown cleaner. Every
    /// colima-specific branch rides on this predicate, so the generic prune
    /// cleaners (bun/go/...) keep byte-identical behavior.
    fn is_colima(&self) -> bool {
        self.display_name == "colima"
    }

    /// Colima running-state probe: `colima status` exit 0 means the VM is
    /// live (the check scripts in the wild rely on the same exit-code
    /// contract). Anything else defers to the fail-closed pgrep guard over
    /// the colima/lima processes. Read-only: never starts, stops, or
    /// deletes anything.
    fn colima_running_state(&self) -> RunningState {
        match self.runner.run("colima", &["status"]) {
            Ok(out) if out.status.success() => RunningState::Running,
            _ => crate::cleaner::running_state(&["colima", "lima"], self.runner.as_ref()),
        }
    }

    /// `brew services` awareness: when brew reports colima as a started
    /// service, racing it with a prune risks the re-creation loop from the
    /// field report, so record a skipped entry naming the safe fix (`brew
    /// services stop colima`) and let the prune still run. Read-only: never
    /// stops the service itself. `None` when brew is absent, the list fails,
    /// or colima is not a started service.
    fn colima_brew_service_skip(&self) -> Option<SkippedEntry> {
        if !self.runner.exists("brew") {
            return None;
        }
        let out = self.runner.run("brew", &["services", "list"]).ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let racing = text
            .lines()
            .any(|l| l.contains("colima") && (l.contains("started") || l.contains("running")));
        if !racing {
            return None;
        }
        Some(SkippedEntry {
            path: self
                .detect_dir
                .clone()
                .unwrap_or_else(|| PathBuf::from("colima")),
            reason: SkipCause::Reason(
                "brew services lists colima as started: stop it first (`brew services stop colima`) instead of racing a live VM; prune still ran"
                    .to_string(),
            ),
        })
    }

    /// VM-disk existence check gating the fallback full delete: any
    /// `colima_candidates` path really on disk means the `~/.colima` tree
    /// still holds VM disk images — the destructive case that needs the
    /// second confirmation. Size-agnostic on purpose: the notice's 1 MiB
    /// threshold is a display concern, not a safety gate. The whole-tree
    /// delete is NOT shrunk to a cache-only subset here (recorded decision):
    /// with the tool gone no prune can run, and no filename subset of the
    /// tree is proven cache-only, so the only offered paths are the
    /// double-confirmed full delete or the printed reinstall-and-prune
    /// guidance.
    fn colima_vm_disk_exists(&self) -> bool {
        let home = match self.detect_dir.as_ref().and_then(|d| d.parent()) {
            Some(h) => h,
            None => return false,
        };
        colima_candidates(home).iter().any(|p| p.exists())
    }
}

impl Cleaner for PathCleaner {
    fn per_cleaner_filters(&self) -> PerCleanerFilters {
        PerCleanerFilters::Both
    }

    fn is_available(&self) -> bool {
        true
    }

    fn name(&self) -> &'static str {
        self.display_name
    }

    fn risk(&self) -> Risk {
        self.risk
    }

    fn detect(&self) -> ScanResult {
        let make_result = |status| {
            let mut r = ScanResult::new(self.name(), status);
            if crate::context::is_verbose() {
                r.primary_target = self.primary_target_display();
            }
            r
        };
        let entries: Vec<(PathBuf, u64)> = self
            .dirs
            .iter()
            .filter(|d| d.exists())
            .filter_map(|d| {
                let meta = fs::metadata(d).ok()?;
                if !meets_age_filter(&meta, self.older_than_days) {
                    return None;
                }
                let size = crate::scan_cache::cached_dir_size(d);
                if !meets_size_filter(size, self.larger_than_mb) {
                    return None;
                }
                Some((d.clone(), size))
            })
            .collect();
        if entries.is_empty() {
            return make_result(ScanStatus::NotFound);
        }
        let bytes: u64 = entries.iter().map(|(_, s)| s).sum();
        make_result(if bytes > 0 {
            ScanStatus::Pruneable(bytes)
        } else {
            ScanStatus::Clean
        })
    }

    /// Applies the combined per-cleaner + global filters. Global filters are
    /// the user's explicit intent and combine with the cleaner's own config
    /// (the stricter value wins). Out-of-condition entries are reported with
    /// a skip reason when global filters are active.
    fn clean(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        opts: &CleanOptions,
    ) -> Result<CleanResult> {
        let older = match (self.older_than_days, opts.older_than_days) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let larger = match (self.larger_than_mb, opts.larger_than_mb) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let any_filter = older.is_some() || larger.is_some();
        let mode = opts.trash_mode;
        self.clean_filtered(dry_run, reporter, older, larger, any_filter, mode)
    }
}

impl PathCleaner {
    fn clean_filtered(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        older_than_days: Option<u32>,
        larger_than_mb: Option<u64>,
        explain_skips: bool,
        mode: crate::trash::TrashMode,
    ) -> Result<CleanResult> {
        // Caller-specific decisions stay here: per-dir existence, the age
        // and size filters, and the dry-run printing. The deletion
        // execution rides the delete ledger, which owns the per-entry
        // contracts (progress, skip records, freed sums, CleanResult
        // assembly).
        let mut items: Vec<(PathBuf, u64)> = Vec::new();
        for d in &self.dirs {
            if !d.exists() {
                continue;
            }
            let age_ok = fs::metadata(d)
                .map(|m| meets_age_filter(&m, older_than_days))
                .unwrap_or(false);
            let size = dir_size(d);
            let size_ok = meets_size_filter(size, larger_than_mb);
            if !age_ok {
                if explain_skips {
                    if let Some(days) = older_than_days {
                        println!("Skipped {}: younger than {days} day(s)", d.display());
                    }
                }
                continue;
            }
            if !size_ok {
                if explain_skips {
                    if let Some(mb) = larger_than_mb {
                        println!("Skipped {}: smaller than {mb} MB", d.display());
                    }
                }
                continue;
            }
            items.push((d.clone(), size));
            if dry_run {
                println!("[dry-run] would remove: {}", d.display());
            }
        }
        if dry_run {
            return Ok(crate::trash::planned_result(
                self.name(),
                &items,
                mode == crate::trash::TrashMode::Trash,
            ));
        }
        // There is no caller-side unsafe-path guard here anymore: the
        // seam's scope tripwire refuses the same paths at deletion time,
        // and the ledger records the refusal as a skipped entry (prose
        // reason) and continues — the skip channel and the deleted-path
        // audit trail stay consistent with every other ledger user.
        Ok(crate::trash::delete_ledger(
            self.display_name,
            reporter,
            &items,
            crate::trash::seam_delete(self.runner.as_ref(), mode),
        ))
    }
}

// ── PBI 2026-12-06-03: python-toolchain ordered clean ──
//
// The field lesson this cleaner codes in: `uv cache prune --force` only
// reclaims blobs once the venvs referencing them are gone — prune-first
// left ~1.5G behind (`No unused entries`). This cleaner runs the two
// phases in the one safe order and in this order only:
//
// Phase 1: stale project artifacts (`.venv` included) delete first, with
// the project-artifacts fail-closed gates (recency, git state) intact.
// Phase 2: `uv cache prune --force` reclaims the dereferenced blobs.
//
// The prune is best-effort reclamation, never the deletion itself: a phase-2
// spawn failure warns and rides as a skipped entry while the phase-1
// deletions stand. Nothing here ever touches a running process (`pip`/`uv`
// keep running; only stale on-disk trees are removed), and the risk stays
// Manual — the composite never runs unattended.

/// Shares one [`CommandRunner`] between the two ordered phases through an
/// `Arc`, so both phases record into the same mock in tests. Production
/// hands each phase its own box; the sharing is only observable through
/// the runner.
#[derive(Clone)]
struct SharedRunner(std::sync::Arc<dyn CommandRunner>);

impl CommandRunner for SharedRunner {
    fn run(&self, program: &str, args: &[&str]) -> Result<std::process::Output> {
        self.0.run(program, args)
    }
    fn exists(&self, program: &str) -> bool {
        self.0.exists(program)
    }
}

/// Which `$TMPDIR` scan root the artifact phase uses. Mirrors the
/// [`crate::cleaners::project_artifacts`] source shape: `Auto` (the
/// registry parity default) reads the process `TMPDIR`; `Off` disables the
/// TMPDIR walk so tests stay hermetic; `Dir` pins an explicit root.
#[derive(Debug, Clone)]
enum ToolchainTmpdir {
    Auto,
    Off,
    Dir(PathBuf),
}

pub struct PythonToolchainCleaner {
    home: PathBuf,
    roots: Vec<PathBuf>,
    max_depth: usize,
    recency_days: u32,
    runner: std::sync::Arc<dyn CommandRunner>,
    tmpdir: ToolchainTmpdir,
}

impl PythonToolchainCleaner {
    pub fn new(home: &Path, roots: Vec<PathBuf>, runner: Box<dyn CommandRunner>) -> Self {
        Self {
            home: home.to_path_buf(),
            roots,
            // The project-artifacts defaults (5 / 7): the registry factory
            // overrides both from config, like the standalone target.
            max_depth: 5,
            recency_days: 7,
            runner: runner.into(),
            tmpdir: ToolchainTmpdir::Auto,
        }
    }

    pub fn with_max_depth(mut self, max_depth: usize) -> Self {
        self.max_depth = max_depth;
        self
    }

    pub fn with_recency_days(mut self, recency_days: u32) -> Self {
        self.recency_days = recency_days;
        self
    }

    /// Overrides the `$TMPDIR` scan root: `Some(dir)` pins it, `None`
    /// disables the TMPDIR walk. Production never calls this (it reads the
    /// real `TMPDIR`); tests use it for hermeticity.
    pub fn with_tmpdir(mut self, dir: Option<PathBuf>) -> Self {
        self.tmpdir = match dir {
            Some(dir) => ToolchainTmpdir::Dir(dir),
            None => ToolchainTmpdir::Off,
        };
        self
    }

    fn phase_runner(&self) -> Box<dyn CommandRunner> {
        Box::new(SharedRunner(self.runner.clone()))
    }

    fn artifacts_cleaner(&self) -> crate::cleaners::project_artifacts::ProjectArtifactsCleaner {
        let cleaner =
            crate::cleaners::project_artifacts::ProjectArtifactsCleaner::new(self.roots.clone())
                .with_max_depth(self.max_depth)
                .with_recency_days(self.recency_days)
                .with_runner(self.phase_runner());
        match &self.tmpdir {
            ToolchainTmpdir::Auto => cleaner,
            ToolchainTmpdir::Off => cleaner.with_tmpdir(None),
            ToolchainTmpdir::Dir(dir) => cleaner.with_tmpdir(Some(dir.clone())),
        }
    }

    fn uv_cleaner(&self) -> crate::cleaners::uv::UvCleaner {
        crate::cleaners::uv::UvCleaner::new(&self.home, self.phase_runner())
    }

    /// Merges the two phase results under this cleaner's name. The merge is
    /// additive (freed sums, skips concatenate, removal merges) so the
    /// single-target report contract (`exit_code`, freed lines, skip lines)
    /// holds for the composite exactly like for a single cleaner.
    fn merge_results(&self, phase1: CleanResult, phase2: CleanResult) -> CleanResult {
        CleanResult {
            name: self.name(),
            bytes_freed: phase1.bytes_freed.saturating_add(phase2.bytes_freed),
            uses_trash: phase1.uses_trash || phase2.uses_trash,
            removal: phase1.removal.merge(phase2.removal),
            skipped: phase1.skipped.into_iter().chain(phase2.skipped).collect(),
        }
    }
}

impl Cleaner for PythonToolchainCleaner {
    fn name(&self) -> &'static str {
        "python-toolchain"
    }

    fn risk(&self) -> Risk {
        // A `.venv` costs a full `pip install` to recreate: Manual, like
        // the project-artifacts side. Never runs unattended.
        Risk::Manual
    }

    fn advisory(&self) -> Option<String> {
        // NOTE: the wording avoids naming the cache tool literally: the
        // config `exclude` tests assert an excluded tool's name appears
        // nowhere in scan output, and this note prints for every scan.
        // The ordered pair (`clean python-toolchain`) is the guidance.
        Some(
            "Deletes stale project artifacts (`.venv` included) FIRST, then prunes the package \
             cache: the prune only reclaims blobs once the referencing venvs are gone — \
             prune-first leaves gigabytes behind. Note: the cache tool deletes its own cache \
             outside the Trash seam, so `df`/Finder may lag behind the reported freed bytes."
                .to_string(),
        )
    }

    fn detect(&self) -> ScanResult {
        let phase1 = self.artifacts_cleaner().detect();
        let phase2 = self.uv_cleaner().detect();
        let bytes = pruneable_bytes(&phase1.status).saturating_add(pruneable_bytes(&phase2.status));
        let status = if bytes > 0 {
            ScanStatus::Pruneable(bytes)
        } else if matches!(phase1.status, ScanStatus::NotFound)
            && matches!(phase2.status, ScanStatus::NotFound)
        {
            ScanStatus::NotFound
        } else if matches!(phase1.status, ScanStatus::Unknown | ScanStatus::Unavailable)
            || matches!(phase2.status, ScanStatus::Unknown | ScanStatus::Unavailable)
        {
            ScanStatus::Unknown
        } else {
            ScanStatus::Clean
        };
        ScanResult::new(self.name(), status)
    }

    fn is_available(&self) -> bool {
        // The artifact phase is always available; the uv phase self-skips
        // when the tool is missing, so the composite never hides.
        true
    }

    fn clean(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        opts: &CleanOptions,
    ) -> Result<CleanResult> {
        // The one safe order, pinned by the call-sequence tests below:
        // venv deletion first, prune after. Never the reverse.
        // Phase 1 currently has no fallible steps and no cancel path, so
        // this `?` cannot fire today; if fallible steps are ever added,
        // degrade into a recorded skip (like the phase-2 arm below) and
        // continue the prune instead of aborting it.
        let phase1 = self.artifacts_cleaner().clean(dry_run, reporter, opts)?;
        let phase2 = match self.uv_cleaner().clean(dry_run, reporter, opts) {
            Ok(result) => result,
            Err(e) => {
                // The prune is best-effort reclamation after the deletions
                // already landed: warn, record the uv half as skipped, and
                // keep the phase-1 outcome instead of failing the run.
                eprintln!(
                    "[python-toolchain] warning: uv clean failed ({e:#}); venv deletions above still stand"
                );
                CleanResult {
                    name: "uv",
                    bytes_freed: 0,
                    uses_trash: false,
                    removal: crate::cleaner::Removal::Unknown,
                    skipped: vec![SkippedEntry {
                        path: self.home.join(".cache/uv"),
                        reason: SkipCause::Reason(format!("uv clean could not run: {e:#}")),
                    }],
                }
            }
        };
        Ok(self.merge_results(phase1, phase2))
    }
}

/// The pruneable byte count of one phase's status, or 0 for anything else
/// (a `Clean`/`NotFound`/`Unknown` phase contributes no bytes).
fn pruneable_bytes(status: &ScanStatus) -> u64 {
    match status {
        ScanStatus::Pruneable(bytes) => *bytes,
        _ => 0,
    }
}

/// Returns `true` if the file or directory at `path` has a modification time
/// older than `days` days. Returns `false` if the path does not exist or
/// its mtime cannot be determined. The comparison is the shared strict age
/// gate (`crate::cleaners::age`).
#[cfg(test)]
pub fn is_older_than(path: &Path, days: u32) -> bool {
    fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .is_some_and(|mtime| age::is_older_than(mtime, SystemTime::now(), days))
}

/// Returns `true` if no age filter is set, or if the metadata's mtime is
/// older than the configured number of days (the shared strict age gate,
/// `crate::cleaners::age`: strictly `>`, a future mtime never passes).
pub fn meets_age_filter(metadata: &fs::Metadata, older_than_days: Option<u32>) -> bool {
    match older_than_days {
        Some(days) => metadata
            .modified()
            .ok()
            .is_some_and(|mtime| age::is_older_than(mtime, SystemTime::now(), days)),
        None => true,
    }
}

/// Returns `true` if no size filter is set, or if `size` >= the configured
/// threshold in mebibytes.
pub fn meets_size_filter(size: u64, larger_than_mb: Option<u64>) -> bool {
    match larger_than_mb {
        Some(mb) => size >= mb.saturating_mul(1_048_576),
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cleaner::SkipCause;
    use crate::command::CommandRunner;
    use std::sync::atomic::Ordering;

    #[test]
    fn clean_with_opts_pinned_permanent_deletes_for_real() {
        // CleanOptions.trash_mode must own the deletion mode: uses_trash and
        // the actual deletion can never disagree.
        let tmp = tempfile::TempDir::new().unwrap();
        // PathCleaner::downloads targets HOME/Downloads and carries a
        // 30-day age filter, so the dir mtime must be old.
        let dir = tmp.path().join("Downloads");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("data.bin"), vec![0u8; 1024]).unwrap();
        let status = std::process::Command::new("touch")
            .args(["-t", "202001010000"])
            .arg(&dir)
            .status()
            .unwrap();
        assert!(status.success());
        // Simulate the global default: trash. A Trash op would be TCC-denied
        // here, so the pinned permanent mode is observable. The guard
        // restores the previous mode on drop, even when an assert fails.
        let cleaner =
            PathCleaner::downloads(tmp.path(), Box::new(crate::command::SystemCommandRunner));
        let opts = crate::cleaner::CleanOptions {
            all: true,
            include_manual: true,
            older_than_days: None,
            larger_than_mb: None,
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner.clean(false, &reporter, &opts).unwrap();
        assert!(
            !dir.exists(),
            "the pinned permanent mode must delete for real"
        );
        assert!(
            !result.uses_trash,
            "uses_trash must come from the pinned mode, not the global"
        );
    }

    #[test]
    fn clean_records_unsafe_paths_as_skipped_entries_and_continues() {
        // Ledger pin (PBI 70): an unsafe path (refused by the seam's scope
        // tripwire) is recorded as a skipped entry with a prose reason and
        // the run continues with the safe dirs. The pre-ledger loop printed
        // a bare warning and recorded nothing, so the skip channel and the
        // exit code could not see the refusal.
        let tmp = tempfile::TempDir::new().unwrap();
        let real = tmp.path().join("real_cache");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("data.bin"), vec![0u8; 1024]).unwrap();
        let cleaner = PathCleaner {
            display_name: "unsafe-pin",
            // /etc/hosts exists (so the caller's existence check passes it
            // through) and never passes is_safe_delete_target: the seam
            // bails fatally, and the ledger must record it, not abort.
            dirs: vec![std::path::PathBuf::from("/etc/hosts"), real.clone()],
            runner: Box::new(crate::test_helpers::MockRunner::new().with_success("chflags")),
            risk: Risk::Moderate,
            older_than_days: None,
            larger_than_mb: None,
        };
        // The ledger sums the size it was handed, measured before the
        // clean deletes the dir. The opts pin Permanent: the safe dir must
        // delete for real (the default Trash mode's backend is TCC-blocked
        // in this sandbox, which would skip the dir and blur the pin).
        let real_size = crate::format::dir_size(&real);
        let opts = crate::cleaner::CleanOptions {
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let result = cleaner
            .clean(false, &crate::progress::DeepSuppressReporter, &opts)
            .unwrap();
        assert_eq!(result.skipped.len(), 1, "the unsafe path is recorded");
        assert_eq!(
            result.skipped[0].path,
            std::path::PathBuf::from("/etc/hosts")
        );
        assert!(
            matches!(&result.skipped[0].reason, SkipCause::Reason(reason) if reason.contains("refusing to delete unsafe path")),
            "the seam refusal rides as prose: {:?}",
            result.skipped[0].reason
        );
        assert!(!real.exists(), "the safe dir still deletes");
        assert_eq!(result.bytes_freed, real_size, "the safe dir is summed");
    }

    // ── CliCleaner fallback ledger migration (PBI 77) ──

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

    #[test]
    fn cli_fallback_threads_the_reporter_into_the_ledger() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("cache");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("data.bin"), vec![0u8; 1024]).unwrap();
        let cleaner = fallback_cli_cleaner(&dir);
        let reporter = RecordingReporter::default();
        let opts = CleanOptions {
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        cleaner.clean(false, &reporter, &opts).unwrap();
        let inits = reporter.inits.lock().unwrap();
        assert_eq!(
            *inits,
            vec![("test-cli-pin".to_string(), 1)],
            "progress_init runs once with the label and items.len()"
        );
        let ticks = reporter.ticks.lock().unwrap();
        assert_eq!(ticks.len(), 1, "one tick per deleted entry: {ticks:?}");
        assert_eq!(ticks[0].0, dir);
    }

    #[test]
    fn cli_fallback_records_an_unsafe_detect_dir_as_a_skipped_entry() {
        // The TOCTOU pre-check warned without recording: the skip channel
        // and the exit code could not see the refusal. The seam's scope
        // tripwire refuses the same path at deletion time and the ledger
        // records it as a skipped entry (prose reason) — same as every
        // other ledger user. A tempdir under /tmp never passes
        // is_safe_delete_target (the canonicalized path starts with
        // /private/tmp).
        let tmp = tempfile::TempDir::new_in("/tmp").unwrap();
        std::fs::write(tmp.path().join("keep.txt"), b"data").unwrap();
        let cleaner = fallback_cli_cleaner(tmp.path());
        let opts = CleanOptions {
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let result = cleaner
            .clean(false, &crate::progress::DeepSuppressReporter, &opts)
            .unwrap();
        assert_eq!(result.bytes_freed, 0, "a refused dir frees nothing");
        assert!(
            tmp.path().join("keep.txt").exists(),
            "the unsafe dir must survive"
        );
        assert_eq!(
            result.skipped.len(),
            1,
            "the refusal must be recorded as a SkippedEntry: {:?}",
            result.skipped
        );
        assert_eq!(result.skipped[0].path, tmp.path());
        assert!(
            matches!(&result.skipped[0].reason, SkipCause::Reason(reason) if reason.contains("refusing to delete unsafe path")),
            "the seam refusal rides as prose: {:?}",
            result.skipped[0].reason
        );
        assert_eq!(
            result.exit_code(),
            1,
            "the refusal must surface through the exit code"
        );
    }

    // ── CliCleaner trash_mode pin contract ──

    /// A CliCleaner whose CLI tool is missing: the fallback delete is the
    /// only deletion seam this cleaner owns, and it runs against `dir`.
    fn fallback_cli_cleaner(dir: &Path) -> CliCleaner {
        CliCleaner {
            display_name: "test-cli-pin",
            program: "definitely-not-installed-cli",
            args: &[],
            extra_commands: Vec::new(),
            detect_dir: Some(dir.to_path_buf()),
            runner: Box::new(crate::command::SystemCommandRunner),
            confirm_message: None,
            fallback_delete: true,
            notice: None,
            risk: Risk::Moderate,
        }
    }

    #[test]
    fn cli_clean_with_opts_pinned_permanent_deletes_for_real() {
        // The CleanOptions.trash_mode pin contract: a pinned Permanent must
        // delete for real and claim no Trash.
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("cache");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("data.bin"), vec![0u8; 1024]).unwrap();
        let cleaner = fallback_cli_cleaner(&dir);
        let opts = crate::cleaner::CleanOptions {
            all: true,
            include_manual: true,
            older_than_days: None,
            larger_than_mb: None,
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner.clean(false, &reporter, &opts).unwrap();
        assert!(
            !dir.exists(),
            "the pinned permanent mode must delete for real"
        );
        assert!(
            !result.uses_trash,
            "uses_trash must come from the pinned mode"
        );
    }

    #[test]
    fn cli_clean_with_opts_pinned_trash_claims_trash_only_when_deleted() {
        // A pinned Trash must resolve the fallback seam to trash.
        // PBI 43: a Trash claim may only accompany a real deletion — when the
        // Trash move lands, the freed result claims Trash; when it comes back
        // TCC-skipped (as in this sandbox for tempdir paths), the seam
        // classifies the failure as skippable, the skip is recorded, and the
        // not-deleted entry claims no Trash.
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("cache");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("data.bin"), vec![0u8; 1024]).unwrap();
        let cleaner = fallback_cli_cleaner(&dir);
        let opts = crate::cleaner::CleanOptions {
            all: true,
            include_manual: true,
            older_than_days: None,
            larger_than_mb: None,
            trash_mode: crate::trash::TrashMode::Trash,
            ..Default::default()
        };
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner.clean(false, &reporter, &opts).unwrap();
        if result.bytes_freed > 0 {
            assert!(
                result.uses_trash,
                "a real deletion under the pinned Trash mode must claim Trash"
            );
        } else {
            assert!(
                !result.uses_trash,
                "a seam-skipped (not deleted) entry must never claim Trash"
            );
            assert_eq!(
                result.skipped.len(),
                1,
                "the seam-skip must be recorded as a SkippedEntry"
            );
        }
    }

    #[test]
    fn cli_clean_with_opts_default_carries_trash() {
        // The CleanOptions default carries the concrete Trash mode (the
        // historical default). PBI 43: a Trash claim may only accompany a
        // real deletion — when the Trash move lands, the freed result
        // claims Trash; when it comes back TCC-skipped (as in this sandbox
        // for tempdir paths), the seam classifies the failure as skippable,
        // the skip is recorded, and the not-deleted entry claims no Trash.
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("cache");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("data.bin"), vec![0u8; 1024]).unwrap();
        let cleaner = fallback_cli_cleaner(&dir);
        let opts = crate::cleaner::CleanOptions {
            all: true,
            include_manual: true,
            older_than_days: None,
            larger_than_mb: None,
            trash_mode: crate::trash::TrashMode::default(),
            ..Default::default()
        };
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner.clean(false, &reporter, &opts).unwrap();
        if result.bytes_freed > 0 {
            assert!(
                result.uses_trash,
                "a real deletion under the default Trash mode must claim Trash"
            );
        } else {
            assert!(
                !result.uses_trash,
                "a seam-skipped (not deleted) entry must never claim Trash"
            );
            assert_eq!(
                result.skipped.len(),
                1,
                "the seam-skip must be recorded as a SkippedEntry"
            );
        }
    }

    struct MissingToolRunner;
    impl CommandRunner for MissingToolRunner {
        fn run(&self, _: &str, _: &[&str]) -> anyhow::Result<std::process::Output> {
            unreachable!()
        }
        fn exists(&self, _: &str) -> bool {
            false
        }
    }

    // ── PBI 44: CliCleaner extra commands (colima prune + fstrim) ──

    /// Succeeds on the first call, fails on the second (VM stopped).
    struct OkThenErr(std::sync::atomic::AtomicUsize);
    impl CommandRunner for OkThenErr {
        fn run(&self, _: &str, _: &[&str]) -> anyhow::Result<std::process::Output> {
            use std::os::unix::process::ExitStatusExt;
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok(std::process::Output {
                    status: std::process::ExitStatus::from_raw(0),
                    stdout: vec![],
                    stderr: vec![],
                })
            } else {
                anyhow::bail!("failed to spawn `colima`: VM is not running")
            }
        }
        fn exists(&self, _: &str) -> bool {
            true
        }
    }

    /// Succeeds and removes a canary file inside the detect dir during the
    /// fstrim run only, and only after the prune run has been seen, so the
    /// physical-size diff reports the follow-up's effect and the test fails
    /// if the extras never ran, ran before the main command, or were
    /// measured before the extras.
    struct ShrinkOnRun(PathBuf, std::sync::atomic::AtomicBool);
    impl CommandRunner for ShrinkOnRun {
        fn run(&self, _: &str, args: &[&str]) -> anyhow::Result<std::process::Output> {
            use std::os::unix::process::ExitStatusExt;
            if args.first() == Some(&"prune") {
                self.1.store(true, Ordering::Relaxed);
            }
            if args.first() == Some(&"ssh") && self.1.load(Ordering::Relaxed) {
                let _ = fs::remove_file(self.0.join("keep.txt"));
            }
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(0),
                stdout: vec![],
                stderr: vec![],
            })
        }
        fn exists(&self, _: &str) -> bool {
            true
        }
    }

    #[test]
    fn clean_runs_extra_command_and_its_effect_counts_in_freed_bytes() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("cache");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("keep.txt"), b"x").unwrap();
        let cleaner = CliCleaner::with_detect_dir(
            "test",
            "colima",
            &["prune", "--all", "--force"],
            dir.clone(),
            Box::new(ShrinkOnRun(
                dir.clone(),
                std::sync::atomic::AtomicBool::new(false),
            )),
        )
        .with_extra_commands(vec![(
            "colima",
            &["ssh", "--", "sudo", "fstrim", "-av"],
            Some("start the VM to trim"),
        )]);
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner
            .clean(false, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert!(
            result.bytes_freed > 0,
            "the extra command's effect must count in the freed bytes"
        );
    }

    #[test]
    fn clean_extra_command_failure_is_non_fatal() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("cache");
        fs::create_dir_all(&dir).unwrap();
        let cleaner = CliCleaner::with_detect_dir(
            "test",
            "colima",
            &["prune", "--all", "--force"],
            dir,
            Box::new(OkThenErr(std::sync::atomic::AtomicUsize::new(0))),
        )
        .with_extra_commands(vec![(
            "colima",
            &["ssh", "--", "sudo", "fstrim", "-av"],
            Some("start the VM to trim"),
        )]);
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner.clean(false, &reporter, &crate::cleaner::CleanOptions::default());
        assert!(
            result.is_ok(),
            "a failed extra command must not fail the clean"
        );
    }

    #[test]
    fn no_detect_dir_cleaner_never_runs_extra_commands() {
        // PBI 81: extras run only for cleaners constructed with a
        // detect_dir (the with_extra_commands contract). The run_tool
        // unification must not start running extras for the no-detect_dir
        // cache-prune cleaners (bun/go/pip/...): the runner records every
        // command it is asked to run, so a stray extra would appear here.
        struct RecordingRunner(std::sync::Arc<std::sync::Mutex<Vec<String>>>);
        impl CommandRunner for RecordingRunner {
            fn run(&self, program: &str, args: &[&str]) -> anyhow::Result<std::process::Output> {
                use std::os::unix::process::ExitStatusExt;
                self.0
                    .lock()
                    .unwrap()
                    .push(format!("{program} {}", args.join(" ")));
                Ok(std::process::Output {
                    status: std::process::ExitStatus::from_raw(0),
                    stdout: vec![],
                    stderr: vec![],
                })
            }
            fn exists(&self, _: &str) -> bool {
                true
            }
        }
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let runner = CliCleaner::bun(Box::new(RecordingRunner(calls.clone())))
            .with_extra_commands(vec![("fake-extra", &["extra", "cmd"], Some("a remedy"))]);
        let result = runner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions::default(),
            )
            .unwrap();
        assert_eq!(result.bytes_freed, 0, "a no-detect_dir clean frees nothing");
        let calls = calls.lock().unwrap();
        assert_eq!(
            *calls,
            vec!["bun pm cache rm".to_string()],
            "only the main tool runs — extras are detect_dir-only: {calls:?}"
        );
    }

    #[test]
    fn clean_continues_past_a_failing_tool_cli() {
        // PBI 81 (BDD scenario 3): a non-zero exit from the generic cache
        // CLI is warn+continue, not fatal — the clean still returns Ok and
        // frees nothing (the run-CLI path never deletes). The warning
        // wording itself is pinned by warn_tool_failure's
        // writer-parameterized unit tests in command.rs.
        struct FailingRunner;
        impl CommandRunner for FailingRunner {
            fn run(&self, _: &str, _: &[&str]) -> anyhow::Result<std::process::Output> {
                use std::os::unix::process::ExitStatusExt;
                Ok(std::process::Output {
                    status: std::process::ExitStatus::from_raw(1 << 8),
                    stdout: vec![],
                    stderr: b"boom".to_vec(),
                })
            }
            fn exists(&self, _: &str) -> bool {
                true
            }
        }
        let cleaner = CliCleaner::bun(Box::new(FailingRunner));
        let result = cleaner.clean(
            false,
            &crate::progress::DeepSuppressReporter,
            &crate::cleaner::CleanOptions::default(),
        );
        assert!(result.is_ok(), "a failed cache CLI must not fail the clean");
        assert_eq!(result.unwrap().bytes_freed, 0, "a failed CLI frees nothing");
    }

    // ── type split: per_cleaner_filters / is_available live on each type ──

    #[test]
    fn cli_cleaner_per_cleaner_filters_are_none() {
        let cleaner = CliCleaner::bun(Box::new(crate::test_helpers::MockRunner::new()));
        assert!(matches!(
            cleaner.per_cleaner_filters(),
            PerCleanerFilters::None
        ));
    }

    #[test]
    fn path_cleaner_per_cleaner_filters_are_both() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaner = PathCleaner::node_gyp(
            tmp.path(),
            Box::new(crate::test_helpers::MockRunner::new().with_not_found()),
        );
        assert!(matches!(
            cleaner.per_cleaner_filters(),
            PerCleanerFilters::Both
        ));
    }

    #[test]
    fn path_cleaner_is_always_available() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaner = PathCleaner::tree_sitter(tmp.path(), Box::new(MissingToolRunner));
        assert!(cleaner.is_available());
    }

    #[test]
    fn cli_cleaner_availability_follows_program_presence() {
        let present = CliCleaner::bun(Box::new(
            crate::test_helpers::MockRunner::new().with_success("bun"),
        ));
        assert!(present.is_available());
        let missing = CliCleaner::bun(Box::new(MissingToolRunner));
        assert!(!missing.is_available());
    }

    #[test]
    fn cli_cleaner_with_detect_dir_and_fallback_is_always_available() {
        // fallback_delete cleaners (colima) are available even when the CLI
        // tool is missing, because they fall back to deleting the dir.
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaner = CliCleaner::colima_prune(tmp.path(), Box::new(MissingToolRunner));
        assert!(cleaner.is_available());
    }

    #[test]
    fn command_with_detect_dir_fallback_reports_pruneable_when_tool_missing() {
        let tmp = tempfile::TempDir::new().unwrap();
        // Directory exists but the cleaning tool is not installed;
        // fallback_delete should allow detect to report Pruneable anyway.
        fs::create_dir_all(tmp.path().join(".colima/_lima/colima")).unwrap();
        fs::write(tmp.path().join(".colima/_lima/colima/dummy.img"), b"x").unwrap();

        let cleaner = CliCleaner::colima_prune(tmp.path(), Box::new(MissingToolRunner));
        let result = cleaner.detect();
        assert!(
            matches!(result.status, ScanStatus::Pruneable(_)),
            "expected Pruneable when dir exists (fallback active), got {:#?}",
            result.status
        );
    }

    #[test]
    fn command_without_fallback_returns_not_found_when_tool_missing() {
        let tmp = tempfile::TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join(".colima/_lima/colima")).unwrap();
        fs::write(tmp.path().join(".colima/_lima/colima/dummy.img"), b"x").unwrap();

        // Using a non-colima CommandWithDetectDir cleaner (no fallback).
        let cleaner = CliCleaner::simulator(tmp.path(), Box::new(MissingToolRunner));
        let result = cleaner.detect();
        assert!(
            matches!(result.status, ScanStatus::NotFound),
            "expected NotFound when tool missing and no fallback, got {:#?}",
            result.status
        );
    }

    // ── primary_target_display tests ────────────────────────────────────────

    #[test]
    fn meets_size_filter_saturates_on_overflow() {
        // mb = 2^44 wraps mb * 1_048_576 to 0, which would pass every size
        // and delete more than configured.
        assert!(
            !meets_size_filter(0, Some(1 << 44)),
            "an overflowing threshold must saturate, not wrap to 0"
        );
        assert!(meets_size_filter(1_048_576, Some(1)));
        assert!(!meets_size_filter(0, Some(1)));
    }

    #[test]
    fn primary_target_display_for_command_returns_none() {
        let cleaner = CliCleaner::bun(Box::new(MissingToolRunner));
        assert!(cleaner.primary_target_display().is_none());
    }

    #[test]
    fn primary_target_display_for_command_with_detect_dir_returns_path() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaner = CliCleaner::colima_prune(tmp.path(), Box::new(MissingToolRunner));
        let target = cleaner.primary_target_display();
        assert!(target.is_some());
        assert!(target.unwrap().contains(".colima"));
    }

    #[test]
    fn primary_target_display_for_delete_dirs_returns_first_path() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaner = PathCleaner::node_gyp(tmp.path(), Box::new(MissingToolRunner));
        let target = cleaner.primary_target_display();
        assert!(target.is_some());
        let path = target.unwrap();
        assert!(path.contains(".cache/node-gyp"));
    }

    #[test]
    fn detect_includes_primary_target_when_verbose() {
        let _guard = crate::test_helpers::VerboseGuard::new();
        let tmp = tempfile::TempDir::new().unwrap();
        let cache = tmp.path().join(".cache/act");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("dummy"), b"x").unwrap();

        let cleaner = PathCleaner::act(tmp.path(), Box::new(MissingToolRunner));
        let result = cleaner.detect();
        assert!(
            result.primary_target.is_some(),
            "primary_target should be set when verbose"
        );
        assert!(
            result.primary_target.unwrap().contains(".cache/act"),
            "target should point to act cache dir"
        );
    }

    #[test]
    fn detect_omits_primary_target_when_not_verbose() {
        let _guard = crate::test_helpers::VerboseGuard::with_value(false);
        let tmp = tempfile::TempDir::new().unwrap();
        let cache = tmp.path().join(".cache/act");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("dummy"), b"x").unwrap();

        let cleaner = PathCleaner::act(tmp.path(), Box::new(MissingToolRunner));
        let result = cleaner.detect();
        assert!(result.primary_target.is_none());
    }

    // ── is_older_than / meets_age_filter / meets_size_filter ─────────────────

    use crate::test_helpers::set_mtime;
    use std::time::{Duration, SystemTime};

    fn write_aged_dir(path: &Path, secs_old: u64) {
        fs::create_dir_all(path).unwrap();
        // Write a file first so the dir exists with content, THEN set mtime.
        // On macOS, creating a file inside a dir updates the parent's mtime,
        // so we must set mtime after the write.
        fs::write(path.join(".aged"), b"x").unwrap();
        let mtime = SystemTime::now() - Duration::from_secs(secs_old);
        set_mtime(path, mtime);
    }

    #[test]
    fn is_older_than_returns_true_when_older() {
        let tmp = tempfile::TempDir::new().unwrap();
        let d = tmp.path().join("old_dir");
        write_aged_dir(&d, 30 * 86_400 + 1);
        assert!(is_older_than(&d, 30));
    }

    #[test]
    fn is_older_than_returns_false_when_newer() {
        let tmp = tempfile::TempDir::new().unwrap();
        let d = tmp.path().join("new_dir");
        fs::create_dir_all(&d).unwrap();
        assert!(!is_older_than(&d, 30));
    }

    #[test]
    fn is_older_than_nonexistent_returns_false() {
        assert!(!is_older_than(Path::new("/nonexistent/path"), 7));
    }

    #[test]
    fn meets_age_filter_none_returns_true() {
        let tmp = tempfile::TempDir::new().unwrap();
        let meta = fs::metadata(tmp.path()).unwrap();
        assert!(meets_age_filter(&meta, None));
    }

    #[test]
    fn meets_age_filter_some_old_enough_returns_true() {
        let tmp = tempfile::TempDir::new().unwrap();
        let d = tmp.path().join("old");
        write_aged_dir(&d, 30 * 86_400 + 1);
        let meta = fs::metadata(&d).unwrap();
        assert!(meets_age_filter(&meta, Some(30)));
    }

    #[test]
    fn meets_age_filter_some_too_new_returns_false() {
        let tmp = tempfile::TempDir::new().unwrap();
        let d = tmp.path().join("new");
        fs::create_dir_all(&d).unwrap();
        let meta = fs::metadata(&d).unwrap();
        assert!(!meets_age_filter(&meta, Some(30)));
    }

    #[test]
    fn meets_size_filter_none_returns_true() {
        assert!(meets_size_filter(0, None));
        assert!(meets_size_filter(1_000_000, None));
    }

    #[test]
    fn meets_size_filter_some_above_threshold_returns_true() {
        assert!(meets_size_filter(2_000_000, Some(1))); // 2 MB >= 1 MB
    }

    #[test]
    fn meets_size_filter_some_below_threshold_returns_false() {
        assert!(!meets_size_filter(500_000, Some(1))); // 0.5 MB < 1 MB
    }

    #[test]
    fn meets_size_filter_exact_match_returns_true() {
        assert!(meets_size_filter(1_048_576, Some(1))); // exactly 1 MiB
    }

    // ── DeleteDirs with filters ──────────────────────────────────────────────

    #[test]
    fn detect_with_older_than_days_filters_new_entries() {
        let tmp = tempfile::TempDir::new().unwrap();
        // Old dir: should be included (write_aged_dir writes file THEN sets mtime)
        let old_dir = tmp.path().join("old_cache");
        write_aged_dir(&old_dir, 30 * 86_400 + 1);
        // New dir: should be excluded (recent mtime)
        let new_dir = tmp.path().join("new_cache");
        fs::create_dir_all(&new_dir).unwrap();
        fs::write(new_dir.join("data"), b"x").unwrap();

        let cleaner = PathCleaner {
            display_name: "test",
            dirs: vec![old_dir.clone(), new_dir.clone()],
            runner: Box::new(MissingToolRunner),
            risk: Risk::Moderate,
            older_than_days: Some(30),
            larger_than_mb: None,
        };
        let result = cleaner.detect();
        assert!(matches!(result.status, ScanStatus::Pruneable(_)));
        let old_size = dir_size(&old_dir);
        assert!(old_size > 0);
        assert_eq!(
            result.bytes_for_test(),
            old_size,
            "only the old dir should be counted"
        );
    }

    #[test]
    fn detect_with_larger_than_mb_filters_small_entries() {
        let tmp = tempfile::TempDir::new().unwrap();
        let small_dir = tmp.path().join("small");
        fs::create_dir_all(&small_dir).unwrap();
        fs::write(small_dir.join("small_file"), b"x").unwrap();

        // Create a sufficiently large dir (write enough bytes to exceed 1 MB)
        let large_dir = tmp.path().join("large");
        fs::create_dir_all(&large_dir).unwrap();
        let large_data = vec![0u8; 2_000_000];
        fs::write(large_dir.join("large_file"), &large_data).unwrap();

        let cleaner = PathCleaner {
            display_name: "test",
            dirs: vec![small_dir.clone(), large_dir.clone()],
            runner: Box::new(MissingToolRunner),
            risk: Risk::Moderate,
            older_than_days: None,
            larger_than_mb: Some(1),
        };
        let result = cleaner.detect();
        assert!(matches!(result.status, ScanStatus::Pruneable(_)));
        let large_size = dir_size(&large_dir);
        assert!(large_size >= 1_048_576);
        assert_eq!(
            result.bytes_for_test(),
            large_size,
            "only the large dir should be counted"
        );
    }

    #[test]
    fn detect_with_filters_removes_all_entries_when_none_match() {
        let tmp = tempfile::TempDir::new().unwrap();
        let new_dir = tmp.path().join("new");
        fs::create_dir_all(&new_dir).unwrap();
        fs::write(new_dir.join("data"), b"x").unwrap();

        let cleaner = PathCleaner {
            display_name: "test",
            dirs: vec![new_dir],
            runner: Box::new(MissingToolRunner),
            risk: Risk::Moderate,
            older_than_days: Some(30),
            larger_than_mb: None,
        };
        let result = cleaner.detect();
        assert!(matches!(result.status, ScanStatus::NotFound));
    }

    #[test]
    fn with_config_older_than_days_filters_detect_results() {
        let tmp = tempfile::TempDir::new().unwrap();
        let data_dir = tmp.path().join("data");
        fs::create_dir_all(&data_dir).unwrap();
        fs::write(data_dir.join("old.log"), b"x").unwrap();
        // Set directory mtime after writing file (file writes can update dir mtime)
        let old = SystemTime::now() - Duration::from_secs(7 * 86_400);
        crate::test_helpers::set_mtime(&data_dir, old);

        let mut per_cleaner = std::collections::HashMap::new();
        per_cleaner.insert(
            "test-older".to_string(),
            crate::config::PerCleanerConfig {
                older_than_days: Some(5),
                larger_than_mb: None,
            },
        );
        let config = crate::config::Config {
            per_cleaner,
            ..crate::config::Config::default()
        };
        let cleaner = PathCleaner::delete_dirs("test-older", data_dir.clone()).with_config(&config);
        let result = cleaner.detect();
        assert!(matches!(result.status, ScanStatus::Pruneable(_)));
    }

    #[test]
    fn with_config_no_match_for_name_leaves_cleaner_unchanged() {
        use crate::test_helpers::write_aged_file;

        let tmp = tempfile::TempDir::new().unwrap();
        let data_dir = tmp.path().join("data");
        fs::create_dir_all(&data_dir).unwrap();
        write_aged_file(&data_dir.join("any.log"), 1, b"x");

        let mut per_cleaner = std::collections::HashMap::new();
        per_cleaner.insert(
            "other-cleaner".to_string(),
            crate::config::PerCleanerConfig {
                older_than_days: Some(999),
                larger_than_mb: None,
            },
        );
        let config = crate::config::Config {
            per_cleaner,
            ..crate::config::Config::default()
        };
        let cleaner =
            PathCleaner::delete_dirs("no-match-cleaner", data_dir.clone()).with_config(&config);
        let result = cleaner.detect();
        assert!(matches!(result.status, ScanStatus::Pruneable(_)));
    }

    fn write_sparse_image(path: &Path) {
        use std::io::Write;
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut f = fs::File::create(path).unwrap();
        f.write_all(&vec![1u8; 2 * 1024 * 1024]).unwrap();
        f.set_len(64 * 1024 * 1024).unwrap();
    }

    #[test]
    fn docker_advisory_reports_virtual_disk() {
        let tmp = tempfile::TempDir::new().unwrap();
        write_sparse_image(
            &tmp.path()
                .join("Library/Containers/com.docker.docker/Data/vms/0/data/Docker.raw"),
        );
        let runner = crate::test_helpers::MockRunner::new().with_success("docker");
        let cleaner = CliCleaner::docker(tmp.path(), Box::new(runner));
        let text = cleaner.advisory().expect("advisory when Docker.raw exists");
        assert!(text.contains("Docker.raw"), "{text}");
        assert!(text.contains("Disk image size"), "{text}");
    }

    #[test]
    fn docker_advisory_is_none_without_virtual_disk() {
        let tmp = tempfile::TempDir::new().unwrap();
        let runner = crate::test_helpers::MockRunner::new().with_success("docker");
        assert!(CliCleaner::docker(tmp.path(), Box::new(runner))
            .advisory()
            .is_none());
    }

    #[test]
    fn docker_detect_does_not_run_commands_and_stays_unknown() {
        let tmp = tempfile::TempDir::new().unwrap();
        struct ExistsOnlyRunner;
        impl CommandRunner for ExistsOnlyRunner {
            fn run(&self, _: &str, _: &[&str]) -> anyhow::Result<std::process::Output> {
                unreachable!("detect must not execute external commands")
            }
            fn exists(&self, _: &str) -> bool {
                true
            }
        }
        let cleaner = CliCleaner::docker(tmp.path(), Box::new(ExistsOnlyRunner));
        assert!(matches!(cleaner.detect().status, ScanStatus::Unknown));
    }

    #[test]
    fn colima_branches_key_on_the_colima_constructor() {
        // Every colima-specific safety branch (running-state probe, brew
        // service skip, fstrim hold, double-confirmed fallback) rides
        // `is_colima()`, which keys on the display name: pin the coupling
        // so a rename or a second cleaner reusing the name cannot
        // silently gain or lose the ordered-teardown behavior.
        let tmp = tempfile::TempDir::new().unwrap();
        assert!(CliCleaner::colima_prune(tmp.path(), Box::new(MissingToolRunner)).is_colima());
        assert!(!CliCleaner::docker(tmp.path(), Box::new(MissingToolRunner)).is_colima());
        assert!(!CliCleaner::bun(Box::new(MissingToolRunner)).is_colima());
    }

    #[test]
    fn colima_advisory_reports_disk_images() {
        let tmp = tempfile::TempDir::new().unwrap();
        write_sparse_image(&tmp.path().join(".colima/_lima/colima/disk"));
        let cleaner = CliCleaner::colima_prune(tmp.path(), Box::new(MissingToolRunner));
        let text = cleaner
            .advisory()
            .expect("advisory when colima disk exists");
        assert!(text.contains("[colima]"), "{text}");
        assert!(text.contains("fstrim"), "{text}");
    }

    #[test]
    fn colima_confirm_message_describes_the_actual_action() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaner = CliCleaner::colima_prune(tmp.path(), Box::new(MissingToolRunner));
        let msg = cleaner
            .confirm_message
            .expect("colima has a confirmation prompt");
        assert!(msg.contains("fstrim"), "{msg}");
        assert!(
            !msg.contains("delete ALL stopped"),
            "the prompt must not describe colima delete: {msg}"
        );
        assert!(msg.contains("~/.colima"), "{msg}");
        assert!(msg.contains("deleted instead"), "{msg}");
        assert!(
            !msg.contains("Continue?"),
            "the explanation must not carry the prompt text: dialoguer clears one line, so a wrapped Confirm prompt doubles the message: {msg}"
        );
    }

    #[test]
    fn colima_fallback_delete_refuses_non_tty_stdin() {
        // PBI 69: the fallback delete removes the whole ~/.colima tree, VM
        // disk images included. colima's full deletion is TTY-only: a
        // non-TTY stdin cannot show the confirm, so the clean must refuse
        // with the standard remedy and delete nothing — the same non-TTY
        // floor as ios-backup / apfs-snapshot.
        if prompt::is_interactive() {
            // On a TTY the confirm prompt would block a test run; the TTY
            // behavior is pinned by the E2E suite instead.
            return;
        }
        let tmp = tempfile::TempDir::new().unwrap();
        let disk = tmp.path().join(".colima/_lima/colima/disk");
        fs::create_dir_all(disk.parent().unwrap()).unwrap();
        fs::write(&disk, b"vm disk bytes").unwrap();
        let cleaner = CliCleaner::colima_prune(tmp.path(), Box::new(MissingToolRunner));
        let result = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions::default(),
            )
            .expect("the refusal is a skip, not an error");
        assert_eq!(
            result.bytes_freed, 0,
            "the refusal must report zero freed bytes"
        );
        assert!(disk.exists(), "the VM disk must survive the refusal");
    }

    #[test]
    fn colima_clean_proceeds_silently_while_confirm_suppressed() {
        // PBI 81 (the previously unpinned suppressed path): when the TUI
        // has suppressed the per-cleaner confirms, the confirm gate must
        // stay silent and proceed — never prompt, never cancel, never
        // error through a bailing port (NonInteractive.confirm() would
        // bail and fail the clean). The non-TTY floor at the fallback
        // delete still refuses the deletion itself.
        if prompt::is_interactive() {
            // On a TTY the suppressed path cannot be observed without a
            // real prompt; the E2E suite pins the TTY behavior instead.
            return;
        }
        let tmp = tempfile::TempDir::new().unwrap();
        let disk = tmp.path().join(".colima/_lima/colima/disk");
        fs::create_dir_all(disk.parent().unwrap()).unwrap();
        fs::write(&disk, b"vm disk bytes").unwrap();
        let cleaner = CliCleaner::colima_prune(tmp.path(), Box::new(MissingToolRunner));
        prompt::set_confirm_suppressed(true);
        let result = cleaner.clean(
            false,
            &crate::progress::DeepSuppressReporter,
            &crate::cleaner::CleanOptions::default(),
        );
        prompt::set_confirm_suppressed(false);
        let result = result.expect("a suppressed confirm must proceed, not error");
        assert_eq!(result.bytes_freed, 0, "the floor refusal frees nothing");
        assert!(disk.exists(), "the VM disk must survive the floor refusal");
    }

    #[test]
    fn confirm_prompt_ownership_lives_in_the_port() {
        // The confirm gate's prompt contracts — the TTY resolution, the TUI
        // suppression, the explanation placement, and the one-line Confirm
        // prompt — are owned by the prompt port (PBI 55, PBI 81): the
        // cleaner names `confirm_on_tty` and handles the answer, so the
        // dialoguer-redraw fix cannot resurface per call site. The
        // suspension and None semantics are behaviorally tested in the
        // port's own tests (prompt::tests::tty_prompt_suspends_live_output_*,
        // prompt::tests::confirm_on_tty_*); this pins the seam shape.
        let src = include_str!("generic.rs");
        let start = src
            .find("fn clean_with_mode(")
            .expect("clean_with_mode source present");
        let end = src[start..]
            .find("impl Cleaner for PathCleaner")
            .map(|i| start + i)
            .unwrap_or(src.len());
        let body = &src[start..end];
        assert!(
            body.contains("confirm_on_tty"),
            "the confirm gate must run through the port's confirm_on_tty"
        );
        assert!(
            !body.contains("TtyPrompt"),
            "the cleaner must not resolve the TTY or name the adapter — the port owns the TTY resolution"
        );
        assert!(
            !body.contains("dialoguer::"),
            "the cleaner must not call dialoguer directly (the port owns the prompt)"
        );
        assert!(
            !body.contains("confirm_suppressed()"),
            "the cleaner must not hand-roll the TUI-suppression predicate — the port owns it"
        );
        assert!(
            !body.contains("with_prompt"),
            "the Confirm prompt must stay one short line — the long explanation prints as normal output above it, because dialoguer clears one line and a wrapped prompt doubles the message"
        );
    }

    #[test]
    fn non_vm_cleaner_has_no_advisory() {
        let cleaner = CliCleaner::npm(Box::new(MissingToolRunner));
        assert!(cleaner.advisory().is_none());
    }

    // ── PBI 43: PathCleaner skip visibility (SkippedEntry + uses_trash truth) ──

    #[test]
    fn clean_filtered_records_seam_skips_and_claims_no_trash_for_them() {
        // PBI 43: a permission-denied deletion is seam-classified skippable
        // and must surface as a SkippedEntry instead of a silent Ok(0). The
        // refusal comes from the test-only backend override: the platform
        // backends (Finder via osascript, trashItemAtURL via trashd) move
        // entries out of read-only parents on modern macOS, so a chmod alone
        // no longer forces the deterministic failure. The opts carry the
        // Trash mode, so the assertion follows the seam truth. The override
        // guard holds TEST_LOCK internally: no separate hold here (PBI 71).
        let _backend = crate::trash::TrashBackendOverrideGuard::set();
        let tmp = tempfile::TempDir::new().unwrap();
        let parent = tmp.path().join("locked");
        let dir = parent.join("cache");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("data.bin"), vec![0u8; 1024]).unwrap();
        let cleaner = PathCleaner::delete_dirs("test-eacces", dir.clone());
        let opts = crate::cleaner::CleanOptions {
            all: true,
            include_manual: true,
            older_than_days: None,
            larger_than_mb: None,
            trash_mode: crate::trash::TrashMode::Trash,
            ..Default::default()
        };
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner.clean(false, &reporter, &opts).unwrap();
        assert!(dir.exists(), "a permission-denied dir must survive");
        assert_eq!(
            result.skipped.len(),
            1,
            "the seam-classified failure must be recorded as a SkippedEntry"
        );
        assert_eq!(result.skipped[0].path, dir, "the skip must carry the path");
        // Typed classification (PBI 59): the seam's skip carries the variant,
        // not prose, so a reworded message cannot flip the skip.
        assert!(
            matches!(
                &result.skipped[0].reason,
                crate::cleaner::SkipCause::Delete(crate::cleaner::DeleteError::TrashRefused(_))
            ),
            "the skip must carry the typed TrashRefused classification: {:?}",
            result.skipped[0].reason
        );
        assert!(
            !result.uses_trash,
            "a run where nothing was deleted must not claim Trash"
        );
        assert_eq!(result.bytes_freed, 0, "nothing was deleted");
    }

    #[test]
    fn clean_filtered_all_nonexistent_targets_claim_no_trash() {
        // PBI 43: a zero-deletion run (all targets nonexistent) must report
        // uses_trash == false instead of the unconditionally resolved mode.
        // The global is pinned to trash so the old `mode.resolve()` reporting
        // would claim Trash for a run that deleted nothing.
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaner = PathCleaner::node_gyp(tmp.path(), Box::new(MissingToolRunner));
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner
            .clean(false, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert!(
            !result.uses_trash,
            "a run where nothing was deleted must not claim Trash"
        );
        assert_eq!(result.bytes_freed, 0, "nothing exists to delete");
        assert!(
            result.skipped.is_empty(),
            "nonexistent targets record no skip"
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
    fn colima_web_confirmations_and_approved_fallback_delete() {
        let _guard = PromptDisableGuard::new();
        let npm = CliCleaner::npm(Box::new(MissingToolRunner));
        assert!(npm.web_confirmations(None, None).is_empty());

        let tmp = tempfile::TempDir::new().unwrap();
        let disk = tmp.path().join(".colima/_lima/colima/disk");
        fs::create_dir_all(disk.parent().unwrap()).unwrap();
        fs::write(&disk, b"vm disk bytes").unwrap();

        let colima = CliCleaner::colima_prune(
            tmp.path(),
            Box::new(
                crate::test_helpers::MockRunner::new()
                    .with_not_found()
                    .with_success("chflags"),
            ),
        );
        let reqs = colima.web_confirmations(None, None);
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].id, "colima_full_delete");
        assert_eq!(reqs[0].target, "colima");

        let refused = colima
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &CleanOptions {
                    trash_mode: crate::trash::TrashMode::Permanent,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(refused.bytes_freed, 0);
        assert!(disk.exists());

        let approved = colima
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &CleanOptions {
                    trash_mode: crate::trash::TrashMode::Permanent,
                    approved_confirmations: vec!["colima_full_delete".to_string()],
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(approved.bytes_freed > 0);
        assert!(!disk.exists());
    }

    // ── PBI 2026-12-06-06: colima ordered full delete ──

    /// Args-aware stub for the ordered-teardown tests: answers per
    /// (program, first-arg) and records every call in order, so the
    /// status-probe → prune → fstrim sequence is pinnable. `MockRunner`
    /// cannot do this: it answers per program only.
    #[derive(Clone)]
    struct ColimaOrderStub {
        calls: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        status_code: i32,
        prune_code: i32,
        fstrim_code: i32,
        brew_exists: bool,
        brew_stdout: String,
        pgrep_hit: bool,
        pgrep_error: bool,
    }

    impl ColimaOrderStub {
        fn new() -> Self {
            Self {
                calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                status_code: 0,
                prune_code: 0,
                fstrim_code: 0,
                brew_exists: false,
                brew_stdout: String::new(),
                pgrep_hit: false,
                pgrep_error: false,
            }
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl CommandRunner for ColimaOrderStub {
        fn run(&self, program: &str, args: &[&str]) -> Result<std::process::Output> {
            use std::os::unix::process::ExitStatusExt;
            self.calls
                .lock()
                .unwrap()
                .push(format!("{program} {}", args.join(" ")));
            if program == "pgrep" && self.pgrep_error {
                anyhow::bail!("failed to spawn `pgrep`: simulated probe failure");
            }
            let code: i32 = match (program, args.first().copied()) {
                ("colima", Some("status")) => self.status_code,
                ("colima", Some("prune")) => self.prune_code,
                ("colima", Some("ssh")) => self.fstrim_code,
                ("pgrep", _) => {
                    if self.pgrep_hit {
                        0
                    } else {
                        1
                    }
                }
                _ => 0,
            };
            let stdout = if program == "brew" {
                self.brew_stdout.clone().into_bytes()
            } else {
                Vec::new()
            };
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(code << 8),
                stdout,
                stderr: Vec::new(),
            })
        }

        fn exists(&self, program: &str) -> bool {
            match program {
                "colima" => true,
                "brew" => self.brew_exists,
                _ => true,
            }
        }
    }

    /// A colima cleaner over a tempdir HOME with one measurable file, so the
    /// prune delta the half-complete rules read is non-zero.
    fn colima_with_measurable_tree(home: &Path, stub: ColimaOrderStub) -> CliCleaner {
        let dir = home.join(".colima");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("keep.bin"), vec![0u8; 4096]).unwrap();
        CliCleaner::colima_prune(home, Box::new(stub))
    }

    #[test]
    fn colima_risk_stays_risky_and_never_runs_unattended() {
        // The ordered teardown stays destructive and irreversible, so
        // `--yes`/`auto` (Safe-only) must keep skipping it.
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaner = CliCleaner::colima_prune(tmp.path(), Box::new(MissingToolRunner));
        assert_eq!(cleaner.risk(), Risk::Risky);
        assert!(!cleaner.auto_clean_allowed(), "Risky never runs unattended");
    }

    #[test]
    fn colima_vm_disk_exists_only_for_real_disk_paths() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaner = CliCleaner::colima_prune(tmp.path(), Box::new(MissingToolRunner));
        assert!(!cleaner.colima_vm_disk_exists(), "no _lima yet: no disk");
        // A stray asset file is not a VM disk: the fallback stays single-confirm.
        fs::create_dir_all(tmp.path().join(".colima/_lima/colima")).unwrap();
        fs::write(tmp.path().join(".colima/_lima/colima/dummy.img"), b"x").unwrap();
        assert!(
            !cleaner.colima_vm_disk_exists(),
            "dummy.img is not a disk path"
        );
        fs::write(tmp.path().join(".colima/_lima/colima/disk"), b"vm").unwrap();
        assert!(cleaner.colima_vm_disk_exists(), "disk counts");
    }

    #[test]
    fn colima_vm_disk_exists_covers_datadisk() {
        let tmp = tempfile::TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join(".colima/_lima/_disks/colima")).unwrap();
        fs::write(
            tmp.path().join(".colima/_lima/_disks/colima/datadisk"),
            b"vm",
        )
        .unwrap();
        let cleaner = CliCleaner::colima_prune(tmp.path(), Box::new(MissingToolRunner));
        assert!(cleaner.colima_vm_disk_exists());
    }

    #[test]
    fn colima_second_confirm_names_the_destruction_and_the_cache_only_path() {
        // The double-confirmation wording pin: the second gate must be
        // unmistakable for the first (prune) confirm, name the irreversible
        // scope, and point at the cache-only alternative. The explanation
        // prints above the one-line Confirm prompt, so it must not carry the
        // prompt text itself (the dialoguer one-line rule).
        assert!(
            COLIMA_FULL_DELETE_SECOND_CONFIRM.contains("Second confirmation"),
            "{COLIMA_FULL_DELETE_SECOND_CONFIRM}"
        );
        assert!(
            COLIMA_FULL_DELETE_SECOND_CONFIRM.contains("containers, images and volumes"),
            "{COLIMA_FULL_DELETE_SECOND_CONFIRM}"
        );
        assert!(
            COLIMA_FULL_DELETE_SECOND_CONFIRM.contains("colima prune"),
            "{COLIMA_FULL_DELETE_SECOND_CONFIRM}"
        );
        assert!(
            !COLIMA_FULL_DELETE_SECOND_CONFIRM.contains("Continue?"),
            "{COLIMA_FULL_DELETE_SECOND_CONFIRM}"
        );
        assert!(
            !COLIMA_FULL_DELETE_SECOND_CONFIRM.contains("Proceed?"),
            "{COLIMA_FULL_DELETE_SECOND_CONFIRM}"
        );
    }

    #[test]
    fn colima_running_state_prefers_colima_status() {
        // `colima status` exit 0 means live, even when pgrep would miss
        // (short-lived wrapper processes): the status probe wins and pgrep
        // is never consulted.
        let tmp = tempfile::TempDir::new().unwrap();
        let stub = ColimaOrderStub::new();
        let cleaner = CliCleaner::colima_prune(tmp.path(), Box::new(stub.clone()));
        assert_eq!(cleaner.colima_running_state(), RunningState::Running);
        assert_eq!(stub.calls(), vec!["colima status".to_string()]);
    }

    #[test]
    fn colima_running_state_falls_back_to_pgrep() {
        // A failed status defers to the fail-closed pgrep guard.
        let tmp = tempfile::TempDir::new().unwrap();
        let hit = ColimaOrderStub {
            status_code: 1,
            pgrep_hit: true,
            ..ColimaOrderStub::new()
        };
        let cleaner = CliCleaner::colima_prune(tmp.path(), Box::new(hit.clone()));
        assert_eq!(cleaner.colima_running_state(), RunningState::Running);
        assert!(
            hit.calls().iter().any(|c| c.starts_with("pgrep")),
            "pgrep must be consulted when status fails: {:?}",
            hit.calls()
        );

        let miss = ColimaOrderStub {
            status_code: 1,
            ..ColimaOrderStub::new()
        };
        let cleaner = CliCleaner::colima_prune(tmp.path(), Box::new(miss.clone()));
        assert_eq!(cleaner.colima_running_state(), RunningState::Stopped);

        let broken = ColimaOrderStub {
            status_code: 1,
            pgrep_error: true,
            ..ColimaOrderStub::new()
        };
        let cleaner = CliCleaner::colima_prune(tmp.path(), Box::new(broken));
        assert_eq!(cleaner.colima_running_state(), RunningState::Unknown);
    }

    #[test]
    fn colima_ordered_calls_run_status_before_prune_before_fstrim() {
        if prompt::is_interactive() {
            return;
        }
        let tmp = tempfile::TempDir::new().unwrap();
        let stub = ColimaOrderStub::new();
        let cleaner = colima_with_measurable_tree(tmp.path(), stub.clone());
        let result = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions::default(),
            )
            .unwrap();
        assert_eq!(
            stub.calls(),
            vec![
                "colima status".to_string(),
                "colima prune --all --force".to_string(),
                "colima ssh -- sudo fstrim -av".to_string(),
            ],
            "probe before prune before fstrim"
        );
        assert!(
            result.skipped.is_empty(),
            "a healthy running VM records no skips: {:?}",
            result.skipped
        );
    }

    #[test]
    fn colima_stopped_vm_runs_prune_only_and_records_the_fstrim_skip() {
        if prompt::is_interactive() {
            return;
        }
        let tmp = tempfile::TempDir::new().unwrap();
        let stub = ColimaOrderStub {
            status_code: 1,
            ..ColimaOrderStub::new()
        };
        let cleaner = colima_with_measurable_tree(tmp.path(), stub.clone());
        let result = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions::default(),
            )
            .unwrap();
        let calls = stub.calls();
        assert!(
            calls.iter().any(|c| c == "colima prune --all --force"),
            "prune still runs against a stopped VM: {calls:?}"
        );
        assert!(
            !calls.iter().any(|c| c.starts_with("colima ssh")),
            "fstrim must not run against a stopped VM: {calls:?}"
        );
        assert_eq!(
            result.skipped.len(),
            1,
            "the explicit fstrim skip must be recorded: {:?}",
            result.skipped
        );
        assert!(
            result.skipped[0].reason.to_string().contains("fstrim"),
            "the skip must name fstrim: {:?}",
            result.skipped[0].reason
        );
    }

    #[test]
    fn colima_unknown_liveness_runs_prune_only_and_never_fstrim() {
        // Fail-closed: `colima status` fails AND pgrep errors (Unknown) —
        // fstrim must not run against unconfirmed liveness. Prune still
        // runs, and the hold is recorded as an explicit skip.
        if prompt::is_interactive() {
            return;
        }
        let tmp = tempfile::TempDir::new().unwrap();
        let stub = ColimaOrderStub {
            status_code: 1,
            pgrep_error: true,
            ..ColimaOrderStub::new()
        };
        let cleaner = colima_with_measurable_tree(tmp.path(), stub.clone());
        let result = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions::default(),
            )
            .unwrap();
        let calls = stub.calls();
        assert!(
            calls.iter().any(|c| c == "colima prune --all --force"),
            "prune still runs when liveness is unknown: {calls:?}"
        );
        assert!(
            !calls.iter().any(|c| c.starts_with("colima ssh")),
            "fstrim must not run when liveness is unknown: {calls:?}"
        );
        assert!(
            result
                .skipped
                .iter()
                .any(|s| s.reason.to_string().contains("liveness unknown")),
            "the Unknown hold must be recorded: {:?}",
            result.skipped
        );
    }

    #[test]
    fn colima_brew_running_service_is_recorded_while_prune_still_runs() {
        if prompt::is_interactive() {
            return;
        }
        let tmp = tempfile::TempDir::new().unwrap();
        let mut base = ColimaOrderStub::new();
        base.brew_exists = true;
        base.brew_stdout =
            "colima started user ~/Library/LaunchAgents/homebrew.mxcl.colima.plist".to_string();
        let cleaner = colima_with_measurable_tree(tmp.path(), base.clone());
        let result = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions::default(),
            )
            .unwrap();
        assert!(
            base.calls()
                .iter()
                .any(|c| c == "colima prune --all --force"),
            "prune still runs past the racing-service warning: {:?}",
            base.calls()
        );
        assert!(
            result
                .skipped
                .iter()
                .any(|s| s.reason.to_string().contains("brew services")),
            "the racing service must be a skipped entry: {:?}",
            result.skipped
        );
    }

    #[test]
    fn colima_brew_absent_records_no_skip() {
        if prompt::is_interactive() {
            return;
        }
        let tmp = tempfile::TempDir::new().unwrap();
        let stub = ColimaOrderStub::new();
        let cleaner = colima_with_measurable_tree(tmp.path(), stub);
        let result = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions::default(),
            )
            .unwrap();
        assert!(
            result.skipped.is_empty(),
            "no brew, no racing service, no skips: {:?}",
            result.skipped
        );
    }

    #[test]
    fn colima_failed_fstrim_after_measurable_prune_is_recorded_not_silent() {
        if prompt::is_interactive() {
            return;
        }
        let tmp = tempfile::TempDir::new().unwrap();
        let stub = ColimaOrderStub {
            fstrim_code: 1,
            ..ColimaOrderStub::new()
        };
        let cleaner = colima_with_measurable_tree(tmp.path(), stub.clone());
        let result = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions::default(),
            )
            .unwrap();
        assert!(
            stub.calls().iter().any(|c| c.starts_with("colima ssh")),
            "a live VM still attempts fstrim: {:?}",
            stub.calls()
        );
        assert_eq!(
            result.skipped.len(),
            1,
            "the half-complete fstrim failure must be recorded: {:?}",
            result.skipped
        );
        assert!(
            result.skipped[0].reason.to_string().contains("fstrim"),
            "{:?}",
            result.skipped[0].reason
        );
    }

    #[test]
    fn colima_main_prune_failure_with_measurable_dir_is_recorded() {
        if prompt::is_interactive() {
            return;
        }
        let tmp = tempfile::TempDir::new().unwrap();
        let stub = ColimaOrderStub {
            prune_code: 1,
            ..ColimaOrderStub::new()
        };
        let cleaner = colima_with_measurable_tree(tmp.path(), stub);
        let result = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions::default(),
            )
            .unwrap();
        assert!(
            result
                .skipped
                .iter()
                .any(|s| s.reason.to_string().contains("prune failed")),
            "a failed prune over a measurable tree must not look clean: {:?}",
            result.skipped
        );
    }

    #[test]
    fn colima_tool_failure_without_measurable_dir_warns_only() {
        // The conservative floor: with nothing measurable the old warn-only
        // contract stays, so tool-missing-shaped runs keep their exit code.
        if prompt::is_interactive() {
            return;
        }
        let tmp = tempfile::TempDir::new().unwrap();
        let stub = ColimaOrderStub {
            prune_code: 1,
            ..ColimaOrderStub::new()
        };
        let cleaner = CliCleaner::colima_prune(tmp.path(), Box::new(stub));
        let result = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions::default(),
            )
            .unwrap();
        assert!(
            result.skipped.is_empty(),
            "nothing measurable, nothing recorded: {:?}",
            result.skipped
        );
    }

    // ── PBI 2026-12-06-03: python-toolchain ordered clean ──

    /// A runner that records every invocation in order, so the
    /// venv-deletion-before-prune sequence is pinnable. `uv` exists and
    /// succeeds; `chflags` is permitted for the permanent-mode seam.
    #[derive(Default, Clone)]
    struct OrderRecordingRunner {
        calls: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl CommandRunner for OrderRecordingRunner {
        fn run(&self, program: &str, args: &[&str]) -> Result<std::process::Output> {
            use std::os::unix::process::ExitStatusExt;
            self.calls
                .lock()
                .unwrap()
                .push(format!("{program} {}", args.join(" ")));
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(0),
                stdout: vec![],
                stderr: vec![],
            })
        }
        fn exists(&self, program: &str) -> bool {
            program == "uv" || program == "chflags"
        }
    }

    /// A stale venv project under `root`: old sources, a real
    /// `pyvenv.cfg` marker, sized venv contents.
    fn stale_venv_fixture(root: &Path, name: &str) -> PathBuf {
        let project = root.join(name);
        let venv = project.join(".venv");
        std::fs::create_dir_all(venv.join("lib/site-packages")).unwrap();
        std::fs::write(venv.join("pyvenv.cfg"), "home = /usr/bin\n").unwrap();
        std::fs::write(venv.join("lib/site-packages/mod.py"), vec![0u8; 4096]).unwrap();
        std::fs::write(project.join("main.py"), b"print(1)").unwrap();
        let status = std::process::Command::new("touch")
            .args(["-t", "202001010000"])
            .arg(project.join("main.py"))
            .status()
            .unwrap();
        assert!(status.success());
        project
    }

    fn permanent_opts() -> crate::cleaner::CleanOptions {
        crate::cleaner::CleanOptions {
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        }
    }

    #[test]
    fn python_toolchain_deletes_venv_before_prune() {
        // The order pin: phase 1 (stale `.venv` deletion) lands on the
        // filesystem BEFORE phase 2 (`uv cache prune --force`) runs. The
        // prune call must be the LAST runner invocation — a prune-first
        // regression would put it before the deletion-phase calls.
        let tmp = tempfile::TempDir::new().unwrap();
        let project = stale_venv_fixture(tmp.path(), "old-py");

        let runner = OrderRecordingRunner::default();
        let cleaner = PythonToolchainCleaner::new(
            tmp.path(),
            vec![tmp.path().to_path_buf()],
            Box::new(runner.clone()),
        )
        .with_tmpdir(None);
        let result = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &permanent_opts(),
            )
            .unwrap();
        assert!(
            !project.join(".venv").exists(),
            "the stale .venv must be deleted"
        );
        assert!(
            project.join("main.py").exists(),
            "project sources must survive the ordered clean"
        );
        let calls = runner.calls.lock().unwrap();
        assert!(
            calls.iter().any(|c| c == "uv cache prune --force"),
            "the prune phase must run: {calls:?}"
        );
        assert_eq!(
            calls.last().map(String::as_str),
            Some("uv cache prune --force"),
            "prune runs after the deletion phase, never first: {calls:?}"
        );
        assert!(
            calls
                .iter()
                .all(|c| c.starts_with("uv ") || c.starts_with("chflags")),
            "no running process is ever touched (no pkill/pgrep/pip): {calls:?}"
        );
        assert_eq!(result.name, "python-toolchain");
        assert!(result.bytes_freed > 0);
        assert!(result.skipped.is_empty(), "{:?}", result.skipped);
    }

    #[test]
    fn python_toolchain_dry_run_deletes_nothing_and_invokes_nothing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let project = stale_venv_fixture(tmp.path(), "old-py");

        let runner = OrderRecordingRunner::default();
        let cleaner = PythonToolchainCleaner::new(
            tmp.path(),
            vec![tmp.path().to_path_buf()],
            Box::new(runner.clone()),
        )
        .with_tmpdir(None);
        let result = cleaner
            .clean(
                true,
                &crate::progress::DeepSuppressReporter,
                &permanent_opts(),
            )
            .unwrap();
        assert!(project.join(".venv").exists(), "dry-run must not delete");
        assert!(
            runner.calls.lock().unwrap().is_empty(),
            "dry-run must not invoke any tool"
        );
        assert!(result.bytes_freed > 0, "the plan carries the estimate");
    }

    #[test]
    fn python_toolchain_prune_spawn_failure_warns_and_keeps_venv_deletions() {
        // The prune is best-effort reclamation: when `uv` cannot even be
        // spawned, the run warns, records the uv half as skipped, and keeps
        // the phase-1 deletions instead of failing.
        struct FailingUvRunner;
        impl CommandRunner for FailingUvRunner {
            fn run(&self, program: &str, _args: &[&str]) -> Result<std::process::Output> {
                if program == "uv" {
                    anyhow::bail!("spawn failed");
                }
                use std::os::unix::process::ExitStatusExt;
                Ok(std::process::Output {
                    status: std::process::ExitStatus::from_raw(0),
                    stdout: vec![],
                    stderr: vec![],
                })
            }
            fn exists(&self, program: &str) -> bool {
                program == "uv" || program == "chflags"
            }
        }

        let tmp = tempfile::TempDir::new().unwrap();
        let project = stale_venv_fixture(tmp.path(), "old-py");

        let cleaner = PythonToolchainCleaner::new(
            tmp.path(),
            vec![tmp.path().to_path_buf()],
            Box::new(FailingUvRunner),
        )
        .with_tmpdir(None);
        let result = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &permanent_opts(),
            )
            .expect("a prune spawn failure must not fail the run");
        assert!(
            !project.join(".venv").exists(),
            "phase-1 deletions stand past a prune failure"
        );
        assert_eq!(
            result.skipped.len(),
            1,
            "the failed prune rides as a skipped entry: {:?}",
            result.skipped
        );
        assert_eq!(result.skipped[0].path, tmp.path().join(".cache/uv"));
        assert!(
            result.skipped[0]
                .reason
                .to_string()
                .contains("uv clean could not run"),
            "the skip names the failed prune: {:?}",
            result.skipped[0].reason
        );
        assert!(result.bytes_freed > 0, "venv bytes still count");
    }

    #[test]
    fn python_toolchain_risk_is_manual_never_unattended() {
        // A `.venv` costs a full `pip install` to recreate: the composite
        // keeps the project-artifacts side's Manual risk.
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaner = PythonToolchainCleaner::new(
            tmp.path(),
            vec![tmp.path().to_path_buf()],
            Box::new(OrderRecordingRunner::default()),
        );
        assert_eq!(cleaner.risk(), Risk::Manual);
        assert!(!cleaner.auto_clean_allowed());
        assert!(cleaner.is_available());
        assert_eq!(cleaner.name(), "python-toolchain");
    }

    #[test]
    fn python_toolchain_advisory_names_the_venv_first_order() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaner = PythonToolchainCleaner::new(
            tmp.path(),
            vec![tmp.path().to_path_buf()],
            Box::new(OrderRecordingRunner::default()),
        );
        let advisory = cleaner.advisory().expect("the order must be advised");
        assert!(
            advisory.contains("FIRST") && advisory.contains("prune"),
            "the advisory must name the venv-first order: {advisory}"
        );
    }

    #[test]
    fn python_toolchain_detect_sums_both_phases() {
        let tmp = tempfile::TempDir::new().unwrap();
        stale_venv_fixture(tmp.path(), "old-py");

        let cleaner = PythonToolchainCleaner::new(
            tmp.path(),
            vec![tmp.path().to_path_buf()],
            Box::new(crate::test_helpers::MockRunner::new().with_not_found()),
        )
        .with_tmpdir(None);
        let result = cleaner.detect();
        match result.status {
            ScanStatus::Pruneable(bytes) => assert!(bytes > 0),
            other => panic!("a stale venv must detect as pruneable: {other:?}"),
        }
    }
}
