use sasurahime::{
    batch, cleaner, cleaners, command, config, doctor, explorer, format, hint, history,
    interactive, progress, safety, scan_cache, scanner, unattended,
};
// The cleaner registry and the clean seams (PBI 2026-12-04-02) are library
// items now: the binary only names them here.
use sasurahime::registry::{
    all_cleaners, builtin_target_names, caches_group_cleaners, clean_by_name,
    clean_by_name_with_thin, core_cleaners, dispatch_clean, log_cleaner_from_config,
    project_artifact_roots, run_clean_target, run_hints_clean, run_xcode_clean, CleanTarget,
    ALL_TARGETS,
};
// Stage 3 (PBI 2026-11-21-05) moved the freed-message wording to its line
// family's one owner (batch.rs); the bin-side pins keep reaching it through
// this test-only import.
#[cfg(test)]
use sasurahime::batch::freed_message;

use clap::{Parser, Subcommand};
use cleaner::{CleanOptions, CleanResult, Cleaner};
use command::SystemCommandRunner;
use config::Config;
use progress::{build_reporter_from_flags, merge_suppress_flags, ProgressReporter};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Parser)]
#[command(
    name = "sasurahime",
    version = env!("CARGO_PKG_VERSION"),
    about = "macOS developer cache cleaner",
    help_template = "\n{name} {version}\n{about-with-newline}\n{usage-heading} {usage}\n\n{all-args}\n"
)]
struct Cli {
    /// Non-interactive: clean all pruneable caches without prompting.
    /// With --permanent, one final "Are you sure?" confirmation still runs;
    /// declining it (or a closed stdin) exits non-zero.
    #[arg(long)]
    yes: bool,
    /// Permanently delete files instead of moving to Trash.
    /// By default, files are moved to macOS Trash for safety.
    #[arg(long)]
    permanent: bool,

    /// Suppress per-entry progress output (spinner only)
    #[arg(long)]
    suppress: bool,

    /// Suppress all output including spinner
    #[arg(long)]
    deep_suppress: bool,

    /// Print detailed file/dir and command output for each operation
    #[arg(long, global = true)]
    verbose: bool,

    /// Dry run: show what would be cleaned without deleting anything
    #[arg(long, global = true)]
    dry_run: bool,

    /// Path to config file (default: ~/.config/sasurahime/config.toml)
    #[arg(long)]
    config: Option<PathBuf>,

    /// Disable Unicode box-drawing characters in stats output
    #[arg(long, global = true)]
    no_unicode: bool,

    /// Disable the persistent scan cache (always full walks)
    #[arg(long, global = true)]
    no_cache: bool,

    /// Global age filter in days (clean --all): only entries older than this
    #[arg(long, global = true)]
    older_than: Option<u32>,

    /// Global size filter in MB (clean --all): only dirs of at least this size
    #[arg(long, global = true)]
    larger_than: Option<u64>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Scan cache locations and report sizes
    Scan {
        /// Output machine-readable JSON instead of the table (no hints, no prompts)
        #[arg(long)]
        json: bool,
    },
    /// Clean a specific cache target
    Clean {
        #[command(subcommand)]
        target: CleanTarget,
    },
    /// List cache targets
    Targets,
    /// Explore disk usage by app — discover and act (OmniDiskSweeper-style)
    Explore {
        /// Show top N largest entries per section (default: 20)
        #[arg(long, default_value = "20")]
        top: usize,
        /// Show all entries (overrides --top)
        #[arg(long)]
        all: bool,
        /// Scan this root directory instead of defaults (repeatable)
        #[arg(long = "dir", value_name = "PATH")]
        dirs: Vec<PathBuf>,
    },
    /// Show deletion history and statistics
    #[command(visible_alias = "history")]
    Stats {
        /// Show only the last N entries
        #[arg(long, default_value = "10")]
        last: usize,
    },
    /// Diagnose Full Disk Access (FDA) problems before scanning
    Doctor,
    /// Serve the local Web UI over loopback HTTP (token-gated)
    Web {
        /// Port to bind (0 = ephemeral)
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// Do not open the browser automatically
        #[arg(long)]
        no_open: bool,
        /// Read-only mode: job submission and config writes are rejected
        #[arg(long)]
        frozen: bool,
        /// Serve frontend assets from this directory instead of the embedded bundle
        #[arg(long)]
        dev_dir: Option<PathBuf>,
    },
    /// Unattended policy apply: cleans only what the [policy] section allows.
    /// Irreversible (Risky) targets never run unattended.
    Auto {
        /// Show what would be cleaned without deleting anything
        #[arg(long)]
        dry_run: bool,
    },
}

fn home() -> PathBuf {
    // An EMPTY HOME is filtered inside the crate-wide resolver
    // (config::resolved_home_dir) exactly like the tripwire's empty filter
    // (is_safe_delete_target): PathBuf::from("") would silently resolve
    // every cache/history path against the process CWD.
    config::resolved_home_dir().expect("cannot determine HOME directory")
}

/// Cleaners that accept `[cleaner.<name>]` filters, keyed by `Cleaner::name()`.
///
/// The set matches what actually runs: the core cleaners (the macro table's
/// two sections), the discovered plugin cleaners (`plugins`, discovered with
/// the same reserved exclusion as all_cleaners) and user-defined `[[custom]]`
/// targets. A `[cleaner.<plugin>]` block is therefore a known name; the
/// capability stays trait-owned (PBI-82 fence), and plugins keep the trait
/// default `PerCleanerFilters::None` because the plugin protocol has no
/// per-cleaner filter mechanism, so a field on one warns with the existing
/// no-per-cleaner-filters wording.
fn filter_support(
    home: &std::path::Path,
    config: &config::Config,
    plugins: &[cleaners::plugin::PluginCleaner],
) -> Vec<(String, cleaner::PerCleanerFilters)> {
    let mut support: Vec<(String, cleaner::PerCleanerFilters)> = core_cleaners(home, config)
        .into_iter()
        .map(|c| (c.name().to_string(), c.per_cleaner_filters()))
        .chain(
            plugins
                .iter()
                .map(|p| (p.name().to_string(), p.per_cleaner_filters())),
        )
        .collect();
    for ct in &config.custom {
        support.push((ct.name.clone(), cleaner::PerCleanerFilters::None));
    }
    support
}

/// Lists `[cleaner.*]` settings that no cleaner will apply. Pure so the wording
/// can be tested without capturing stderr.
fn ineffective_per_cleaner_settings(
    config: &config::Config,
    support: &[(String, cleaner::PerCleanerFilters)],
) -> Vec<String> {
    let mut keys: Vec<&String> = config.per_cleaner.keys().collect();
    keys.sort();
    let mut out = Vec::new();
    for key in keys {
        let pcc = &config.per_cleaner[key];
        let Some((_, capability)) = support.iter().find(|(n, _)| n == key.as_str()) else {
            out.push(format!("[{key}] unknown cleaner name"));
            continue;
        };
        let mut fields = Vec::new();
        if pcc.older_than_days.is_some() && *capability == cleaner::PerCleanerFilters::None {
            fields.push("older_than_days");
        }
        if pcc.larger_than_mb.is_some() && *capability != cleaner::PerCleanerFilters::Both {
            fields.push("larger_than_mb");
        }
        if fields.is_empty() {
            continue;
        }
        let why = match capability {
            cleaner::PerCleanerFilters::None => "this cleaner has no per-cleaner filters",
            cleaner::PerCleanerFilters::OlderThanDays => "only older_than_days applies",
            cleaner::PerCleanerFilters::Both => "no effect",
        };
        out.push(format!("[{key}] {}: {why}", fields.join(", ")));
    }
    out
}

fn warn_ineffective_per_cleaner_settings(
    home: &std::path::Path,
    config: &config::Config,
    plugins: &[cleaners::plugin::PluginCleaner],
) {
    let lines = ineffective_per_cleaner_settings(config, &filter_support(home, config, plugins));
    if lines.is_empty() {
        return;
    }
    eprintln!("[config] some [cleaner.*] settings have no effect:");
    for line in lines {
        eprintln!("  - {line}");
    }
}

/// Lists [[custom]] names that collide with a built-in target name. Pure so
/// the wording can be tested without capturing stderr.
fn colliding_custom_names(config: &config::Config) -> Vec<String> {
    let builtin = builtin_target_names();
    config
        .custom
        .iter()
        .filter(|ct| builtin.iter().any(|n| *n == ct.name))
        .map(|ct| ct.name.clone())
        .collect()
}

fn warn_custom_name_collisions(config: &config::Config) {
    let names = colliding_custom_names(config);
    if names.is_empty() {
        return;
    }
    eprintln!("[config] [[custom]] names collide with built-in targets:");
    for name in &names {
        eprintln!("  - [{name}] collides with built-in target; `clean {name}` runs the built-in");
    }
}

/// Wraps `run_clean_target` and exits with code 1 if `CleanResult.exit_code() != 0`.
fn run_and_exit<F>(
    label: &str,
    cleaner_fn: F,
    dry_run: bool,
    reporter: &dyn ProgressReporter,
    opts: &CleanOptions,
) -> anyhow::Result<CleanResult>
where
    F: FnOnce(bool, &dyn ProgressReporter, &CleanOptions) -> anyhow::Result<CleanResult>,
{
    let result = run_clean_target(label, cleaner_fn, dry_run, reporter, opts)?;
    if result.exit_code() != 0 {
        std::process::exit(1);
    }
    Ok(result)
}

