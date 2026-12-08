//! The cleaner registry: the one `define_cleaners!` definition table, the
//! `CleanTarget` enum and the seams generated from it. The table lives in
//! the library so the CLI binary, the web flow and a GUI crate compose the
//! same rows — adding a cleaner stays a one-place edit
//! (docs/HOWTO-ADD-target.md) instead of a per-entry-point copy.
//!
//! # Identity contract (PBI 59)
//!
//! A runtime target string meets the [`crate::cleaner::Cleaner`] set in
//! exactly one place: [`clean_by_name_with_thin`]'s registry resolution.
//! Both sides of that equality are produced by the same code; the pins in
//! this module's tests keep the correspondence red on drift.

use crate::batch;
use crate::cleaner::{self, CleanOptions, CleanResult, Cleaner};
use crate::cleaners;
use crate::command::SystemCommandRunner;
use crate::config;
use crate::hint;
use crate::progress::ProgressReporter;
use clap::Subcommand;
use std::path::PathBuf;
/// Macro that generates the CleanTarget enum, SUPPORTED_TARGETS,
/// SPECIAL_TARGETS, ALL_TARGETS, the identity methods (command_name /
/// dry_run / is_special), the dispatch helper, standard_cleaners() and
/// caches_group_cleaners() from a single definition table.
/// all_cleaners() composes standard_cleaners() with special_cleaners().
///
/// Usage:
/// ```ignore
/// define_cleaners! {
///     // Standard cleaners (simple { dry_run: bool } variant). An optional
///     // `@group caches ;` marker joins the row to the caches batch:
///     Act : "act" => "description" ; |home, _config| { factory_expr }
///     Bun : "bun" => "description" ; @group caches ; { factory_expr }
///     ...
///     ;
///     // Special rows: the clap doc, the CLI name and the `dry_run`
///     // marker live in the row header; the fields stay verbatim; the
///     // second desc is the `sasurahime targets` listing text:
///     Caches : "caches" => "Clean all generic caches (...)" ; special ;
///         { #[arg(long)] dry_run: bool, } ; "All generic caches (...)" ;
///         dry_run,
///     ...
///     ;
///     // The external catch-all (exactly one):
///     External : "external" => "Catch-all for external plugin targets" ;
///         external ; (Vec<String>),
/// }
/// ```
///
/// The identity methods are exhaustive without a `_` arm: a variant added
/// to the table gets its `command_name` / `dry_run` / `is_special` arm
/// automatically, so a missing run arm or a removed cli-name drops the
/// build instead of panicking at runtime. The special rows' enum variants
/// are generated from their row headers, so `#[doc]` / `#[command(name)]`
/// live only there (a duplicate clap derive attribute would not compile).
///
/// The group membership is compile-time checked: a `@group <name>` row
/// resolves `<name>::DEFINED_GROUP_MARKER`, and only the `caches` module is
/// generated below, so an unknown group ident fails to compile instead of
/// silently joining the caches batch.
macro_rules! define_cleaners {
    ($(
        $(#[$variant_meta:meta])*
        $variant:ident : $cli_name:literal => $desc:expr ;
        $( @group $group:ident ; )?
        ($factory:expr)
    ),+ $(,)?
    ;
        $(
            $svariant:ident : $scli_name:literal => $sdoc:expr ;
            special ;
            $sfields:tt ;
            $stargets_desc:expr ;
            dry_run
        ),+ $(,)?
    ;
        $evariant:ident : $ecli_name:literal => $edoc:expr ;
        external ;
        $efields:tt $(,)?
    ) => {
        #[derive(Subcommand)]
        pub enum CleanTarget {
            $(
                $(#[$variant_meta])*
                #[command(name = $cli_name)]
                $variant { #[arg(long)] dry_run: bool },
            )*
            $(
                #[doc = $sdoc]
                #[command(name = $scli_name)]
                $svariant $sfields,
            )+
            #[doc = $edoc]
            #[command(external_subcommand)]
            $evariant $efields,
        }

        /// The standard rows of the table, in table order. Production
        /// consumers read ALL_TARGETS (the generated union); this section
        /// view backs the registry pins (table order, label match).
        #[cfg(test)]
        const SUPPORTED_TARGETS: &[(&str, &str)] = &[
            $( ($cli_name, $desc) ),*
        ];

        /// The special rows of the table. Production consumers read
        /// ALL_TARGETS; this section view backs the registry pins (name-set
        /// union, non-overlap).
        #[cfg(test)]
        const SPECIAL_TARGETS: &[(&str, &str)] = &[
            $( ($scli_name, $stargets_desc) ),*
        ];

        pub const ALL_TARGETS: &[(&str, &str)] = &[
            $( ($cli_name, $desc), )*
            $( ($scli_name, $stargets_desc), )*
        ];

        pub fn standard_cleaners(
            home: &std::path::Path,
            config: &config::Config,
        ) -> Vec<Box<dyn cleaner::Cleaner>> {
            vec![
                $( Box::new(($factory)(home, config)) as Box<dyn cleaner::Cleaner>, )*
            ]
        }

        /// The group namespace a `@group <name>` row resolves at compile
        /// time. Only the caches group is defined today: adding a group
        /// needs a new module here (and a generated factory fn), which
        /// keeps an unknown group ident a compile error rather than silent
        /// membership in the caches batch.
        #[doc(hidden)]
        pub mod caches {
            /// The marker every `@group <name>` row must resolve.
            pub const DEFINED_GROUP_MARKER: () = ();
        }

        /// The `@group caches` rows of the table, in table order (PBI-82
        /// Phase 2): the `clean caches` arm composes the batch from here,
        /// so a new cache row marked `@group caches` joins the batch
        /// without touching the arm.
        pub fn caches_group_cleaners(
            home: &std::path::Path,
            config: &config::Config,
        ) -> Vec<Box<dyn cleaner::Cleaner>> {
            vec![
                $(
                    $(
                        {
                            const _: () = $group::DEFINED_GROUP_MARKER;
                            Box::new(($factory)(home, config)) as Box<dyn cleaner::Cleaner>
                        },
                    )?
                )*
            ]
        }

        pub fn dispatch_clean(
            home: &std::path::Path,
            config: &config::Config,
            target: &CleanTarget,
            dry_run: bool,
            reporter: &dyn ProgressReporter,
            opts: &CleanOptions,
        ) -> anyhow::Result<CleanResult> {
            match target {
                $(
                    CleanTarget::$variant { .. } => ($factory)(home, config).clean(dry_run, reporter, opts),
                )*
                _ => unreachable!("dispatch_clean: unexpected special variant"),
            }
        }

        impl CleanTarget {
            /// The CLI command name, generated from the definition table's
            /// row headers. The match is exhaustive without a `_` arm: a
            /// variant added to the table gets its arm automatically, and
            /// the external catch-all resolves the static marker.
            pub fn command_name(&self) -> &'static str {
                match self {
                    $( CleanTarget::$variant { .. } => $cli_name, )*
                    $( CleanTarget::$svariant { .. } => $scli_name, )*
                    CleanTarget::$evariant(..) => $ecli_name,
                }
            }

            /// The run's dry-run flag. Standard variants carry exactly one
            /// `dry_run: bool` field; every special row ends with the
            /// `dry_run` marker (its `dry_run` field is destructured, the
            /// rest is ignored); the external catch-all carries raw args
            /// and no field, so the panic-free answer is false — that arm
            /// resolves its own dry-run two-position from the raw args.
            pub fn dry_run(&self) -> bool {
                match self {
                    $( CleanTarget::$variant { dry_run } => *dry_run, )*
                    $( CleanTarget::$svariant { dry_run, .. } => *dry_run, )*
                    CleanTarget::$evariant(..) => false,
                }
            }

            /// True when the variant is handled by the special dispatch
            /// block in run (the special rows plus the external catch-all).
            /// Generated from the same table: a special row without a run
            /// arm makes the run arm's match non-exhaustive at compile time.
            pub fn is_special(&self) -> bool {
                match self {
                    $( CleanTarget::$variant { .. } => false, )*
                    $( CleanTarget::$svariant { .. } => true, )*
                    CleanTarget::$evariant(..) => true,
                }
            }
        }
    };
}

define_cleaners! {
    Act : "act" => "act GitHub Actions local runner cache";
    (|home, config| cleaners::generic::PathCleaner::act(home, Box::new(SystemCommandRunner)).with_config(config)),

    Uv : "uv" => "Stale simple-vN index directories + uv cache prune";
    (|home, _config| cleaners::uv::UvCleaner::new(home, Box::new(SystemCommandRunner))),

    PythonToolchain : "python-toolchain" => "Stale .venv artifacts, then uv cache prune (venv-first order)";
    (|home, config| cleaners::generic::PythonToolchainCleaner::new(home, crate::registry::project_artifact_roots(home, config), Box::new(SystemCommandRunner)).with_max_depth(config.project_artifacts.max_depth).with_recency_days(config.project_artifacts.recency_days)),

    Brew : "brew" => "Homebrew download cache";
    (|home, _config| cleaners::brew::BrewCleaner::new(home, Box::new(SystemCommandRunner))),

    Mise : "mise" => "Unused runtime versions";
    (|home, _config| cleaners::mise::MiseCleaner::new(home, Box::new(SystemCommandRunner))),

    Browsers : "browsers" => "Old Puppeteer / Playwright builds";
    (|home, _config| cleaners::browser::BrowserCleaner::new(home, Box::new(SystemCommandRunner))),

    Bun : "bun" => "Bun package cache" ; @group caches ;
    (|_home, _config| cleaners::generic::CliCleaner::bun(Box::new(SystemCommandRunner))),

    Go : "go" => "Go build cache" ; @group caches ;
    (|_home, _config| cleaners::generic::CliCleaner::go(Box::new(SystemCommandRunner))),

    Pip : "pip" => "pip package cache" ; @group caches ;
    (|_home, _config| cleaners::generic::CliCleaner::pip(Box::new(SystemCommandRunner))),

    NodeGyp : "node-gyp" => "node-gyp build cache directories" ; @group caches ;
    (|home, config| cleaners::generic::PathCleaner::node_gyp(home, Box::new(SystemCommandRunner)).with_config(config)),

    Npm : "npm" => "npm package cache" ; @group caches ;
    (|_home, _config| cleaners::generic::CliCleaner::npm(Box::new(SystemCommandRunner))),

    Yarn : "yarn" => "yarn cache" ; @group caches ;
    (|_home, _config| cleaners::generic::CliCleaner::yarn(Box::new(SystemCommandRunner))),

    Pnpm : "pnpm" => "pnpm store" ; @group caches ;
    (|_home, _config| cleaners::generic::CliCleaner::pnpm(Box::new(SystemCommandRunner))),

    Cargo : "cargo" => "Cargo registry + git checkouts";
    (|home, config| cleaners::cargo::CargoCleaner::new(home, Box::new(SystemCommandRunner)).with_config(config)),

    Docker : "docker" => "Docker system prune (images, containers, build cache)";
    (|home, _config| cleaners::generic::CliCleaner::docker(home, Box::new(SystemCommandRunner))),

    Orbstack : "orbstack" => "Orbstack prune";
    (|_home, _config| cleaners::generic::CliCleaner::orbstack(Box::new(SystemCommandRunner))),

    CocoaPods : "cocoapods" => "CocoaPods cache clean --all";
    (|_home, _config| cleaners::generic::CliCleaner::cocoapods(Box::new(SystemCommandRunner))),

    Colima : "colima" => "Colima VM disk images (inactive) prune";
    (|home, _config| cleaners::generic::CliCleaner::colima_prune(home, Box::new(SystemCommandRunner))),

    SwiftPM : "spm" => "SwiftPM cache directory";
    (|home, config| cleaners::generic::PathCleaner::spm_cache(home, Box::new(SystemCommandRunner)).with_config(config)),

    Conda : "conda" => "Conda clean --all";
    (|_home, _config| cleaners::generic::CliCleaner::conda(Box::new(SystemCommandRunner))),

    Poetry : "poetry" => "Poetry cache clear --all";
    (|_home, _config| cleaners::generic::CliCleaner::poetry(Box::new(SystemCommandRunner))),

    Pipx : "pipx" => "pipx cache and unused packages";
    (|_home, _config| cleaners::generic::CliCleaner::pipx(Box::new(SystemCommandRunner))),

    Deno : "deno" => "Deno cache reload";
    (|_home, _config| cleaners::generic::CliCleaner::deno(Box::new(SystemCommandRunner))),

    Dotnet : "dotnet" => ".NET NuGet cache clear";
    (|_home, _config| cleaners::generic::CliCleaner::dotnet(Box::new(SystemCommandRunner))),

    Gem : "gem" => "RubyGems old gem versions cleanup";
    (|_home, _config| cleaners::generic::CliCleaner::gem(Box::new(SystemCommandRunner))),

    Bundle : "bundle" => "Bundler cache clean";
    (|_home, _config| cleaners::generic::CliCleaner::bundle(Box::new(SystemCommandRunner))),

    Rustup : "rustup" => "Unused Rust toolchains";
    (|home, _config| cleaners::rustup::RustupCleaner::new(home, Box::new(SystemCommandRunner))),

    Simulator : "simulator" => "iOS Simulator cache (xcrun simctl delete unavailable)";
    (|home, _config| cleaners::generic::CliCleaner::simulator(home, Box::new(SystemCommandRunner))),

    Gradle : "gradle" => "Gradle old version caches";
    (|home, _config| cleaners::gradle::GradleCleaner::new(home, Box::new(SystemCommandRunner))),

    Huggingface : "huggingface" => "Hugging Face model cache (hub/)";
    (|home, _config| cleaners::huggingface::HuggingFaceCleaner::new(home, Box::new(SystemCommandRunner))),

    PreCommit : "pre-commit" => "pre-commit hook environment cache";
    (|home, _config| cleaners::pre_commit::PreCommitCleaner::new(home, Box::new(SystemCommandRunner))),

    JetBrains : "jetbrains" => "JetBrains IDE caches (old versions)";
    (|home, _config| cleaners::gradle::JetBrainsCleaner::new(home, Box::new(SystemCommandRunner))),

    Downloads : "downloads" => "~/Downloads old files";
    (|home, config| cleaners::generic::PathCleaner::downloads(home, Box::new(SystemCommandRunner)).with_config(config)),

    VscodeExtensions : "vscode-extensions" => "VS Code extensions cache";
    (|home, config| cleaners::generic::PathCleaner::vscode_extensions(home, Box::new(SystemCommandRunner)).with_config(config)),

    Maven : "maven" => "Maven local repository (mvn dependency:purge-local-repository)";
    (|home, _config| cleaners::generic::CliCleaner::maven(home, Box::new(SystemCommandRunner))),

    Terraform : "terraform" => "Terraform provider plugin cache";
    (|home, config| cleaners::generic::PathCleaner::terraform(home, Box::new(SystemCommandRunner)).with_config(config)),

    Flutter : "flutter" => "Flutter/Dart pub cache (dart pub cache clean)";
    (|home, _config| cleaners::generic::CliCleaner::flutter(home, Box::new(SystemCommandRunner))),

    Volta : "volta" => "Volta Node.js manager cache";
    (|home, config| cleaners::generic::PathCleaner::volta(home, Box::new(SystemCommandRunner)).with_config(config)),

    Sbt : "sbt" => "Scala/sbt build cache and Ivy cache";
    (|home, config| cleaners::generic::PathCleaner::sbt(home, Box::new(SystemCommandRunner)).with_config(config)),

    TreeSitter : "tree-sitter" => "tree-sitter parser compilation cache";
    (|home, config| cleaners::generic::PathCleaner::tree_sitter(home, Box::new(SystemCommandRunner)).with_config(config)),

    Sccache : "sccache" => "sccache compiler cache (~/Library/Caches/Mozilla.sccache)";
    (|home, config| cleaners::sccache::SccacheCleaner::new(home, Box::new(SystemCommandRunner)).with_config(config)),

    OrphanContainers : "orphan-containers" => "Leftover Containers / Group Containers of uninstalled apps (interactive)";
    (|home, _config| cleaners::orphan_containers::OrphanContainersCleaner::new(home, Box::new(SystemCommandRunner))),

    LibraryCaches : "library-caches" => "Per-app ~/Library/Caches/ listing; known app caches removable (interactive)";
    (|home, _config| cleaners::library_caches::LibraryCachesCleaner::new(home, Box::new(SystemCommandRunner))),

    AppSupport : "app-support" => "Cache dirs of known apps in ~/Library/Application Support (interactive)";
    (|home, _config| cleaners::app_support::AppSupportCleaner::new(home, Box::new(SystemCommandRunner))),

    AiAgents : "ai-agents" => "AI coding agent leftovers (Claude Code, OpenCode, Codex CLI, Gemini CLI) - interactive";
    (|home, config| cleaners::ai_agents::AiAgentsCleaner::new(home, Box::new(SystemCommandRunner)).with_config(config)),

    ZedAgents : "zed-agents" => "Zed external agent runtimes (unused agents only, running agents skipped)";
    (|home, _config| cleaners::zed_agents::ZedAgentsCleaner::new(home, Box::new(SystemCommandRunner))),

    Lmstudio : "lmstudio" => "LM Studio partial wipe (extensions, models, .internal; conversations and settings kept)";
    (|home, _config| cleaners::lmstudio::LmstudioCleaner::new(home, Box::new(SystemCommandRunner))),

    Aerials : "aerials" => "macOS wallpaper videos (videos only; re-downloads unless wallpaper changed)";
    (|home, _config| cleaners::large_manual::LargeManualCleaner::aerials(home, Box::new(SystemCommandRunner))),

    ClaudeVm : "claude-vm" => "Claude VM bundles (~/.claude/vm_bundles only; settings kept)";
    (|home, _config| cleaners::large_manual::LargeManualCleaner::claude_vm(home, Box::new(SystemCommandRunner))),

    CodeWebstorage : "code-webstorage" => "VS Code WebStorage (WebStorage only; settings and extensions kept)";
    (|home, _config| cleaners::large_manual::LargeManualCleaner::code_webstorage(home, Box::new(SystemCommandRunner))),

    OnnxModels : "onnx-models" => "ONNX model files (~/.cache/onnx/models only)";
    (|home, _config| cleaners::large_manual::LargeManualCleaner::onnx_models(home, Box::new(SystemCommandRunner))),

    VarfoldersClone : "varfolders-clone" => "Chrome code_sign_clone APFS-clone remnants (parents never deleted; skipped while Chrome runs)";
    (|_home, _config| cleaners::varfolders_clone::VarfoldersCloneCleaner::from_env(Box::new(SystemCommandRunner))),

    Retention : "retention" => "Generational retention: latest graphify-out generation plus video-project regenerable caches";
    (|home, config| cleaners::retention_generations::RetentionGenerationsCleaner::new(crate::registry::project_artifact_roots(home, config)).with_config(config)),

    ;
    Caches : "caches"
        => "Clean all generic caches (bun, go, pip, node-gyp, npm, yarn, pnpm)" ;
    special ;
    {
        #[arg(long)]
        dry_run: bool,
    } ;
    "All generic caches (bun/go/pip/node-gyp/npm/yarn/pnpm)" ;
    dry_run,

    Logs : "logs"
        => "Remove log files older than N days" ;
    special ;
    {
        #[arg(long)]
        dry_run: bool,
        /// Days to keep (default: value from config file, fallback 7)
        #[arg(long)]
        keep_days: Option<u32>,
    } ;
    "Log files older than N days" ;
    dry_run,

    Xcode : "xcode"
        => "Clean Xcode caches (DerivedData, Archives)" ;
    special ;
    {
        #[arg(long)]
        dry_run: bool,
        /// Subcategories to clean: derived-data, archives (default: derived-data only)
        #[arg(long, value_delimiter = ',')]
        sub: Option<Vec<String>>,
    } ;
    "Xcode DerivedData project directories" ;
    dry_run,

    Trash : "trash"
        => "Report Trash size" ;
    special ;
    {
        #[arg(long)]
        dry_run: bool,
    } ;
    "~/.Trash size (scan only)" ;
    dry_run,

    Ollama : "ollama"
        => "Analyze and clean Ollama model cache" ;
    special ;
    {
        #[arg(long)]
        dry_run: bool,
    } ;
    "Ollama model cache" ;
    dry_run,

    LibraryLogs : "library-logs"
        => "Analyze and clean ~/Library/Logs/ with heuristic recommendations" ;
    special ;
    {
        #[arg(long)]
        dry_run: bool,
        /// Skip prompt — delete all suggested entries
        #[arg(long, short = 'a')]
        all: bool,
    } ;
    "Analyze and clean ~/Library/Logs/ with heuristic recommendations" ;
    dry_run,

    DeviceSupport : "device-support"
        => "Remove old Xcode DeviceSupport directories, keeping recent N versions" ;
    special ;
    {
        #[arg(long)]
        dry_run: bool,
        /// Number of recent versions to keep (default: 2)
        #[arg(long, default_value = "2")]
        keep: u32,
    } ;
    "Xcode DeviceSupport old version cleanup" ;
    dry_run,

    IosBackup : "ios-backup"
        => "Clean iOS device backups from ~/Library/Application Support/MobileSync/Backup/" ;
    special ;
    {
        #[arg(long)]
        dry_run: bool,
    } ;
    "iOS device backups (irreversible \u{2014} backed up to Trash)" ;
    dry_run,

    ApfsSnapshot : "apfs-snapshot"
        => "Delete APFS local Time Machine snapshots" ;
    special ;
    {
        #[arg(long)]
        dry_run: bool,
        /// Delete every local snapshot without prompting (mutually exclusive
        /// with --thin)
        #[arg(long)]
        all: bool,
        /// Thin local snapshots toward this free-space target (e.g. 10GB,
        /// decimal bytes as tmutil expects). Mutually exclusive with --all
        #[arg(long)]
        thin: Option<String>,
        /// Thinning urgency 1..=4 (default 2; 4 interrupts running backups
        /// and needs an extra confirmation). Requires --thin
        #[arg(long)]
        urgency: Option<u32>,
    } ;
    "APFS local Time Machine snapshots (tmutil deletelocalsnapshot)" ;
    dry_run,

    VmSwap : "vm-swap"
        => "Report /private/var/vm swap files (no-op; re-initialized on reboot)" ;
    special ;
    {
        #[arg(long)]
        dry_run: bool,
    } ;
    "/private/var/vm swap files (report only; re-initialized on reboot)" ;
    dry_run,

    All : "all"
        => "Explicit full clean: Safe targets by default, everything with --include-manual. Honors global --older-than / --larger-than filters." ;
    special ;
    {
        #[arg(long)]
        dry_run: bool,
        /// Also clean Moderate / Risky / Manual targets
        #[arg(long)]
        include_manual: bool,
    } ;
    "Explicit full clean (Safe targets; --include-manual for the rest)" ;
    dry_run,

    ProjectArtifacts : "project-artifacts"
        => "Purge stale project artifacts (node_modules / target / .build)" ;
    special ;
    {
        #[arg(long)]
        dry_run: bool,
    } ;
    "Stale project artifacts (node_modules / target / .build with manifests)" ;
    dry_run,

    Hints : "hints"
        => "Quit app, clean known app hint caches, relaunch app" ;
    special ;
    {
        #[arg(long)]
        dry_run: bool,
        /// Sub-targets to clean: display names from the scan tip (e.g.
        /// "Claude logs"). Default: every hint above its threshold
        #[arg(long, value_delimiter = ',')]
        sub: Option<Vec<String>>,
    } ;
    "Known app hint caches (quit app / clean / relaunch)" ;
    dry_run,
    ;
    External : "external"
        => "Catch-all for external plugin targets (sasurahime-* on PATH)" ;
    external ;
    (Vec<String>),
}

/// Every cleaner whose `risk()` is not `Safe` is wrapped in `ManualOnly` so it
/// runs only when selected in the TUI or via `clean <target>`. There is no
/// central list: the classification on each cleaner decides.
/// Expands `[project-artifacts]` roots (tilde-aware). Defaults apply when the
/// config leaves roots empty.
pub fn project_artifact_roots(home: &std::path::Path, config: &config::Config) -> Vec<PathBuf> {
    if config.project_artifacts.roots.is_empty() {
        config::ProjectArtifactsConfig::default().roots
    } else {
        config
            .project_artifacts
            .roots
            .iter()
            .map(|r| config::Config::expand_tilde(&r.to_string_lossy(), home))
            .collect()
    }
}

/// Builds the `logs` cleaner from the config's extra log targets. This is
/// the ONE factory for the logs target: the scan registry (`special_cleaners`)
/// and the `clean logs` arm both construct through it, so the keep-days
/// fallback and the extra-target mapping live in exactly one place.
/// `keep_days` overrides the config's effective keep-days (the `--keep-days`
/// CLI flag); `None` uses the config value.
pub fn log_cleaner_from_config(
    home: &std::path::Path,
    config: &config::Config,
    keep_days: Option<u32>,
) -> cleaners::log::LogCleaner {
    let days = keep_days.unwrap_or_else(|| config.effective_logs_keep_days());
    let extra: Vec<cleaners::log::OwnedLogTarget> = config
        .logs_extra_targets
        .iter()
        .map(|t| cleaners::log::OwnedLogTarget {
            name: t.name.clone(),
            path: config::Config::expand_tilde(&t.path, home),
            exclude: t.exclude.clone(),
        })
        .collect();
    cleaners::log::LogCleaner::new_with_extra(home, days, extra)
}

pub fn special_cleaners(
    home: &std::path::Path,
    config: &config::Config,
) -> Vec<Box<dyn cleaner::Cleaner>> {
    vec![
        Box::new(cleaners::xcode::XcodeCleaner::new(
            home,
            Box::new(SystemCommandRunner),
        )),
        Box::new(log_cleaner_from_config(home, config, None)),
        Box::new(cleaners::library_logs::LibraryLogsCleaner::new(
            home,
            Box::new(SystemCommandRunner),
        )),
        Box::new(cleaners::ollama::OllamaCleaner::new(
            home,
            Box::new(SystemCommandRunner),
        )),
        // keep=2 is the shared default: the `clean device-support` CLI flag
        // carries the same `default_value = "2"`, so the registry and the
        // CLI arm build identically unless --keep is passed explicitly.
        // detect() ignores keep; only the clean path uses it.
        Box::new(cleaners::device_support::DeviceSupportCleaner::new(
            home,
            2,
            Box::new(SystemCommandRunner),
        )),
        Box::new(cleaners::ios_backup::IosCleaner::new(
            home,
            Box::new(SystemCommandRunner),
        )),
        Box::new(cleaners::apfs_snapshot::ApfsSnapshotCleaner::new(Box::new(
            SystemCommandRunner,
        ))),
        Box::new(cleaners::vm_swap::VmSwapCleaner::new(
            std::path::PathBuf::from("/private/var/vm"),
            Box::new(SystemCommandRunner),
        )),
        Box::new(
            cleaners::project_artifacts::ProjectArtifactsCleaner::new(project_artifact_roots(
                home, config,
            ))
            .with_max_depth(config.project_artifacts.max_depth)
            .with_recency_days(config.project_artifacts.recency_days),
        ),
        // PBI-83: the KNOWN_ENTRIES hint table as ONE registry entry, so
        // hint cleaning shows in scan, the TUI and `targets` like every
        // other cleaner. Moderate: never runs unattended.
        Box::new(hint::KnownAppHintsCleaner::new(
            home,
            Box::new(SystemCommandRunner),
        )),
    ]
}

/// Built-in target names a plugin must never impersonate. ALL_TARGETS is
/// the generated union of the two table sections, so a table addition is
/// protected here without touching this fn.
pub fn builtin_target_names() -> Vec<&'static str> {
    ALL_TARGETS.iter().map(|(name, _)| *name).collect()
}

/// The core registry: the macro table's standard rows plus the special
/// cleaners, in table order. all_cleaners / clean_by_name / filter_support
/// compose from here, so their registries cannot drift from each other
/// (the drift that produced the caches TrashMode bug is unrepresentable).
pub fn core_cleaners(
    home: &std::path::Path,
    config: &config::Config,
) -> Vec<Box<dyn cleaner::Cleaner>> {
    standard_cleaners(home, config)
        .into_iter()
        .chain(special_cleaners(home, config))
        .collect()
}

pub fn all_cleaners(
    home: &std::path::Path,
    config: &config::Config,
) -> Vec<Box<dyn cleaner::Cleaner>> {
    let mut cleaners: Vec<Box<dyn cleaner::Cleaner>> = core_cleaners(home, config)
        .into_iter()
        .chain(
            cleaners::plugin::PluginCleaner::discover_excluding(&builtin_target_names())
                .into_iter()
                .map(|p| Box::new(p) as Box<dyn cleaner::Cleaner>),
        )
        .map(|c| -> Box<dyn cleaner::Cleaner> {
            if c.auto_clean_allowed() {
                c
            } else {
                Box::new(cleaners::manual_only::ManualOnly::new(c))
            }
        })
        .collect();
    // Apply exclude filter
    cleaners.retain(|c| !config.exclude.iter().any(|e| e == c.name()));
    // Add custom cleaners (always included since user defined them)
    for ct in &config.custom {
        let path = config::Config::expand_tilde(&ct.path, home);
        cleaners.push(Box::new(cleaners::custom::CustomPathCleaner::new(
            ct.name.clone(),
            path,
        )));
    }
    cleaners
}

/// Runs a single-target clean and prints freed bytes.
pub fn run_clean_target<F>(
    label: &str,
    cleaner_fn: F,
    dry_run: bool,
    reporter: &dyn ProgressReporter,
    opts: &CleanOptions,
) -> anyhow::Result<CleanResult>
where
    F: FnOnce(bool, &dyn ProgressReporter, &CleanOptions) -> anyhow::Result<CleanResult>,
{
    let msg = format!("Cleaning {label}...");
    let outcome = if reporter.show_spinner() {
        // One shared spinner: each deletion updates its message with the
        // folder being removed, so the user sees what is happening. No
        // steady tick: an in-cleaner confirmation prompt must not compete
        // with animation, but ticks still redraw the line.
        let spinner = crate::progress::SharedSpinner::start(&msg, false);
        let r = cleaner_fn(dry_run, &spinner.reporter(), opts);
        spinner.finish();
        r
    } else {
        cleaner_fn(dry_run, reporter, opts)
    };

    // Stage 3 (PBI 2026-11-21-05): the five display families and the
    // single-target contract have ONE owner — batch::report_single_target.
    // The outcome rides the same carry the batch loop produces
    // (BatchSummary::from_single_outcome), and the report engine rebuilds
    // the contract from it: the [OK]/[FAILED] token rules, the silent
    // CleanCancelled Ok, the nameless skip lines, the gated freed/note
    // lines, the one history guard, and the exit_code() == 1 survivor for
    // run_and_exit. Every label comes from `label` — never
    // CleanResult::name (the stage-3 trap, pinned in batch.rs's tests).
    // The mechanics above stay this engine's own: single runs a
    // SharedSpinner(false) whose bound reporter feeds the cleaner's
    // progress — the unified mechanism absorbs that difference instead of
    // collapsing the spinner dispatch.
    batch::report_single_target(
        &mut std::io::stdout(),
        &mut std::io::stderr(),
        label,
        batch::BatchSummary::from_single_outcome(label, outcome),
        batch::SingleTargetReport {
            show_spinner: reporter.show_spinner(),
            dry_run,
            trash_mode: opts.trash_mode == crate::trash::TrashMode::Trash,
        },
    )
}

/// Maps a sub-target name to the Xcode subcategory: one parse handles both
/// the CLI's `--sub` spellings (`derived-data`, `deriveddata`, `archives`)
/// and the TUI display names (`DerivedData`, `Archives`) — the second
/// display-name re-match this used to carry is gone (PBI 59).
pub fn xcode_subcategory(sub: &str) -> Option<cleaners::xcode::XcodeSubcategory> {
    cleaners::xcode::XcodeSubcategory::parse(sub)
}

/// The one xcode clean runner (PBI-82): parses the requested subcategories
/// through `xcode_subcategory`, rebuilds the cleaner with them and runs it
/// through `run_clean_target`. Shared by the `clean xcode` CLI arm and the
/// `clean_by_name` seam, so the parse and the unknown-spelling error have
/// one owner. The error is the CLI arm's wording: it lists every accepted
/// spelling (the seam's shorter variant is gone — PBI 63 makes an unknown
/// spelling an error, not a silent drop). `subs = None` builds the bare
/// cleaner, whose `clean()` defaults to DerivedData.
pub fn run_xcode_clean(
    home: &std::path::Path,
    subs: Option<&[String]>,
    dry_run: bool,
    reporter: &dyn ProgressReporter,
    opts: &CleanOptions,
) -> anyhow::Result<CleanResult> {
    let mut xcode_cleaner = cleaners::xcode::XcodeCleaner::new(home, Box::new(SystemCommandRunner));
    if let Some(subs) = subs {
        // PBI 63: an unknown spelling is an error, not a silent drop — the
        // old filter_map narrowed the run to DerivedData and left Archives
        // behind.
        let parsed: Vec<_> = subs
            .iter()
            .map(|s| {
                xcode_subcategory(s).ok_or_else(|| {
                    anyhow::anyhow!(
                        "unknown xcode subcategory: {s} \
                         (expected derived-data, deriveddata, \
                         archives, DerivedData, Archives)"
                    )
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        xcode_cleaner = xcode_cleaner.with_subcategories(parsed);
    }
    run_clean_target(
        "xcode",
        |dry, rep, opts| xcode_cleaner.clean(dry, rep, opts),
        dry_run,
        reporter,
        opts,
    )
}

/// The one hints clean runner (PBI-83): validates the requested sub-targets
/// against the KNOWN_ENTRIES display names, rebuilds the cleaner with them
/// and runs it through `run_clean_target`. Shared by the `clean hints` CLI
/// arm and the `clean_by_name` seam, so the validation and the unknown-name
/// error have one owner. An unknown spelling is an error, not a silent
/// no-op clean (the PBI 63 shape `run_xcode_clean` pins for xcode). `subs =
/// None` builds the bare cleaner, whose `clean()` cleans every hint above
/// its threshold.
pub fn run_hints_clean(
    home: &std::path::Path,
    subs: Option<&[String]>,
    dry_run: bool,
    reporter: &dyn ProgressReporter,
    opts: &CleanOptions,
) -> anyhow::Result<CleanResult> {
    let mut hints_cleaner = hint::KnownAppHintsCleaner::new(home, Box::new(SystemCommandRunner));
    if let Some(subs) = subs {
        let unknown: Vec<&String> = subs
            .iter()
            .filter(|s| !hint::is_known_hint_name(s))
            .collect();
        if !unknown.is_empty() {
            anyhow::bail!(
                "unknown hints sub-target: {} (run `sasurahime scan` for the hint names)",
                unknown
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        hints_cleaner = hints_cleaner.with_sub_names(subs.to_vec());
    }
    run_clean_target(
        "hints",
        |dry, rep, opts| hints_cleaner.clean(dry, rep, opts),
        dry_run,
        reporter,
        opts,
    )
}

/// PBI-50 in-process clean seam: resolves a clean target name (plus an
/// optional sub-target) to the same dispatch the `clean <target>` CLI arm
/// uses, and returns the REAL CleanResult instead of a fabricated zero.
/// Wired into `run_interactive` and `run_explore` so the TUI and the explorer
/// never re-exec this binary — the old self re-exec lost every sub-target
/// byte in `Total freed`, resolved its own exe through PATH, and re-loaded
/// config without the caller's flags.
///
/// Dispatch parity with the CLI:
/// - standard targets resolve to the same macro-table factories
///   `dispatch_clean` builds, and run through `run_clean_target` (the shared
///   spinner, CleanCancelled handling, skip report and history guard), not
///   around it — so `CleanOptions`/trash-mode resolution is untouched;
/// - `xcode` + sub-target rebuilds the cleaner with the requested
///   subcategory, exactly like the `CleanTarget::Xcode` arm, accepting both
///   the CLI spellings (`derived-data`, `archives`) and the TUI display names
///   (`DerivedData`, `Archives`; the old `--sub <display name>` re-exec
///   silently failed the parse and cleaned DerivedData regardless);
/// - custom/plugin targets are deliberately NOT resolvable here — they never
///   reach this seam (the TUI cleans them whole via `run_batch`, and the
///   explorer only lists built-in targets), so the `clean <name>` External
///   arm keeps the PBI-39 unsafe-path refusal untouched.
///
/// Scan cache: the old explorer child flushed the scan cache on exit
/// (main.rs's trailing flush); the per-clean flush is deliberately dropped —
/// deletion paths never consult the cache and the parent process still
/// flushes once at the end of main.
pub fn clean_by_name(
    home: &std::path::Path,
    config: &config::Config,
    name: &str,
    sub: Option<&str>,
    dry_run: bool,
    reporter: &dyn ProgressReporter,
    opts: &CleanOptions,
) -> anyhow::Result<CleanResult> {
    clean_by_name_with_thin(home, config, name, sub, None, dry_run, reporter, opts)
}

#[allow(clippy::too_many_arguments)]
pub fn clean_by_name_with_thin(
    home: &std::path::Path,
    config: &config::Config,
    name: &str,
    sub: Option<&str>,
    apfs_thin: Option<(u64, u32)>,
    dry_run: bool,
    reporter: &dyn ProgressReporter,
    opts: &CleanOptions,
) -> anyhow::Result<CleanResult> {
    if name == "xcode" {
        if let Some(sub) = sub {
            // The seam shares the CLI arm's runner: the parse, the unknown
            // spelling error and the cleaner construction have one owner.
            let subs = vec![sub.to_string()];
            return run_xcode_clean(home, Some(&subs), dry_run, reporter, opts);
        }
        // sub = None falls through to the registry resolution below, which
        // builds the same `XcodeCleaner::new` the `CleanTarget::Xcode` arm
        // builds for a no-`--sub` run (clean() then defaults to DerivedData).
    }
    if name == "hints" {
        // The seam shares the CLI arm's runner: the sub-target validation,
        // the unknown-name error and the cleaner construction have one
        // owner (run_hints_clean). `sub = Some(display_name)` is the TUI's
        // selection from `sub_targets()`; `sub = None` is the whole
        // hints target, exactly like the `CleanTarget::Hints` arm.
        let subs = sub.map(|s| vec![s.to_string()]);
        return run_hints_clean(home, subs.as_deref(), dry_run, reporter, opts);
    }
    if name == "apfs-snapshot" {
        if let Some((target_bytes, urgency)) = apfs_thin {
            let cleaner =
                cleaners::apfs_snapshot::ApfsSnapshotCleaner::new(Box::new(SystemCommandRunner))
                    .with_mode(cleaners::apfs_snapshot::SnapshotMode::Thin {
                        target_bytes,
                        urgency,
                    });
            return run_clean_target(
                cleaner.name(),
                |dry, rep, opts| cleaner.clean(dry, rep, opts),
                dry_run,
                reporter,
                opts,
            );
        }
    }
    let registry = core_cleaners(home, config);
    // Identity boundary (PBI 59): the standard targets' typed identity is the
    // `CleanTarget` enum the CLI dispatches through. A parallel `CleanerId`
    // on the `Cleaner` trait was considered and rejected: it would duplicate
    // `CleanTarget` 1:1 for the 26 struct cleaners and still need a string
    // arm for plugins (dynamic discovery), i.e. two sources of truth for the
    // same identity. This seam is the one place a runtime string enters, and
    // both sides of the equality are produced by the same code (the TUI's
    // selection list is built from `cleaner.name()`).
    let cleaner = registry
        .into_iter()
        .find(|c| c.name() == name)
        .ok_or_else(|| anyhow::anyhow!("unknown clean target: {name}"))?;
    run_clean_target(
        cleaner.name(),
        |dry, rep, opts| cleaner.clean(dry, rep, opts),
        dry_run,
        reporter,
        opts,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::explorer;
    #[test]
    fn all_targets_is_the_supported_special_name_set() {
        // Name-set pin (PBI-82 Phase 3): the 55-variant correspondence list
        // is gone. command_name()/dry_run()/is_special() are generated with
        // `_`-free exhaustive matches from the same definition table, so a
        // variant added to the table can never fall into a catch-all at
        // compile time (and removing a row's cli-name drops the build). What
        // stays here is the NAME set: the generated ALL_TARGETS is exactly
        // SUPPORTED_TARGETS + SPECIAL_TARGETS, with no overlap and no
        // duplicates.
        let names: Vec<&str> = ALL_TARGETS.iter().map(|(n, _)| *n).collect();
        let supported: std::collections::HashSet<&str> =
            SUPPORTED_TARGETS.iter().map(|(n, _)| *n).collect();
        let special: std::collections::HashSet<&str> =
            SPECIAL_TARGETS.iter().map(|(n, _)| *n).collect();
        let n = names.len();
        let mut sorted = names;
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), n, "duplicate target name in ALL_TARGETS");
        assert_eq!(
            ALL_TARGETS.len(),
            SUPPORTED_TARGETS.len() + SPECIAL_TARGETS.len(),
            "ALL_TARGETS must be the union of the two table sections"
        );
        for name in &supported {
            assert!(!special.contains(name), "registered twice: {name}");
        }
    }

    #[test]
    fn standard_arm_labels_match_the_cleaner_names() {
        // Correspondence pin: the standard arm passes target.command_name()
        // (the macro table's cli name) to run_and_exit; the dispatched
        // cleaner's own name() must equal it, or `clean <target>` and
        // `clean all` would write history rows under two names. Rename the
        // cleaner side only and this pin fails. SUPPORTED_TARGETS is
        // deliberately not chained with SPECIAL_TARGETS: the special
        // targets carry no cleaner in standard_cleaners().
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaners = standard_cleaners(tmp.path(), &config::Config::default());
        let names: std::collections::HashSet<&str> = cleaners.iter().map(|c| c.name()).collect();
        for (cli, _) in SUPPORTED_TARGETS.iter() {
            assert!(
                names.contains(cli),
                "standard target {cli} has no cleaner with the same name(): the history label would silently fork"
            );
        }
    }

    const LEGACY_SCAN_TARGETS: &[&str] = &[
        "uv",
        "brew",
        "mise",
        "browsers",
        "xcode",
        "logs",
        "act",
        "huggingface",
        "pre-commit",
        "library-logs",
        "colima",
        "ollama",
        "device-support",
        "ios-backup",
        "apfs-snapshot",
        "ai-agents",
    ];

    fn names_of(cleaners: &[Box<dyn cleaner::Cleaner>]) -> Vec<&'static str> {
        cleaners.iter().map(|c| c.name()).collect()
    }

    #[test]
    fn all_cleaners_keeps_legacy_targets() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaners = all_cleaners(tmp.path(), &config::Config::default());
        let names = names_of(&cleaners);
        for legacy in LEGACY_SCAN_TARGETS {
            assert!(names.contains(legacy), "missing legacy target: {legacy}");
        }
    }

    #[test]
    fn all_cleaners_names_are_unique() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaners = all_cleaners(tmp.path(), &config::Config::default());
        let names = names_of(&cleaners);
        let unique: std::collections::HashSet<_> = names.iter().collect();
        assert_eq!(
            unique.len(),
            names.len(),
            "duplicate cleaner names: {names:?}"
        );
    }

    const NOT_SCANNED: &[&str] = &["caches", "trash", "all"];

    // Risk classification table: every registered cleaner must match. Listing
    // every Moderate entry explicitly catches accidental defaults (未分類の検出).
    const RISK_EXPECTED: &[(&str, cleaner::Risk)] = &[
        // Safe: regenerable developer caches, safe unattended.
        ("uv", cleaner::Risk::Safe),
        ("brew", cleaner::Risk::Safe),
        ("mise", cleaner::Risk::Safe),
        ("browsers", cleaner::Risk::Safe),
        ("act", cleaner::Risk::Safe),
        ("xcode", cleaner::Risk::Safe),
        ("logs", cleaner::Risk::Safe),
        ("huggingface", cleaner::Risk::Safe),
        ("pre-commit", cleaner::Risk::Safe),
        ("library-logs", cleaner::Risk::Safe),
        ("ollama", cleaner::Risk::Safe),
        ("device-support", cleaner::Risk::Safe),
        // Manual: user data, only cleaned when explicitly selected.
        ("downloads", cleaner::Risk::Manual),
        ("app-support", cleaner::Risk::Manual),
        ("library-caches", cleaner::Risk::Manual),
        ("orphan-containers", cleaner::Risk::Manual),
        ("project-artifacts", cleaner::Risk::Manual),
        ("retention", cleaner::Risk::Manual),
        ("python-toolchain", cleaner::Risk::Manual),
        ("zed-agents", cleaner::Risk::Manual),
        ("lmstudio", cleaner::Risk::Manual),
        ("aerials", cleaner::Risk::Manual),
        ("claude-vm", cleaner::Risk::Manual),
        ("code-webstorage", cleaner::Risk::Manual),
        ("onnx-models", cleaner::Risk::Manual),
        ("varfolders-clone", cleaner::Risk::Manual),
        // Risky: destructive or irreversible.
        ("ios-backup", cleaner::Risk::Risky),
        ("apfs-snapshot", cleaner::Risk::Risky),
        // colima clean removes ALL stopped VM disk data (containers, images,
        // volumes) — destructive and irreversible, so it must never run
        // unattended without explicit opt-in (see PBI 42).
        ("colima", cleaner::Risk::Risky),
        // Manual: user data, only cleaned when explicitly selected.
        ("vm-swap", cleaner::Risk::Manual),
        // Moderate: large or partially user-visible data.
        ("bun", cleaner::Risk::Moderate),
        ("go", cleaner::Risk::Moderate),
        ("pip", cleaner::Risk::Moderate),
        ("node-gyp", cleaner::Risk::Moderate),
        ("npm", cleaner::Risk::Moderate),
        ("yarn", cleaner::Risk::Moderate),
        ("pnpm", cleaner::Risk::Moderate),
        ("cargo", cleaner::Risk::Moderate),
        ("docker", cleaner::Risk::Moderate),
        ("orbstack", cleaner::Risk::Moderate),
        ("sccache", cleaner::Risk::Moderate),
        ("cocoapods", cleaner::Risk::Moderate),
        ("spm", cleaner::Risk::Moderate),
        ("conda", cleaner::Risk::Moderate),
        ("poetry", cleaner::Risk::Moderate),
        ("pipx", cleaner::Risk::Moderate),
        ("deno", cleaner::Risk::Moderate),
        ("dotnet", cleaner::Risk::Moderate),
        ("gem", cleaner::Risk::Moderate),
        ("bundle", cleaner::Risk::Moderate),
        ("rustup", cleaner::Risk::Moderate),
        ("simulator", cleaner::Risk::Moderate),
        ("gradle", cleaner::Risk::Moderate),
        ("jetbrains", cleaner::Risk::Moderate),
        ("vscode-extensions", cleaner::Risk::Moderate),
        ("maven", cleaner::Risk::Moderate),
        ("terraform", cleaner::Risk::Moderate),
        ("flutter", cleaner::Risk::Moderate),
        ("volta", cleaner::Risk::Moderate),
        ("sbt", cleaner::Risk::Moderate),
        ("tree-sitter", cleaner::Risk::Moderate),
        // PBI-83: the KNOWN_ENTRIES hint table as one target. Moderate on
        // purpose (never Safe): hint cleaning quits running apps and removes
        // their caches, so it never runs unattended.
        ("hints", cleaner::Risk::Moderate),
        // PBI 2026-12-02-01: Claude Code leftovers. Moderate on purpose
        // (never Safe): session recordings are user-visible data and the
        // session family is selection-only, so it never runs unattended.
        ("ai-agents", cleaner::Risk::Moderate),
    ];

    #[test]
    fn every_cleaner_has_expected_risk() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaners = all_cleaners(tmp.path(), &config::Config::default());
        for (name, risk) in RISK_EXPECTED {
            let c = cleaners
                .iter()
                .find(|c| c.name() == *name)
                .unwrap_or_else(|| panic!("RISK_EXPECTED has unregistered name: {name}"));
            assert_eq!(c.risk(), *risk, "risk mismatch for {name}");
        }
    }

    #[test]
    fn auto_clean_allowed_only_for_safe() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaners = all_cleaners(tmp.path(), &config::Config::default());
        for c in &cleaners {
            assert_eq!(
                c.auto_clean_allowed(),
                c.risk() == cleaner::Risk::Safe,
                "auto policy mismatch for {} (risk {:?})",
                c.name(),
                c.risk()
            );
        }
    }

    #[test]
    fn every_clean_target_is_registered_in_all_cleaners() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaners = all_cleaners(tmp.path(), &config::Config::default());
        let names = names_of(&cleaners);
        let missing: Vec<&str> = ALL_TARGETS
            .iter()
            .map(|(cli, _)| *cli)
            .filter(|cli| !NOT_SCANNED.contains(cli))
            .filter(|cli| !names.contains(cli))
            .collect();
        assert!(
            missing.is_empty(),
            "targets missing from all_cleaners: {missing:?}"
        );
    }

    #[test]
    fn clean_target_names_need_no_translation() {
        // Every CleanTarget CLI name must equal its Cleaner::name() directly:
        // no cleaner_name_for translation map may be needed anywhere.
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaners = all_cleaners(tmp.path(), &config::Config::default());
        let names = names_of(&cleaners);
        for (cli, _) in ALL_TARGETS.iter() {
            if NOT_SCANNED.contains(cli) {
                continue;
            }
            assert!(
                names.contains(cli),
                "CLI name {cli} has no cleaner with the same name; a translation hack would be needed"
            );
        }
    }

    #[test]
    fn standard_cleaners_follow_the_macro_table_order() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaners = standard_cleaners(tmp.path(), &config::Config::default());
        assert_eq!(cleaners.len(), SUPPORTED_TARGETS.len());
        for ((cli, _), c) in SUPPORTED_TARGETS.iter().zip(&cleaners) {
            assert_eq!(c.name(), *cli);
        }
    }

    #[test]
    fn core_cleaners_is_the_standard_special_union() {
        // Registry pin (PBI-82 Phase 4): the shared core registry is exactly
        // standard_cleaners + special_cleaners in table order, so
        // all_cleaners / clean_by_name / filter_support cannot drift from
        // each other (the drift that produced the caches TrashMode bug).
        let tmp = tempfile::TempDir::new().unwrap();
        let core = core_cleaners(tmp.path(), &config::Config::default());
        let mut expected = standard_cleaners(tmp.path(), &config::Config::default());
        expected.extend(special_cleaners(tmp.path(), &config::Config::default()));
        let core_names: Vec<&str> = core.iter().map(|c| c.name()).collect();
        let expected_names: Vec<&str> = expected.iter().map(|c| c.name()).collect();
        assert_eq!(core_names, expected_names);
    }

    #[test]
    fn caches_group_cleaners_match_the_marked_table_rows() {
        // PBI-82 Phase 2 pin: the `@group caches` markers on the
        // define_cleaners! table generate this membership. The `clean caches`
        // arm no longer hand-lists the 7 cleaners: renaming or unmarking a
        // row changes this set, and a new cache row marked `@group caches`
        // joins the batch automatically.
        let tmp = tempfile::TempDir::new().unwrap();
        let names = names_of(&caches_group_cleaners(
            tmp.path(),
            &config::Config::default(),
        ));
        assert_eq!(
            names,
            vec!["bun", "go", "pip", "node-gyp", "npm", "yarn", "pnpm"]
        );
    }

    #[test]
    fn standard_and_special_cleaners_do_not_overlap() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = config::Config::default();
        let standard = names_of(&standard_cleaners(tmp.path(), &cfg));
        let special = names_of(&special_cleaners(tmp.path(), &cfg));
        for s in &special {
            assert!(!standard.contains(s), "registered twice: {s}");
        }
    }

    #[test]
    fn only_safe_risk_targets_are_auto_clean_allowed() {
        // The single classification decides: Safe runs under --yes, everything
        // else is wrapped in ManualOnly. Irreversible cleaners (ios-backup,
        // apfs-snapshot, Risky) stay registered and scanned but never run
        // unattended.
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaners = all_cleaners(tmp.path(), &config::Config::default());
        for c in &cleaners {
            assert_eq!(
                c.auto_clean_allowed(),
                c.risk() == cleaner::Risk::Safe,
                "auto policy mismatch for {}",
                c.name()
            );
        }
        let names = names_of(&cleaners);
        for (name, risk) in RISK_EXPECTED {
            assert!(names.contains(name), "{name} must stay registered");
            let expected_allowed = *risk == cleaner::Risk::Safe;
            let c = cleaners.iter().find(|c| c.name() == *name).unwrap();
            assert_eq!(
                c.auto_clean_allowed(),
                expected_allowed,
                "auto policy for {name}"
            );
        }
    }

    #[test]
    fn destructive_targets_are_not_auto_clean_allowed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaners = all_cleaners(tmp.path(), &config::Config::default());
        for danger in [
            "docker",
            "orbstack",
            "npm",
            "yarn",
            "pnpm",
            "gem",
            "bundle",
            "conda",
            "poetry",
            "downloads",
            "vscode-extensions",
            "cargo",
            "rustup",
            "simulator",
            "maven",
            "sbt",
            // colima destroys ALL stopped VM disk data (PBI-42): it must not
            // be reachable from --yes either.
            "colima",
        ] {
            let c = cleaners.iter().find(|c| c.name() == danger).expect(danger);
            assert!(!c.auto_clean_allowed(), "{danger} must not run under --yes");
        }
    }

    #[test]
    fn config_exclude_removes_generated_targets() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = config::Config {
            exclude: vec!["docker".to_string(), "cocoapods".to_string()],
            ..config::Config::default()
        };
        let names = names_of(&all_cleaners(tmp.path(), &cfg));
        assert!(!names.contains(&"docker"));
        assert!(!names.contains(&"cocoapods"));
        assert!(names.contains(&"npm"));
    }

    #[test]
    fn orphan_containers_is_registered_but_not_auto_cleaned() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaners = all_cleaners(tmp.path(), &config::Config::default());
        assert!(names_of(&cleaners).contains(&"orphan-containers"));
        let c = cleaners
            .iter()
            .find(|c| c.name() == "orphan-containers")
            .unwrap();
        assert!(!c.auto_clean_allowed());
    }

    #[test]
    fn library_caches_is_registered_and_distinct_from_caches() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaners = all_cleaners(tmp.path(), &config::Config::default());
        assert!(names_of(&cleaners).contains(&"library-caches"));
        let c = cleaners
            .iter()
            .find(|c| c.name() == "library-caches")
            .unwrap();
        assert!(!c.auto_clean_allowed());
        let names: Vec<&str> = ALL_TARGETS.iter().map(|(n, _)| *n).collect();
        assert!(names.contains(&"library-caches"));
        assert!(names.contains(&"caches"));
        assert_eq!(
            CleanTarget::LibraryCaches { dry_run: true }.command_name(),
            "library-caches"
        );
        assert!(CleanTarget::LibraryCaches { dry_run: true }.dry_run());
    }

    #[test]
    fn app_support_is_registered_but_not_auto_cleaned() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaners = all_cleaners(tmp.path(), &config::Config::default());
        assert!(names_of(&cleaners).contains(&"app-support"));
        let c = cleaners.iter().find(|c| c.name() == "app-support").unwrap();
        assert!(!c.auto_clean_allowed());
    }

    #[test]
    fn managed_patterns_clean_targets_are_registered() {
        // Correspondence table test: every path the explorer marks as managed
        // must map to a target that actually exists in the registry.
        let registered: std::collections::HashSet<&str> =
            ALL_TARGETS.iter().map(|(n, _)| *n).collect();
        for pat in explorer::MANAGED_PATTERNS {
            assert!(
                registered.contains(pat.clean_target),
                "explorer pattern {} maps to unregistered clean target {:?}",
                pat.path_pattern,
                pat.clean_target
            );
        }
    }
    #[test]
    fn excluded_targets_are_registered_clean_targets() {
        // Correspondence table test: every cache dir in EXCLUDED_NAMES maps to
        // a registered clean target (single source of truth: the define_cleaners!
        // macro table in this file, which generates ALL_TARGETS).
        // EXCLUDED_PREFIXES also carries the "os-managed" marker, which is never
        // dispatched and checked separately.
        let registered: std::collections::HashSet<&str> =
            ALL_TARGETS.iter().map(|(n, _)| *n).collect();
        for (_, target) in cleaners::library_caches::EXCLUDED_NAMES {
            assert!(
                registered.contains(target),
                "cache dir excluded name maps to unregistered target {target:?}"
            );
        }
        for (prefix, target) in cleaners::library_caches::EXCLUDED_PREFIXES {
            if *target == "os-managed" {
                continue;
            }
            assert!(
                registered.contains(target),
                "cache dir excluded prefix {prefix} maps to unregistered target {target:?}"
            );
        }
        assert_eq!(
            cleaners::library_caches::excluded_by("CocoaPods"),
            Some("cocoapods")
        );
    }
}
