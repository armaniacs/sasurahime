use sasurahime::{cleaners, config, format, history, scan_cache};
// The cleaner registry and the clean seams (PBI 2026-12-04-02) are library
// items now: the binary only names them here.
use sasurahime::registry::{builtin_target_names, CleanTarget};
// Stage 3 (PBI 2026-11-21-05) moved the freed-message wording to its line
// family's one owner (batch.rs); the bin-side pins keep reaching it through
// this test-only import.
#[cfg(test)]
use sasurahime::batch::freed_message;

use clap::{Parser, Subcommand};
use sasurahime::cleaner::CleanOptions;
use config::Config;
use sasurahime::progress::{build_reporter_from_flags, merge_suppress_flags, ProgressReporter};
use std::path::PathBuf;

mod flows;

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

fn build_reporter(cli: &Cli, config: &Config) -> Box<dyn ProgressReporter> {
    let (suppress, deep_suppress) = merge_suppress_flags(
        cli.suppress,
        cli.deep_suppress,
        config.suppress,
        config.deep_suppress,
    );
    build_reporter_from_flags(suppress, deep_suppress)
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
        flows::warn_ineffective_per_cleaner_settings(
            &home,
            &config,
            &cleaners::plugin::PluginCleaner::discover_excluding(&builtin_target_names()),
        );
    }
    flows::warn_custom_name_collisions(&config);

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
        Some(Commands::Doctor) => flows::run_doctor_flow(&home),
        Some(Commands::Auto { dry_run }) => {
            flows::run_auto_flow(&home, &config, reporter.as_ref(), dry_run, trash_mode)?;
        }
        Some(Commands::Scan { json }) => {
            flows::run_scan_flow(
                &home,
                &config,
                cli.dry_run,
                reporter.as_ref(),
                &clean_opts,
                json,
            )?;
        }
        Some(Commands::Targets) => flows::run_targets_flow(),
        None => {
            flows::run_tui_flow(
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
            flows::run_explore_flow(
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
            flows::run_clean_flow(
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
        Some(Commands::Stats { last }) => flows::run_stats_flow(&home, last),
        Some(Commands::Web {
            port,
            no_open,
            frozen,
            dev_dir,
        }) => {
            flows::run_web_flow(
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
    use sasurahime::cleaner::CleanResult;
    use sasurahime::command::SystemCommandRunner;
    use sasurahime::registry::xcode_subcategory;
    use sasurahime::registry::{
        clean_by_name, clean_by_name_with_thin, log_cleaner_from_config, run_clean_target,
    };
    use sasurahime::{cleaner, cleaners, hint};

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

}