/// Runs the `clean caches` batch and reports through the shared helpers
/// (PBI 73). The cleaners, the run's resolved opts, the reporter and
/// `dry_run` all arrive as arguments, so the arm owns no mode: the
/// TrashMode contract (the one mode resolution in `main`) holds here too,
/// and a test can inject stubs for every dependency.
fn run_caches_batch(
    cleaners: &[&dyn cleaner::Cleaner],
    opts: &CleanOptions,
    reporter: &dyn ProgressReporter,
    dry_run: bool,
) -> anyhow::Result<()> {
    // Bare batch: no post-clean notes (this entry point never printed them).
    let summary = batch::run_batch(
        cleaners,
        opts,
        reporter,
        batch::BatchOptions {
            dry_run,
            animated: false,
            with_notes: false,
        },
    );
    interactive::report_batch_failures(
        &mut std::io::stderr(),
        &summary,
        interactive::ReportShape::Named,
    )?;
    interactive::report_total_freed(&mut std::io::stdout(), summary.total_freed)?;
    Ok(())
}

fn build_reporter(cli: &Cli, config: &Config) -> Box<dyn ProgressReporter> {
    let (suppress, deep_suppress) = merge_suppress_flags(
        cli.suppress,
        cli.deep_suppress,
        config.suppress,
        config.deep_suppress,
    );
    build_reporter_from_flags(suppress, deep_suppress)
}

/// The one hint-flow entry point, shared by `scan` and the interactive arm:
/// collect, print, then offer (selection collection). `dry_run` is the
/// run's global `--dry-run` — the offer never prompts and never deletes
/// when it is set (PBI 80).
///
/// PBI-83: the offer is reduced to selection collection — the accepted
/// entries are executed through the same CleanByName seam the TUI uses
/// (`clean_by_name("hints", Some(display_name), ...)`), so the deletion and
/// the history guard follow the Cleaner-trait flow contract. Each seam call
/// writes its own history row (label = "hints", 1 cleaner = 1 name), so no
/// aggregate row is written here, and an all-skipped offer — every
/// attempted deletion failed with a skippable error — reports failure
/// through the exit code (PBI 70 contract). A quit timeout frees zero bytes
/// and records no skip, so it stays exit 0.
fn run_hint_flow(
    home: &Path,
    config: &Config,
    dry_run: bool,
    reporter: &dyn ProgressReporter,
    clean_opts: &CleanOptions,
) -> anyhow::Result<()> {
    let runner = SystemCommandRunner;
    let hints = hint::collect_hints(home, &runner);
    hint::print_hints(&hints);
    let selection = hint::offer_auto_clean(&hints, dry_run, home, &hint::StdinPrompt);
    let mut aggregate = cleaner::CleanResult::empty("hints");
    for entry in &selection {
        let result = clean_by_name(
            home,
            config,
            "hints",
            Some(entry.display_name),
            dry_run,
            reporter,
            clean_opts,
        )?;
        aggregate.bytes_freed += result.bytes_freed;
        aggregate.uses_trash |= result.uses_trash;
        aggregate.removal = aggregate.removal.merge(result.removal);
        aggregate.skipped.extend(result.skipped);
    }
    if aggregate.exit_code() == 1 {
        std::process::exit(1);
    }
    Ok(())
}

/// The `doctor` flow: diagnose Full Disk Access problems before scanning.
fn run_doctor_flow(home: &Path) {
    doctor::run(home);
}

/// The `auto` flow: unattended policy apply. The entry gate (no [policy]
/// section) stays here (PBI 74): it is not a selection input.
fn run_auto_flow(
    home: &Path,
    config: &Config,
    reporter: &dyn ProgressReporter,
    dry_run: bool,
    trash_mode: sasurahime::trash::TrashMode,
) -> anyhow::Result<()> {
    if !config.policy.present {
        eprintln!(
            "Error: no [policy] section in ~/.config/sasurahime/config.toml. Write a policy (e.g. older_than_days = 30) before running `auto`."
        );
        // This exit bypasses main's trailing scan_cache::flush; kept
        // verbatim — converting the exit to a Result is out of scope.
        std::process::exit(1);
    }
    let opts = cleaner::CleanOptions {
        all: true,
        include_manual: config.policy.include_manual,
        older_than_days: config.policy.older_than_days,
        larger_than_mb: config.policy.larger_than_mb,
        trash_mode,
        ..Default::default()
    };
    let cleaners_list = all_cleaners(home, config);
    // PBI 74: the run/skip classification is owned by
    // UnattendedPolicy::Auto. The wording stays at the call site: it
    // is specific to `auto`. Risky (destructive/irreversible) and
    // Manual (review-first) targets never run unattended, even with
    // include_manual: whole-dir removals must never happen without a
    // human.
    let selection = unattended::UnattendedPolicy::Auto.select(&cleaners_list, &opts);
    let advice = batch::SkipAdvice {
        never_unattended: Some("never runs unattended"),
        needs_opt_in: Some("set [policy] include_manual = true to include"),
        // Auto never classifies a target as scan-gated (it scans nothing);
        // the arm renders it truthfully if wiring ever changes.
        needs_explicit_selection: Some("needs an explicit selection"),
    };
    let skipped: Vec<String> = selection
        .skipped
        .iter()
        .map(|(i, reason)| batch::render_skip_line(cleaners_list[*i].name(), *reason, &advice))
        .collect();
    let summary = batch::run_selected_batch(
        &cleaners_list,
        &selection,
        &opts,
        reporter,
        batch::BatchOptions {
            dry_run,
            animated: false,
            with_notes: true,
        },
    );
    interactive::report_batch_failures(
        &mut std::io::stderr(),
        &summary,
        interactive::ReportShape::Named,
    )?;
    // The target-skip guidance stays at the call site: the wording is
    // specific to `auto`.
    if !skipped.is_empty() {
        eprintln!("Skipped {} target(s):", skipped.len());
        for s in &skipped {
            eprintln!("  - {s}");
        }
        eprintln!("Run `sasurahime clean <target>` explicitly for those.");
    }
    interactive::report_total_freed(&mut std::io::stdout(), summary.total_freed)?;
    Ok(())
}

/// The `scan` flow: table scan + hint flow, or the machine-readable `--json`
/// variant. The `--json` variant returns without the hint flow (machine
/// output only); the scan cache is flushed by main's single trailing flush,
/// which this early flow return passes through.
fn run_scan_flow(
    home: &Path,
    config: &Config,
    dry_run: bool,
    reporter: &dyn ProgressReporter,
    clean_opts: &CleanOptions,
    json: bool,
) -> anyhow::Result<()> {
    let cleaners = all_cleaners(home, config);
    if json {
        // Machine-readable output: no hints, no interactive prompt.
        scanner::run_scan_json(&cleaners, home);
        return Ok(());
    }
    scanner::run_scan(&cleaners, home);
    run_hint_flow(home, config, dry_run, reporter, clean_opts)
}

/// The `targets` listing flow.
fn run_targets_flow() {
    let mut targets: Vec<&(&str, &str)> = ALL_TARGETS.iter().collect();
    targets.sort_by_key(|(name, _)| *name);
    for (name, desc) in targets {
        println!("{:<12} {}", name, desc);
    }
    // Plugin-derived targets are marked so they can be told apart
    // from built-ins.
    for p in cleaners::plugin::PluginCleaner::discover_excluding(&builtin_target_names()) {
        println!("{:<12} (plugin)", p.name());
    }
}

/// The no-subcommand flow: the interactive TUI, or the `--yes` unattended
/// run over the Safe targets.
fn run_tui_flow(
    home: &Path,
    config: &Config,
    yes: bool,
    trash_mode: sasurahime::trash::TrashMode,
    dry_run: bool,
    reporter: &dyn ProgressReporter,
    clean_opts: &CleanOptions,
) -> anyhow::Result<()> {
    let cleaners = all_cleaners(home, config);
    // PBI-50: the TUI's sub-target branch cleans in-process through
    // this seam — the real CleanResult fixes the `Total freed`
    // under-count of the old self re-exec, and the TUI process's own
    // flags (trash mode, config path) now apply to the clean.
    if yes {
        interactive::run_auto(&cleaners, trash_mode)?;
    } else {
        interactive::run_interactive(
            &cleaners,
            &|name, sub, dry, rep| clean_by_name(home, config, name, sub, dry, rep, clean_opts),
            trash_mode,
        )?;
    }
    run_hint_flow(home, config, dry_run, reporter, clean_opts)
}

/// The `explore` flow: OmniDiskSweeper-style discovery and action.
// Explicit-argument shape (see run_clean_flow): the flow reads no shared
// scope, so the argument count is the price of that guarantee.
#[allow(clippy::too_many_arguments)]
fn run_explore_flow(
    home: &Path,
    config: &Config,
    dry_run: bool,
    top: usize,
    all: bool,
    dirs: Vec<PathBuf>,
    reporter: &dyn ProgressReporter,
    clean_opts: &CleanOptions,
) -> anyhow::Result<()> {
    let roots = if dirs.is_empty() {
        explorer::default_roots(home)
    } else {
        dirs
    };
    let top_n = if all { None } else { Some(top) };
    // PBI-50: managed-entry cleans run in-process through the seam
    // (the CLI reporter keeps the "Cleaning ... [OK] / Freed:" output
    // the old re-exec'd child printed) instead of spawning this
    // binary resolved through current_exe / PATH.
    explorer::run_explore(
        home,
        explorer::ExploreOptions {
            roots,
            top: top_n,
            dry_run,
        },
        reporter,
        &|name, sub, dry, rep| clean_by_name(home, config, name, sub, dry, rep, clean_opts),
    )
}

/// The `clean all` flow: explicit full clean under the UnattendedPolicy::All
/// classification. The wording stays at this call site: it is specific to
/// `clean all`.
// Explicit-argument shape (see run_clean_flow): the flow reads no shared
// scope, so the argument count is the price of that guarantee.
#[allow(clippy::too_many_arguments)]
fn run_all_flow(
    home: &Path,
    config: &Config,
    dry_run: bool,
    include_manual: bool,
    older_than: Option<u32>,
    larger_than: Option<u64>,
    trash_mode: sasurahime::trash::TrashMode,
    reporter: &dyn ProgressReporter,
) -> anyhow::Result<()> {
    // Explicit full clean: the user picked every target on
    // purpose. Safe targets run without --include-manual;
    // Moderate/Risky/Manual need it. No skip-confirm guard
    // here — skip policies stay at the call sites
    // (batch.rs): confirm_suppressed() must stay false so
    // a cleaner that gates on a prompt (colima's fallback
    // full delete, generic.rs) still asks before deleting;
    // moving the guard into run_batch would delete
    // without asking.
    let opts = cleaner::CleanOptions {
        all: true,
        include_manual,
        older_than_days: older_than,
        larger_than_mb: larger_than,
        trash_mode,
        ..Default::default()
    };
    let cleaners_list = all_cleaners(home, config);
    // PBI 74: the classification is owned by
    // UnattendedPolicy::All — the opt-in unlocks EVERY
    // non-Safe risk here (unlike auto, where Risky and
    // Manual stay locked), except quit-based cleaners,
    // which stay skipped even with --include-manual
    // (PBI 87). The wording stays at the call site: it
    // is specific to `clean all`.
    let selection = unattended::UnattendedPolicy::All.select(&cleaners_list, &opts);
    let advice = batch::SkipAdvice {
        // PBI 87: a quit-based cleaner is skipped even
        // with --include-manual; the wording matches
        // the auto arm's NeverUnattended line.
        never_unattended: Some("never runs unattended"),
        needs_opt_in: Some("needs --include-manual"),
        // All is registry-driven and never classifies
        // a target as explicit-selection-only; the
        // arm renders it truthfully if wiring ever
        // changes.
        needs_explicit_selection: Some("needs an explicit selection"),
    };
    // The stream choice is the caller's (PBI 74): this arm prints its
    // per-target skip lines on stdout, before the batch.
    for (i, reason) in &selection.skipped {
        println!(
            "Skipped {}",
            batch::render_skip_line(cleaners_list[*i].name(), *reason, &advice)
        );
    }
    let summary = batch::run_selected_batch(
        &cleaners_list,
        &selection,
        &opts,
        reporter,
        batch::BatchOptions {
            dry_run,
            animated: false,
            with_notes: true,
        },
    );
    interactive::report_batch_failures(
        &mut std::io::stderr(),
        &summary,
        interactive::ReportShape::Named,
    )?;
    if !selection.skipped.is_empty() {
        eprintln!(
            "Skipped {} target(s) that need --include-manual.",
            selection.skipped.len()
        );
    }
    interactive::report_total_freed(&mut std::io::stdout(), summary.total_freed)?;
    Ok(())
}

/// The `clean <target>` flow: the special targets' custom dispatch plus the
/// standard targets' macro-generated dispatch (one line through
/// `run_and_exit` + `dispatch_clean`). Every dependency arrives as an
/// explicit argument — a flow must not read `main`'s shared scope. Opts
/// passing follows one shape: arms that interpret their own flags build
/// `CleanOptions` locally (LibraryLogs's `--all` rebind), the Trash arm's
/// `CleanOptions::default()` is the documented Report-only exception
/// (sasurahime never empties the Trash itself), and every other arm passes
/// the resolved `clean_opts` through. The remaining `std::process::exit`
/// calls (apfs-snapshot flag errors, hints failure, external-arm guards)
/// bypass main's trailing scan_cache::flush; they are kept verbatim —
/// converting exits to `Result`s is out of scope.
// The argument count is the price of the explicit-argument guarantee above,
// not a design smell to bundle away.
#[allow(clippy::too_many_arguments)]
fn run_clean_flow(
    home: &Path,
    config: &Config,
    target: CleanTarget,
    yes: bool,
    global_dry_run: bool,
    older_than: Option<u32>,
    larger_than: Option<u64>,
    trash_mode: sasurahime::trash::TrashMode,
    reporter: &dyn ProgressReporter,
    clean_opts: &CleanOptions,
) -> anyhow::Result<()> {
    if target.is_special() {
        // --- Special targets (custom dispatch logic) ---
        match target {
            CleanTarget::Caches { dry_run } => {
                // The batch is the @group caches rows of the macro
                // table: membership lives in the table, not here
                // (PBI-82 Phase 2). The run's resolved opts flow
                // down as an argument (the one mode resolution), and
                // the bare batch keeps no post-clean notes (this
                // entry point never printed them).
                let caches = caches_group_cleaners(home, config);
                let batch_cleaners: Vec<&dyn cleaner::Cleaner> =
                    caches.iter().map(|c| c.as_ref()).collect();
                run_caches_batch(&batch_cleaners, clean_opts, reporter, dry_run)?;
            }
            CleanTarget::Logs { dry_run, keep_days } => {
                run_and_exit(
                    "logs",
                    |dry, rep, opts| {
                        log_cleaner_from_config(home, config, keep_days).clean(dry, rep, opts)
                    },
                    dry_run,
                    reporter,
                    clean_opts,
                )?;
            }
            CleanTarget::Xcode { dry_run, sub } => {
                // The --yes note stays at the call site: it is
                // specific to the CLI arm's flags (the seam never
                // prints it). is_xcode_running is a process check
                // (pgrep -x Xcode), so the arm checks it on a bare
                // cleaner built exactly like the one
                // run_xcode_clean builds.
                if yes
                    && cleaners::xcode::XcodeCleaner::new(home, Box::new(SystemCommandRunner))
                        .is_xcode_running()
                {
                    eprintln!("Note: Xcode is running. Proceeding with --yes anyway.");
                }
                run_xcode_clean(home, sub.as_deref(), dry_run, reporter, clean_opts)?;
            }
            CleanTarget::Trash { dry_run } => {
                let cleaner =
                    cleaners::generic::PathCleaner::trash(home, Box::new(SystemCommandRunner));
                // Report-only in both modes: sasurahime never empties
                // the Trash itself.
                let _ = dry_run;
                let result = cleaner.clean(true, reporter, &CleanOptions::default())?;
                println!("Trash holds: {}", format::format_bytes(result.bytes_freed));
                eprintln!(
                    "Warning: sasurahime cannot safely empty ~/.Trash. Open it in Finder (or run `open ~/.Trash`) and empty it there."
                );
            }
            CleanTarget::Ollama { dry_run } => {
                // Pure-construct arm: delegate to the shared seam so the
                // factory lives in the registry table only. History is
                // written once inside run_clean_target; the Hints-style exit
                // check keeps the single-target exit contract.
                let result =
                    clean_by_name(home, config, "ollama", None, dry_run, reporter, clean_opts)?;
                if result.exit_code() != 0 {
                    std::process::exit(1);
                }
            }
            CleanTarget::LibraryLogs { dry_run, all } => {
                let cleaner = cleaners::library_logs::LibraryLogsCleaner::new(
                    home,
                    Box::new(SystemCommandRunner),
                );
                let opts = sasurahime::cleaner::CleanOptions {
                    all,
                    trash_mode,
                    ..Default::default()
                };
                run_and_exit(
                    "library-logs",
                    move |dry, rep, opts| cleaner.clean(dry, rep, opts),
                    dry_run,
                    reporter,
                    &opts,
                )?;
            }
            CleanTarget::DeviceSupport { dry_run, keep } => {
                let cleaner = cleaners::device_support::DeviceSupportCleaner::new(
                    home,
                    keep,
                    Box::new(SystemCommandRunner),
                );
                run_and_exit(
                    "device-support",
                    move |dry, rep, opts| cleaner.clean(dry, rep, opts),
                    dry_run,
                    reporter,
                    clean_opts,
                )?;
            }
            CleanTarget::IosBackup { dry_run } => {
                // Pure-construct arm: same shared-seam delegation as Ollama.
                let result = clean_by_name(
                    home,
                    config,
                    "ios-backup",
                    None,
                    dry_run,
                    reporter,
                    clean_opts,
                )?;
                if result.exit_code() != 0 {
                    std::process::exit(1);
                }
            }
            CleanTarget::ApfsSnapshot {
                dry_run,
                all,
                thin,
                urgency,
            } => {
                // Flags -> SnapshotMode in one place: --all and --thin
                // are mutually exclusive and --urgency only applies to
                // --thin, so conflicts and dangling flags fail loudly
                // (exit 1) instead of being silently dropped.
                let mode = if all && thin.is_some() {
                    eprintln!("Error: --all and --thin are mutually exclusive; pick one.");
                    std::process::exit(1);
                } else if let Some(spec) = thin {
                    let Some(bytes) = cleaners::apfs_snapshot::parse_size_decimal(&spec) else {
                        eprintln!("Error: cannot parse size: {spec} (expected e.g. 10GB)");
                        std::process::exit(1);
                    };
                    cleaners::apfs_snapshot::SnapshotMode::Thin {
                        target_bytes: bytes,
                        urgency: urgency.unwrap_or(2),
                    }
                } else if urgency.is_some() {
                    eprintln!("Error: --urgency requires --thin.");
                    std::process::exit(1);
                } else {
                    cleaners::apfs_snapshot::SnapshotMode::Delete { all }
                };
                let cleaner = cleaners::apfs_snapshot::ApfsSnapshotCleaner::new(Box::new(
                    SystemCommandRunner,
                ))
                .with_mode(mode);
                run_and_exit(
                    "apfs-snapshot",
                    move |dry, rep, opts| cleaner.clean(dry, rep, opts),
                    dry_run,
                    reporter,
                    clean_opts,
                )?;
            }
            CleanTarget::VmSwap { dry_run } => {
                // No-op by design: swap files are re-initialized on
                // reboot, nothing can be deleted from a running system.
                println!(
                    "vm-swap is a no-op: swap files in /private/var/vm are re-initialized on reboot. Nothing was deleted."
                );
                // Pure-construct arm otherwise: delegate to the shared seam.
                let result = clean_by_name(
                    home,
                    config,
                    "vm-swap",
                    None,
                    dry_run,
                    reporter,
                    clean_opts,
                )?;
                if result.exit_code() != 0 {
                    std::process::exit(1);
                };
            }
            CleanTarget::All {
                dry_run,
                include_manual,
            } => {
                run_all_flow(
                    home,
                    config,
                    dry_run,
                    include_manual,
                    older_than,
                    larger_than,
                    trash_mode,
                    reporter,
                )?;
            }
            CleanTarget::ProjectArtifacts { dry_run } => {
                let roots = project_artifact_roots(home, config);
                let cleaner = cleaners::project_artifacts::ProjectArtifactsCleaner::new(roots)
                    .with_max_depth(config.project_artifacts.max_depth)
                    .with_recency_days(config.project_artifacts.recency_days);
                run_and_exit(
                    "project-artifacts",
                    move |dry, rep, opts| cleaner.clean(dry, rep, opts),
                    dry_run,
                    reporter,
                    clean_opts,
                )?;
            }
            CleanTarget::Hints { dry_run, sub } => {
                // PBI-83: the hints target is an explicit selection —
                // the cleaner carries no prompt (interactive_gated()
                // is false, the prompt is the scan tip's offer). The
                // shared runner validates the --sub names and runs
                // the quit → ledger → relaunch flow through
                // run_clean_target, so dry_run and the history guard
                // follow the Cleaner-trait flow contract. The arm
                // calls it directly (like the Xcode arm): the runner
                // already wraps run_clean_target, so a run_and_exit
                // wrap would write the history row twice.
                let result = run_hints_clean(home, sub.as_deref(), dry_run, reporter, clean_opts)?;
                if result.exit_code() != 0 {
                    std::process::exit(1);
                }
            }
            CleanTarget::External(args) => {
                let Some(name) = args.first().cloned() else {
                    eprintln!("Error: missing target name.");
                    std::process::exit(1);
                };
                // `--help`/`-h` after the target name is captured
                // verbatim into the external_subcommand's raw args,
                // so clap never intercepts it. Running the plugin's
                // clean for help output would be destructive:
                // short-circuit with an advisory naming the plugin
                // and exit 0, like clap does for its own subcommands.
                if args.iter().any(|a| a == "--help" || a == "-h") {
                    println!(
                        "'{name}' is an external plugin target. Run `sasurahime-{name} --help` for the plugin's own usage."
                    );
                    std::process::exit(0);
                }
                // Honor the global --dry-run (declared `global = true`
                // on Cli) in addition to the local position carried by
                // the raw external args. The External arm re-parses
                // those args by hand, so clap's global-value flow-down
                // never reaches it: without the OR, `--dry-run clean
                // <plugin>` ran the plugin's real clean. One resolution
                // serves both the custom and the plugin path below.
                let dry_run = global_dry_run || args.iter().any(|a| a == "--dry-run");
                // PBI-39: a [[custom]] config name resolves before the
                // plugin lookup, so a user-defined target is reachable
                // via `clean <name>` instead of falling into this
                // catch-all. Built-in names never reach this arm: clap
                // parses them into their own CleanTarget variants, so
                // their priority is unchanged.
                if let Some(ct) = config.custom.iter().find(|c| c.name == name) {
                    let path = config::Config::expand_tilde(&ct.path, home);
                    // Refuse an unsafe target before any deletion
                    // attempt: the cleaner-level check only skips
                    // (exit 0), an explicit `clean <name>` must fail
                    // loudly and leave the path alone.
                    if !safety::is_safe_delete_target(&path) {
                        eprintln!(
                            "Error: refusing to clean '{name}': {} is not safe to delete.",
                            path.display()
                        );
                        std::process::exit(1);
                    }
                    let cleaner = cleaners::custom::CustomPathCleaner::new(ct.name.clone(), path);
                    run_and_exit(
                        cleaner.name(),
                        move |dry, rep, opts| cleaner.clean(dry, rep, opts),
                        dry_run,
                        reporter,
                        clean_opts,
                    )?;
                } else {
                    let Some(plugin) = cleaners::plugin::PluginCleaner::discover_excluding(&[])
                        .into_iter()
                        .find(|p| p.name() == name)
                    else {
                        eprintln!("Error: no plugin named '{name}' on PATH.");
                        std::process::exit(1);
                    };
                    run_and_exit(
                        plugin.name(),
                        move |dry, rep, opts| plugin.clean(dry, rep, opts),
                        dry_run,
                        reporter,
                        clean_opts,
                    )?;
                }
            }
            // Exhaustive by construction: every standard variant is listed so
            // that adding a CleanTarget variant (special or standard) breaks
            // the build instead of falling through at runtime. Keep this list
            // in sync with the standard rows of the define_cleaners! table
            // (src/registry.rs); the special arms above cover the rest.
            CleanTarget::Act { .. }
            | CleanTarget::Uv { .. }
            | CleanTarget::PythonToolchain { .. }
            | CleanTarget::Brew { .. }
            | CleanTarget::Mise { .. }
            | CleanTarget::Browsers { .. }
            | CleanTarget::Bun { .. }
            | CleanTarget::Go { .. }
            | CleanTarget::Pip { .. }
            | CleanTarget::NodeGyp { .. }
            | CleanTarget::Npm { .. }
            | CleanTarget::Yarn { .. }
            | CleanTarget::Pnpm { .. }
            | CleanTarget::Cargo { .. }
            | CleanTarget::Docker { .. }
            | CleanTarget::Orbstack { .. }
            | CleanTarget::CocoaPods { .. }
            | CleanTarget::Colima { .. }
            | CleanTarget::SwiftPM { .. }
            | CleanTarget::Conda { .. }
            | CleanTarget::Poetry { .. }
            | CleanTarget::Pipx { .. }
            | CleanTarget::Deno { .. }
            | CleanTarget::Dotnet { .. }
            | CleanTarget::Gem { .. }
            | CleanTarget::Bundle { .. }
            | CleanTarget::Rustup { .. }
            | CleanTarget::Simulator { .. }
            | CleanTarget::Gradle { .. }
            | CleanTarget::Huggingface { .. }
            | CleanTarget::PreCommit { .. }
            | CleanTarget::JetBrains { .. }
            | CleanTarget::Downloads { .. }
            | CleanTarget::VscodeExtensions { .. }
            | CleanTarget::Maven { .. }
            | CleanTarget::Terraform { .. }
            | CleanTarget::Flutter { .. }
            | CleanTarget::Volta { .. }
            | CleanTarget::Sbt { .. }
            | CleanTarget::TreeSitter { .. }
            | CleanTarget::Sccache { .. }
            | CleanTarget::OrphanContainers { .. }
            | CleanTarget::LibraryCaches { .. }
            | CleanTarget::AppSupport { .. }
            | CleanTarget::AiAgents { .. }
            | CleanTarget::ZedAgents { .. }
            | CleanTarget::Lmstudio { .. }
            | CleanTarget::Aerials { .. }
            | CleanTarget::ClaudeVm { .. }
            | CleanTarget::CodeWebstorage { .. }
            | CleanTarget::OnnxModels { .. }
            | CleanTarget::VarfoldersClone { .. }
            | CleanTarget::Retention { .. } => {
                unreachable!("non-special target reached special dispatch")
            }
        }
    } else {
        // --- Standard targets: dispatch through macro-generated handler ---
        run_and_exit(
            target.command_name(),
            |dry, rep, opts| dispatch_clean(home, config, &target, dry, rep, opts),
            target.dry_run(),
            reporter,
            clean_opts,
        )?;
    }
    Ok(())
}

/// Web UI deprecation notice (PBI 2026-12-05-15, phase 1): printed to
/// STDERR at `web` startup. STDOUT stays untouched so `--json` output and
/// pipes keep working. Task 2 wires the single `eprintln!` at the
/// `run_web_flow` entry (and removes the `allow(dead_code)` below); the
/// wording is pinned by unit test below.
pub(crate) const WEB_DEPRECATION_WARNING: &str = "warning: `sasurahime web` is deprecated and will be removed in a future release (将来のリリースで削除予定です). 代替手段として Tauri GUI アプリまたは CLI (`sasurahime scan` / `sasurahime clean`) をご利用ください.";

/// The `web` flow: builds the loopback server state and blocks in `serve`
/// until SIGINT. The clean seam mirrors `run_clean_flow`'s dispatch through
/// the `clean_by_name` free function, so the TrashMode resolution and the
/// history guard follow the same contracts as the CLI arms.
#[allow(clippy::too_many_arguments)]
fn run_web_flow(
    home: &Path,
    config: &Config,
    config_path: PathBuf,
    trash_mode: sasurahime::trash::TrashMode,
    port: u16,
    open_browser: bool,
    frozen: bool,
    dev_dir: Option<PathBuf>,
) -> anyhow::Result<()> {
    eprintln!("{WEB_DEPRECATION_WARNING}");
    let home_owned = home.to_path_buf();
    let config_owned = config.clone();
    let home_for_list = home_owned.clone();
    let config_for_list = config_owned.clone();
    let home_for_clean = home_owned.clone();
    let config_for_clean = config_owned.clone();
    let home_for_opts = home_owned.clone();
    let config_for_opts = config_owned.clone();
    let config_path_for_list = config_path.clone();
    let config_path_for_clean = config_path.clone();
    let config_path_for_opts = config_path.clone();
    let clean_opts = CleanOptions {
        trash_mode,
        ..Default::default()
    };
    let clean_opts_for_clean = clean_opts.clone();
    let clean_opts_for_opts = clean_opts;
    // WHY reload per call: PUT /api/config writes the file mid-process, so
    // startup captures would silently ignore GUI edits. Falls back to the
    // startup copy when the file is missing or unparsable. TrashMode follows
    // the same PBI-71 rule as main (web has no --permanent flag).
    let target_list: Vec<(String, String)> = ALL_TARGETS
        .iter()
        .filter(|(name, _)| sasurahime::web::is_web_job_supported_target(name))
        .map(|(name, desc)| ((*name).to_string(), (*desc).to_string()))
        .collect();
    let deps = sasurahime::web::WebDeps {
        home: home_owned,
        config: config_owned,
        trash_mode,
        frozen,
        dev_dir,
        port,
        open_browser,
        target_count: target_list.len(),
        list_cleaners: Arc::new(move || {
            let cfg = config::Config::load_from_path(&config_path_for_list)
                .unwrap_or_else(|_| config_for_list.clone());
            all_cleaners(&home_for_list, &cfg)
        }),
        clean_by_name: Arc::new(move |name, sub, dry, rep| {
            let cfg = config::Config::load_from_path(&config_path_for_clean)
                .unwrap_or_else(|_| config_for_clean.clone());
            let mode = if cfg.trash_mode {
                sasurahime::trash::TrashMode::Trash
            } else {
                sasurahime::trash::TrashMode::Permanent
            };
            let opts = CleanOptions {
                trash_mode: mode,
                ..clean_opts_for_clean.clone()
            };
            clean_by_name(&home_for_clean, &cfg, name, sub, dry, rep, &opts)
        }),
        clean_with_options: Some(Arc::new(move |name, params, dry, rep| {
            let cfg = config::Config::load_from_path(&config_path_for_opts)
                .unwrap_or_else(|_| config_for_opts.clone());
            let mode = if cfg.trash_mode {
                sasurahime::trash::TrashMode::Trash
            } else {
                sasurahime::trash::TrashMode::Permanent
            };
            let opts = CleanOptions {
                trash_mode: mode,
                selected_items: params.selected_items.clone(),
                approved_confirmations: params.approved_confirmations.clone(),
                ..clean_opts_for_opts.clone()
            };
            clean_by_name_with_thin(
                &home_for_opts,
                &cfg,
                name,
                params.sub.as_deref(),
                params.apfs_thin,
                dry,
                rep,
                &opts,
            )
        })),
        target_list,
        hint_runner: Arc::new(sasurahime::command::SystemCommandRunner),
        explore_runner: Arc::new(sasurahime::command::SystemCommandRunner),
        config_path,
    };
    let token = sasurahime::web::auth::generate_token();
    let state = Arc::new(sasurahime::web::AppState {
        deps,
        token: token.clone(),
        resume_secret: sasurahime::web::auth::generate_resume_secret(),
        stop: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        exchange: Mutex::new(sasurahime::web::auth::ExchangeStore::new(token)),
        snapshot: Mutex::new(sasurahime::web::ScanSnapshot {
            targets_json: "[]".to_string(),
            advisories_json: "[]".to_string(),
            notes_json: "[]".to_string(),
            hints_apps_json: "[]".to_string(),
            total_reclaimable_bytes: 0,
            computed_at_secs: 0,
            stale: true,
        }),
        jobs: Mutex::new(sasurahime::web::jobs::JobRegistry::default()),
        scan_progress: Mutex::new(sasurahime::web::jobs::ScanStreamState::default()),
        explore: Mutex::new(sasurahime::web::jobs::ExploreStreamState::default()),
        batches: Mutex::new(sasurahime::web::jobs::BatchRegistry::default()),
        config_lock: Mutex::new(()),
    });
    sasurahime::web::server::serve(state)
}

/// The `stats` (alias `history`) flow.
fn run_stats_flow(home: &Path, last: usize) {
    let history_dir = history::default_history_dir(home);
    let entries = history::load_history(&history_dir.join("history.json"));
    if entries.is_empty() {
        println!("No history yet. Run 'sasurahime clean' to get started.");
    } else {
        let summary = history::compute_stats(&entries);
        if last > 0 && last < entries.len() {
            println!("{}", history::format_stats_last(&summary, last));
        } else {
            println!("{}", history::format_stats(&summary));
        }
    }
}

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn"))
        .format_timestamp(None)
        .init();

    let cli = Cli::parse();
    log::info!("sasurahime v{} starting", env!("CARGO_PKG_VERSION"));
    eprintln!("sasurahime v{}", env!("CARGO_PKG_VERSION"));
    let home = home();

    let config = match &cli.config {
        Some(path) => config::Config::load_from_path(path),
        None => {
            let config_dir = home.join(".config/sasurahime");
            config::Config::load(&config_dir)
        }
    };
    let config = match config {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Error loading config: {e}");
            std::process::exit(1);
        }
    };
    let config_path = match &cli.config {
        Some(path) => path.clone(),
        None => home.join(".config/sasurahime/config.toml"),
    };
    if !config.per_cleaner.is_empty() {
        warn_ineffective_per_cleaner_settings(
            &home,
            &config,
            &cleaners::plugin::PluginCleaner::discover_excluding(&builtin_target_names()),
        );
    }
    warn_custom_name_collisions(&config);

    let reporter = build_reporter(&cli, &config);

    // Set global context flags before any subcommand runs.
    sasurahime::context::set_verbose(cli.verbose);

    // The one mode resolution (PBI 71): --permanent or config.trash_mode =
    // false pins permanent deletion, everything else moves to the Trash.
    // The AND expression and its evaluation order are unchanged; the
    // resolved value flows down as an argument from here on, and nothing
    // re-reads a process-global mode.
    let trash_mode = if !cli.permanent && config.trash_mode {
        sasurahime::trash::TrashMode::Trash
    } else {
        sasurahime::trash::TrashMode::Permanent
    };
    let clean_opts = CleanOptions {
        trash_mode,
        ..Default::default()
    };

    if cli.no_unicode {
        format::set_use_unicode(false);
    }

    // Persistent scan cache: enabled unless --no-cache. Loaded once per
    // process and saved back by the one flush at the end of main (which
    // every flow's exit path funnels through); deletion paths never consult
    // it.
    let scan_cache_path = history::default_history_dir(&home).join(scan_cache::CACHE_FILE_NAME);
    if !cli.no_cache {
        scan_cache::init(&scan_cache_path);
    }

    match cli.command {
        Some(Commands::Doctor) => run_doctor_flow(&home),
        Some(Commands::Auto { dry_run }) => {
            run_auto_flow(&home, &config, reporter.as_ref(), dry_run, trash_mode)?;
        }
        Some(Commands::Scan { json }) => {
            run_scan_flow(
                &home,
                &config,
                cli.dry_run,
                reporter.as_ref(),
                &clean_opts,
                json,
            )?;
        }
        Some(Commands::Targets) => run_targets_flow(),
        None => {
            run_tui_flow(
                &home,
                &config,
                cli.yes,
                trash_mode,
                cli.dry_run,
                reporter.as_ref(),
                &clean_opts,
            )?;
        }
        Some(Commands::Explore { top, all, dirs }) => {
            run_explore_flow(
                &home,
                &config,
                cli.dry_run,
                top,
                all,
                dirs,
                reporter.as_ref(),
                &clean_opts,
            )?;
        }
        Some(Commands::Clean { target }) => {
            run_clean_flow(
                &home,
                &config,
                target,
                cli.yes,
                cli.dry_run,
                cli.older_than,
                cli.larger_than,
                trash_mode,
                reporter.as_ref(),
                &clean_opts,
            )?;
        }
        Some(Commands::Stats { last }) => run_stats_flow(&home, last),
        Some(Commands::Web {
            port,
            no_open,
            frozen,
            dev_dir,
        }) => {
            run_web_flow(
                &home,
                &config,
                config_path,
                trash_mode,
                port,
                !no_open,
                frozen,
                dev_dir,
            )?;
        }
    }

    // The one scan_cache::flush call site: every flow's return funnels
    // through here, so no flow needs its own. The --json scan returns early
    // from its flow without running the hint flow, and it is covered by this
    // flush too: warm the cache here, or scripts that only ever run --json
    // would never save detect results.
    if !cli.no_cache {
        scan_cache::flush(&scan_cache_path);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sasurahime::cleaner::CleanCancelled;
    use sasurahime::registry::xcode_subcategory;

    /// Serializes every HOME swap in this test binary. One lock for all of
    /// them: with separate locks the save/restore pairs interleave, and a
    /// history row lands under whatever HOME another test left behind.
    static HOME_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// sasurahime::test_helpers is lib-test-only, hence the local guard.
    struct HomeGuard {
        previous: Option<std::ffi::OsString>,
        /// Released after `drop` has restored HOME.
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl HomeGuard {
        fn set(home: impl AsRef<std::ffi::OsStr>) -> Self {
            let lock = HOME_LOCK.lock().unwrap_or_else(|p| p.into_inner());
            let previous = std::env::var_os("HOME");
            std::env::set_var("HOME", home);
            Self {
                previous,
                _lock: lock,
            }
        }
    }

    impl Drop for HomeGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var("HOME", value),
                None => std::env::remove_var("HOME"),
            }
        }
    }

    #[test]
    fn home_filters_an_empty_home_var() {
        // HOME="" must be filtered exactly like the tripwire's empty filter:
        // fall back to dirs::home_dir(), never a CWD-relative empty path
        // (cache and history would silently land in the process CWD).
        let _home = HomeGuard::set("");
        // Read while HOME is empty: dirs::home_dir() honours a non-empty HOME,
        // so only now does it name the passwd fallback.
        let expected = dirs::home_dir().expect("test host must have a home dir");
        let got = home();
        assert_eq!(
            got, expected,
            "an empty HOME must fall back to dirs::home_dir(), got {:?}",
            got
        );
    }

    #[test]
    fn run_clean_target_cancelled_returns_ok_zero() {
        let reporter = sasurahime::progress::VerboseProgress::new();
        let result = run_clean_target(
            "cancelled-test",
            |_dry_run, _reporter, _opts| Err(anyhow::Error::from(CleanCancelled)),
            false,
            &reporter,
            &CleanOptions::default(),
        );
        assert!(result.is_ok(), "CleanCancelled should be converted to Ok");
        let clean_result = result.unwrap();
        assert_eq!(clean_result.bytes_freed, 0);
        assert!(clean_result.skipped.is_empty());
    }

    #[test]
    fn clean_all_arm_leaves_the_confirm_prompts_live() {
        // The skip-confirm guard stays at the call sites (batch.rs doc:
        // skip policies stay at the call sites): the All arm must never
        // install it, so confirm_suppressed() stays false and a cleaner
        // that gates on a prompt (colima's fallback full delete,
        // generic.rs) still asks before deleting. Hoisting the guard into
        // run_batch would make `clean all --include-manual` delete without
        // confirmation — the colima no-unconfirmed-delete safety regression.
        let src = include_str!("main.rs");
        // The All ARM (not the macro-generated dispatch helpers): the only
        // "CleanTarget::All {" head that carries `include_manual`, and the
        // first such occurrence in the file.
        let start = src
            .match_indices("CleanTarget::All {")
            .find(|(i, _)| src[*i..src.len().min(i + 160)].contains("include_manual"))
            .map(|(i, _)| i)
            .expect("the All arm must be present");
        let end = src[start..]
            .find("CleanTarget::ProjectArtifacts")
            .map(|i| start + i)
            .unwrap_or(src.len());
        let arm = &src[start..end];
        assert!(
            !arm.contains("SkipConfirmGuard::new()")
                && !arm.contains("set_confirm_suppressed(true)"),
            "the All arm must not suppress the confirm prompts: confirm_suppressed() must stay false so colima's fallback prompt still fires"
        );
        assert!(
            !sasurahime::prompt::confirm_suppressed(),
            "outside any guard the confirm prompts must be live"
        );
    }

    #[test]
    fn run_clean_target_skipped_entries_do_not_panic() {
        let tmp = tempfile::TempDir::new().unwrap();
        let _home = HomeGuard::set(tmp.path());
        let reporter = sasurahime::progress::VerboseProgress::new();
        let result = run_clean_target(
            "skipped-test",
            |_dry_run, _reporter, _opts| {
                Ok(CleanResult {
                    name: "mock-cleaner",
                    bytes_freed: 100,
                    uses_trash: false,
                    removal: sasurahime::cleaner::Removal::Something,
                    skipped: vec![sasurahime::cleaner::SkippedEntry {
                        path: std::path::PathBuf::from("/tmp/skipped-file"),
                        reason: sasurahime::cleaner::SkipCause::Reason(
                            "Permission denied".to_string(),
                        ),
                    }],
                })
            },
            false,
            &reporter,
            &CleanOptions::default(),
        );
        assert!(result.is_ok());
        let clean_result = result.unwrap();
        assert_eq!(clean_result.bytes_freed, 100);
        assert_eq!(clean_result.skipped.len(), 1);
    }

    #[test]
    fn special_arm_labels_match_the_cleaner_names() {
        // Correspondence pin: every special arm passes a history-label
        // literal to run_and_exit; the corresponding Cleaner::name() must
        // equal it, or `clean <target>` and the batch paths would write
        // history rows under two different names. Rename the cleaner side
        // only and this pin fails (each literal below mirrors the matching
        // special arm's run_and_exit argument).
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path();
        let cfg = config::Config::default();
        let pairs: Vec<(&str, Box<dyn cleaner::Cleaner>)> = vec![
            ("logs", Box::new(log_cleaner_from_config(home, &cfg, None))),
            (
                "xcode",
                Box::new(cleaners::xcode::XcodeCleaner::new(
                    home,
                    Box::new(SystemCommandRunner),
                )),
            ),
            (
                "ollama",
                Box::new(cleaners::ollama::OllamaCleaner::new(
                    home,
                    Box::new(SystemCommandRunner),
                )),
            ),
            (
                "library-logs",
                Box::new(cleaners::library_logs::LibraryLogsCleaner::new(
                    home,
                    Box::new(SystemCommandRunner),
                )),
            ),
            (
                "device-support",
                Box::new(cleaners::device_support::DeviceSupportCleaner::new(
                    home,
                    2,
                    Box::new(SystemCommandRunner),
                )),
            ),
            (
                "ios-backup",
                Box::new(cleaners::ios_backup::IosCleaner::new(
                    home,
                    Box::new(SystemCommandRunner),
                )),
            ),
            (
                "apfs-snapshot",
                Box::new(
                    cleaners::apfs_snapshot::ApfsSnapshotCleaner::new(Box::new(
                        SystemCommandRunner,
                    ))
                    .with_mode(cleaners::apfs_snapshot::SnapshotMode::Delete { all: false }),
                ),
            ),
            (
                "vm-swap",
                Box::new(cleaners::vm_swap::VmSwapCleaner::new(
                    std::path::PathBuf::from("/private/var/vm"),
                    Box::new(SystemCommandRunner),
                )),
            ),
            (
                "project-artifacts",
                Box::new(cleaners::project_artifacts::ProjectArtifactsCleaner::new(
                    Vec::new(),
                )),
            ),
            (
                "hints",
                Box::new(hint::KnownAppHintsCleaner::new(
                    home,
                    Box::new(SystemCommandRunner),
                )),
            ),
        ];
        for (label, cleaner) in pairs {
            assert_eq!(
                cleaner.name(),
                label,
                "history label {label} must match the cleaner's own name(): the history rows would silently fork"
            );
        }
    }

    #[test]
    fn freed_message_reports_trash_only_when_the_cleaner_used_it() {
        use sasurahime::format::format_bytes;
        let bytes = 2048;
        let shown = format_bytes(bytes);
        assert_eq!(freed_message(0, false, true), "Freed: 0 B");
        assert_eq!(freed_message(0, true, true), "Freed: 0 B");
        assert_eq!(
            freed_message(bytes, true, true),
            format!("Logical freed: {shown} / Physical freed: 0 B (in Trash)")
        );
        assert_eq!(freed_message(bytes, false, true), format!("Freed: {shown}"));
        assert_eq!(freed_message(bytes, true, false), format!("Freed: {shown}"));
        assert_eq!(
            freed_message(bytes, false, false),
            format!("Freed: {shown}")
        );
    }

    fn pcc(older: Option<u32>, larger: Option<u64>) -> config::PerCleanerConfig {
        config::PerCleanerConfig {
            older_than_days: older,
            larger_than_mb: larger,
        }
    }

    fn support(
        names: &[(&str, cleaner::PerCleanerFilters)],
    ) -> Vec<(String, cleaner::PerCleanerFilters)> {
        names.iter().map(|(n, s)| (n.to_string(), *s)).collect()
    }

    fn cfg_with(entries: &[(&str, config::PerCleanerConfig)]) -> config::Config {
        let mut per_cleaner = std::collections::HashMap::new();
        for (k, v) in entries {
            per_cleaner.insert(k.to_string(), v.clone());
        }
        config::Config {
            per_cleaner,
            ..config::Config::default()
        }
    }

    #[test]
    fn ineffective_settings_empty_when_no_per_cleaner_config() {
        let s = support(&[("docker", cleaner::PerCleanerFilters::None)]);
        assert!(ineffective_per_cleaner_settings(&config::Config::default(), &s).is_empty());
    }

    #[test]
    fn ineffective_settings_names_the_ignored_fields_of_a_command_cleaner() {
        let cfg = cfg_with(&[("docker", pcc(Some(30), Some(10)))]);
        let s = support(&[("docker", cleaner::PerCleanerFilters::None)]);
        assert_eq!(
            ineffective_per_cleaner_settings(&cfg, &s),
            vec![
                "[docker] older_than_days, larger_than_mb: this cleaner has no per-cleaner filters"
            ]
        );
    }

    #[test]
    fn ineffective_settings_accepted_filters_are_silent() {
        let cfg = cfg_with(&[("act", pcc(Some(30), Some(10)))]);
        let s = support(&[("act", cleaner::PerCleanerFilters::Both)]);
        assert!(ineffective_per_cleaner_settings(&cfg, &s).is_empty());
    }

    #[test]
    fn ineffective_settings_logs_reject_larger_than_only() {
        let s = support(&[("logs", cleaner::PerCleanerFilters::OlderThanDays)]);
        let ok = cfg_with(&[("logs", pcc(Some(14), None))]);
        assert!(ineffective_per_cleaner_settings(&ok, &s).is_empty());
        let bad = cfg_with(&[("logs", pcc(Some(14), Some(10)))]);
        assert_eq!(
            ineffective_per_cleaner_settings(&bad, &s),
            vec!["[logs] larger_than_mb: only older_than_days applies"]
        );
    }

    #[test]
    fn ineffective_settings_reports_unknown_cleaner_names() {
        let cfg = cfg_with(&[("no-such", pcc(None, Some(10)))]);
        let s = support(&[("docker", cleaner::PerCleanerFilters::None)]);
        assert_eq!(
            ineffective_per_cleaner_settings(&cfg, &s),
            vec!["[no-such] unknown cleaner name"]
        );
    }

    #[test]
    fn ineffective_settings_reject_the_old_cocoa_pods_alias() {
        // The cocoa-pods→cocoapods translation hack is gone: the old config
        // key is now an unknown cleaner name, "cocoapods" is the real one.
        let cfg = cfg_with(&[("cocoa-pods", pcc(Some(30), None))]);
        let s = support(&[("cocoapods", cleaner::PerCleanerFilters::None)]);
        assert_eq!(
            ineffective_per_cleaner_settings(&cfg, &s),
            vec!["[cocoa-pods] unknown cleaner name"]
        );
    }

    #[test]
    fn ineffective_settings_use_real_names_without_translation() {
        let cfg = cfg_with(&[("cocoapods", pcc(Some(30), None))]);
        let s = support(&[("cocoapods", cleaner::PerCleanerFilters::None)]);
        assert_eq!(
            ineffective_per_cleaner_settings(&cfg, &s),
            vec!["[cocoapods] older_than_days: this cleaner has no per-cleaner filters"]
        );
    }

    #[test]
    fn ineffective_settings_ignores_entries_without_filters() {
        let cfg = cfg_with(&[("docker", pcc(None, None))]);
        let s = support(&[("docker", cleaner::PerCleanerFilters::None)]);
        assert!(ineffective_per_cleaner_settings(&cfg, &s).is_empty());
    }

    #[test]
    fn ineffective_settings_use_real_cleaner_capabilities() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = cfg_with(&[
            ("logs", pcc(None, Some(10))),
            ("act", pcc(Some(30), None)),
            ("docker", pcc(Some(30), None)),
        ]);
        let lines = ineffective_per_cleaner_settings(&cfg, &filter_support(tmp.path(), &cfg, &[]));
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].starts_with("[docker]"), "{lines:?}");
        assert!(lines[1].starts_with("[logs]"), "{lines:?}");
    }

    // --- PBI-86: plugin names are known per-cleaner settings ---

    fn plugin_named(name: &str) -> cleaners::plugin::PluginCleaner {
        // The plugin set rides in as an argument on purpose (PBI-86 案 A):
        // these unit tests must never scan the real PATH, where development
        // `sasurahime-*` binaries would leak into the result.
        cleaners::plugin::PluginCleaner::new(name, PathBuf::from("/usr/bin/true"))
    }

    #[test]
    fn filter_support_carries_plugin_names_with_their_capability() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = config::Config::default();
        let plugins = vec![plugin_named("foo")];
        let got = filter_support(tmp.path(), &cfg, &plugins);
        let foo = got
            .iter()
            .find(|(n, _)| n == "foo")
            .map(|(_, capability)| *capability);
        // The capability stays trait-owned (PBI-82 fence): the plugin
        // protocol has no per-cleaner filter mechanism, so the trait default
        // None must surface unchanged.
        assert_eq!(foo, Some(cleaner::PerCleanerFilters::None));
    }

    #[test]
    fn ineffective_settings_plugin_name_without_fields_is_silent() {
        let tmp = tempfile::TempDir::new().unwrap();
        let plugins = vec![plugin_named("foo")];
        let cfg = cfg_with(&[("foo", pcc(None, None))]);
        let lines =
            ineffective_per_cleaner_settings(&cfg, &filter_support(tmp.path(), &cfg, &plugins));
        assert!(lines.is_empty(), "{lines:?}");
    }

    #[test]
    fn ineffective_settings_plugin_name_with_fields_warns_no_per_cleaner_filters() {
        // A field on a plugin name must not report `unknown cleaner name`:
        // it warns with the existing no-per-cleaner-filters wording instead.
        let tmp = tempfile::TempDir::new().unwrap();
        let plugins = vec![plugin_named("foo")];
        let cfg = cfg_with(&[("foo", pcc(Some(30), None))]);
        let lines =
            ineffective_per_cleaner_settings(&cfg, &filter_support(tmp.path(), &cfg, &plugins));
        assert_eq!(
            lines,
            vec!["[foo] older_than_days: this cleaner has no per-cleaner filters"]
        );
    }

    #[test]
    fn colliding_custom_names_pinned_to_builtin_targets() {
        // PBI-39: a [[custom]] name equal to a built-in target name must be
        // warned about; non-colliding names stay silent.
        let cfg = config::Config {
            custom: vec![
                config::CustomTarget {
                    name: "uv".to_string(),
                    path: "~/.cache/uv-custom".to_string(),
                },
                config::CustomTarget {
                    name: "my-workspace".to_string(),
                    path: "~/.cache/my-workspace".to_string(),
                },
            ],
            ..config::Config::default()
        };
        assert_eq!(colliding_custom_names(&cfg), vec!["uv".to_string()]);
    }

    #[test]
    fn colliding_custom_names_empty_without_custom_config() {
        assert!(colliding_custom_names(&config::Config::default()).is_empty());
    }

    // ── PBI 73: the batch arms ride the shared reporters ───────────────────

    #[test]
    fn batch_arms_report_through_the_shared_helpers() {
        // The three batch arms (auto, caches, all) adopt the shared
        // report_batch_failures + report_total_freed instead of hand-writing
        // the failure, skipped, and "Total freed" lines. The single-target
        // run_clean_target path keeps its own report (its input type is
        // CleanResult, not the BatchSummary the shared reporter takes), so
        // the hand-written forms below must stay gone.
        let src = include_str!("main.rs");
        assert!(
            src.contains("interactive::report_batch_failures(")
                && src.contains("interactive::report_total_freed("),
            "the batch arms must route failures, skips, and the Total freed line through the shared reporters"
        );
        assert!(
            !src.contains("eprintln!(\"Error cleaning {name}: {e}\");"),
            "a hand-written batch failure report is back in main.rs"
        );
        assert!(
            !src.contains(
                "println!(\"Total freed: {}\", format::format_bytes(summary.total_freed));"
            ),
            "a hand-written Total freed line is back in main.rs"
        );
    }

    // ── Extracted-flow invariants (PBI 2026-11-20-02) ─────────────────────

    #[test]
    fn scan_cache_flush_has_exactly_one_call_site() {
        // BDD2 flush-coverage pin: every flow's exit path funnels through the
        // ONE trailing flush in main(). The old `scan --json` early return
        // duplicated the call; a second call site here would mean some flow
        // exit bypassed the trailing flush and needed its own again.
        let src = include_str!("main.rs");
        let needle = concat!("scan_cache", "::flush(");
        assert_eq!(
            src.matches(needle).count(),
            1,
            "scan_cache::flush must keep exactly one call site in main.rs"
        );
    }

    #[test]
    fn clean_flow_opts_passing_keeps_the_documented_shape() {
        // Opts-passing shape pin: inside run_clean_flow the only local
        // CleanOptions constructions are the two documented exceptions — the
        // flag-carrying LibraryLogs arm (it interprets --all into its own
        // opts) and the Trash arm's default opts, which belong to the
        // Report-only contract (sasurahime never empties the Trash itself,
        // so the run's trash mode must not leak in). Every other arm passes
        // the resolved `clean_opts` through; a third construction here would
        // be a new silent exception.
        let src = include_str!("main.rs");
        let start = src
            .find("fn run_clean_flow(")
            .expect("run_clean_flow must stay the one clean-arm flow");
        let end = src[start + 1..]
            .find("\nfn ")
            .map(|i| start + 1 + i)
            .unwrap_or(src.len());
        let body = &src[start..end];
        assert_eq!(
            body.matches(concat!("CleanOptions", " {")).count(),
            1,
            "only the flag-carrying LibraryLogs arm may build CleanOptions locally in run_clean_flow"
        );
        assert_eq!(
            body.matches(concat!("CleanOptions", "::default()")).count(),
            1,
            "the Trash arm's default opts are the one documented Report-only exception"
        );
        let library_logs = body
            .find("let opts = sasurahime::cleaner::CleanOptions")
            .expect("the LibraryLogs arm's local opts construction");
        assert!(
            body[library_logs..library_logs + 160].contains("trash_mode,"),
            "the LibraryLogs arm's local opts must carry the resolved trash mode"
        );
    }

    // ── PBI-50: the in-process clean seam ──────────────────────────────────

    #[test]
    fn seam_maps_the_tui_display_name_to_the_xcode_subcategory() {
        // The TUI passes display names from `sub_targets()`; the old
        // `--sub <display name>` re-exec silently failed
        // `XcodeSubcategory::parse` and cleaned DerivedData regardless of the
        // selection. The seam must accept both the CLI spellings and the
        // display names.
        assert_eq!(
            xcode_subcategory("DerivedData"),
            Some(cleaners::xcode::XcodeSubcategory::DerivedData)
        );
        assert_eq!(
            xcode_subcategory("Archives"),
            Some(cleaners::xcode::XcodeSubcategory::Archives)
        );
        assert_eq!(
            xcode_subcategory("derived-data"),
            Some(cleaners::xcode::XcodeSubcategory::DerivedData)
        );
        assert_eq!(
            xcode_subcategory("archives"),
            Some(cleaners::xcode::XcodeSubcategory::Archives)
        );
        assert_eq!(xcode_subcategory("no-such-sub"), None);
    }

    #[test]
    fn seam_returns_the_real_clean_result_for_a_sub_target_clean() {
        // The old TUI self re-exec fabricated `bytes_freed: 0` for sub-target
        // cleans and under-counted `Total freed`. The seam must run the real
        // clean in-process and return the cleaner's real result. Archives is
        // used so the mid-clean Xcode-running prompt (DerivedData-only check)
        // can never block on the test's stdin.
        let tmp = tempfile::TempDir::new().unwrap();
        let archives = tmp.path().join("Library/Developer/Xcode/Archives");
        std::fs::create_dir_all(archives.join("MyApp-2026")).unwrap();
        std::fs::write(archives.join("MyApp-2026/f"), vec![0u8; 4096]).unwrap();

        // The trash backend is TCC-blocked in this sandbox: pin permanent
        // deletion so the seam's real clean actually deletes. History writes
        // resolve HOME internally: point it at the tempdir so the row lands
        // there instead of the developer HOME.
        let opts = CleanOptions {
            trash_mode: sasurahime::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let home_guard = HomeGuard::set(tmp.path());
        let result = clean_by_name(
            tmp.path(),
            &config::Config::default(),
            "xcode",
            Some("Archives"),
            false,
            &sasurahime::progress::DeepSuppressReporter,
            &opts,
        );
        drop(home_guard);
        let result = result.expect("the seam must resolve xcode + Archives");
        assert_eq!(result.name, "xcode");
        assert!(
            result.bytes_freed > 0,
            "the seam must return the REAL bytes freed, got {}",
            result.bytes_freed
        );
        assert!(
            !archives.join("MyApp-2026").exists(),
            "the in-process clean must have deleted the content"
        );
    }

    #[test]
    fn seam_honors_dry_run_and_never_deletes() {
        let tmp = tempfile::TempDir::new().unwrap();
        let archives = tmp.path().join("Library/Developer/Xcode/Archives");
        std::fs::create_dir_all(archives.join("MyApp-2026")).unwrap();
        std::fs::write(archives.join("MyApp-2026/f"), vec![0u8; 4096]).unwrap();

        let result = clean_by_name(
            tmp.path(),
            &config::Config::default(),
            "xcode",
            Some("Archives"),
            true,
            &sasurahime::progress::DeepSuppressReporter,
            &CleanOptions::default(),
        )
        .expect("dry-run through the seam must succeed");
        assert_eq!(
            result.bytes_freed,
            sasurahime::format::dir_size(&archives.join("MyApp-2026")),
            "dry run reports the planned bytes"
        );
        assert!(
            archives.join("MyApp-2026").exists(),
            "dry run must not delete anything"
        );
    }

    #[test]
    fn seam_resolves_the_hints_sub_target_through_the_shared_runner() {
        // PBI-83: the TUI's sub-target selection (display names from
        // `sub_targets()`) rides the CleanByName seam. The seam shares the
        // `clean hints` CLI arm's runner (run_hints_clean), so the
        // validation and the cleaner construction have one owner.
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("Library/Logs/DiagnosticReports");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("crash-report.ips"), vec![0u8; 2_097_152]).unwrap();

        // The trash backend is TCC-blocked in this sandbox: pin permanent
        // deletion so the seam's real clean actually deletes. History
        // writes resolve HOME internally: point it at the tempdir so the
        // row lands there instead of the developer HOME.
        let opts = CleanOptions {
            trash_mode: sasurahime::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let home_guard = HomeGuard::set(tmp.path());
        let result = clean_by_name(
            tmp.path(),
            &config::Config::default(),
            "hints",
            Some("Diagnostic Reports"),
            false,
            &sasurahime::progress::DeepSuppressReporter,
            &opts,
        );
        drop(home_guard);
        let result = result.expect("the seam must resolve hints + Diagnostic Reports");
        assert_eq!(result.name, "hints");
        assert!(
            result.bytes_freed > 0,
            "the seam must return the REAL bytes freed, got {}",
            result.bytes_freed
        );
        assert!(
            !dir.exists(),
            "the in-process clean must have deleted the content"
        );
    }

    #[test]
    fn seam_rejects_an_unknown_hints_sub_target() {
        // PBI 63 shape: an unknown sub-target spelling is an error, not a
        // silent no-op clean. The validation lives in the shared runner,
        // so the CLI arm and the seam refuse identically.
        let tmp = tempfile::TempDir::new().unwrap();
        let err = clean_by_name(
            tmp.path(),
            &config::Config::default(),
            "hints",
            Some("No Such App"),
            true,
            &sasurahime::progress::DeepSuppressReporter,
            &CleanOptions::default(),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("unknown hints sub-target"),
            "got: {err}"
        );
    }

    #[test]
    fn seam_resolves_whole_targets_through_the_registry() {
        // sub = None goes through the same registry resolution the standard
        // dispatch uses. An empty tempdir home makes `clean xcode` a no-op
        // ("not found, skipping") that returns Ok with 0 freed.
        let tmp = tempfile::TempDir::new().unwrap();
        let result = clean_by_name(
            tmp.path(),
            &config::Config::default(),
            "xcode",
            None,
            true,
            &sasurahime::progress::DeepSuppressReporter,
            &CleanOptions::default(),
        )
        .expect("the seam must resolve the whole-target xcode entry");
        assert_eq!(result.name, "xcode");
        assert_eq!(result.bytes_freed, 0);
    }

    #[test]
    fn seam_unknown_target_and_unknown_sub_are_errors() {
        let tmp = tempfile::TempDir::new().unwrap();
        let err = clean_by_name(
            tmp.path(),
            &config::Config::default(),
            "no-such-target",
            None,
            false,
            &sasurahime::progress::DeepSuppressReporter,
            &CleanOptions::default(),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("unknown clean target"),
            "got: {err}"
        );
        let err = clean_by_name(
            tmp.path(),
            &config::Config::default(),
            "xcode",
            Some("no-such-sub"),
            false,
            &sasurahime::progress::DeepSuppressReporter,
            &CleanOptions::default(),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("unknown xcode subcategory"),
            "got: {err}"
        );
    }

    #[test]
    fn clean_by_name_with_thin_routes_apfs_snapshot_dry_run() {
        let tmp = tempfile::TempDir::new().unwrap();
        let result = clean_by_name_with_thin(
            tmp.path(),
            &config::Config::default(),
            "apfs-snapshot",
            None,
            Some((10_000_000_000, 2)),
            true,
            &sasurahime::progress::DeepSuppressReporter,
            &CleanOptions::default(),
        )
        .expect("apfs-snapshot thin dry-run through the seam must succeed");
        assert_eq!(result.name, "apfs-snapshot");
        assert_eq!(result.bytes_freed, 0);
    }

    // ── PBI 2026-12-05-15 Task 1: web UI deprecation warning (red) ──────

    #[test]
    fn web_deprecation_warning_text_pins_required_phrases() {
        // Wording pin: the notice must name the future removal and point
        // at the replacements (exact-equality, so any rewording is a
        // deliberate, reviewed change). Locks the contract the E2E test
        // asserts on the wire.
        assert_eq!(
            WEB_DEPRECATION_WARNING,
            "warning: `sasurahime web` is deprecated and will be removed in a future release (将来のリリースで削除予定です). 代替手段として Tauri GUI アプリまたは CLI (`sasurahime scan` / `sasurahime clean`) をご利用ください."
        );
    }

    #[test]
    fn web_deprecation_warning_is_emitted_by_web_flow() {
        // Wiring pin (red until Task 2): `run_web_flow` must reference the
        // warning constant through an `eprintln!` (stderr-only: stdout
        // carries scan JSON and must stay clean). Scoped to the flow body
        // so the const definition and this pin's own source cannot
        // self-match — the same region-slicing shape as the
        // `clean_flow_opts_passing_keeps_the_documented_shape` pin.
        let src = include_str!("main.rs");
        let start = src
            .find("fn run_web_flow(")
            .expect("run_web_flow must stay the one web-arm flow");
        let end = src[start + 1..]
            .find("\nfn ")
            .map(|i| start + 1 + i)
            .unwrap_or(src.len());
        let body = &src[start..end];
        assert!(
            body.contains("WEB_DEPRECATION_WARNING"),
            "run_web_flow must reference WEB_DEPRECATION_WARNING (the stderr deprecation notice)"
        );
        assert!(
            body.contains("eprintln!"),
            "the web deprecation notice must go to stderr via eprintln!, never stdout"
        );
    }
}
