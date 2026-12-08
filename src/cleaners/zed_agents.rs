//! `zed-agents` cleaner (PBI 2026-12-06-05): Zed's external agent runtimes
//! under `~/Library/Application Support/Zed/external_agents/registry/`.
//!
//! One deletable unit is one vetted agent directory (`registry/<id>/`): it is
//! deleted only when every one of its process names probes `Stopped` with a
//! fresh pgrep right before the ledger write. `Running` and `Unknown` (pgrep
//! missing / spawn failure / timeout) are both fail-closed skips — the
//! deletion never happens under a live or unconfirmable agent.
//!
//! Deletions ride the shared seam (`crate::trash::delete_entries`), so scope
//! checks, `uchg` handling and the skip/fatal classification stay in
//! `trash.rs`/`safety.rs`. A symlinked agent leaf is refused before the seam.
//!
//! Vetted table, not config: a folder Zed adds tomorrow is reported as
//! unmanaged and skipped until a PR vets its process names (fail-closed,
//! never a blocklist). `icons/` and `registry.json` are always protected.
//!
//! # Real-device process survey (2026-12-07, author's machine)
//!
//! * Zed itself: `zed` (lowercase — `/Applications/Zed.app/Contents/MacOS/zed`;
//!   `pgrep -x Zed` does NOT match). Zed running does not hold agent dirs:
//!   each agent has its own server process, so the gate is per-agent.
//! * `opencode` / `opencode-v2`: the binary basename `opencode`
//!   (`.../registry/opencode/<ver>/opencode acp|serve`, observed live via
//!   `ps`). Both rows share the name — any live `opencode` (agent server,
//!   standalone TUI, `opencode-pty` daemon) holds both rows (safe direction).
//! * `claude-acp`: `claude-agent-acp` (registry `cmd`) plus the bundled
//!   `claude` binary seen in the version dir. No live process observed this
//!   session — re-survey against a running instance stays a follow-up task.
//! * `kilo`: `kilo` (registry `cmd` `./kilo`, native binary — high
//!   confidence; no live process observed — re-survey flagged).
//! * `antigravity-acp`: `agy_acp_server.par` (registry `cmd`). A `.par` may
//!   exec through an interpreter (comm truncation / `python` comm), so the
//!   row ALSO matches the full command line (`pgrep -f agy_acp_server`).
//!   Live re-survey flagged: if the interpreter comm differs, tighten here.
//! * Browser / other agent processes (Chrome `Google Chrome`, Edge
//!   `Microsoft Edge Helper`, …) are covered by the KNOWN_ENTRIES single
//!   names today; widening those rows to Helper/child names rides the same
//!   [`crate::hint::detector::running_state`] core and is a follow-up PR
//!   (that table lives in the forbidden `hint/apps.rs` for this PBI).
//!
//! npx/uvx-distributed agents (20 + 2 of the 46 registry entries) run as
//! `node`/`uvx` with the package on the command line: detecting those needs
//! the `LineContains` shape against the package name (same follow-up).

use crate::cleaner::{
    running_state_for, CleanOptions, CleanResult, Cleaner, ProcessName, RunningState, ScanResult,
    ScanStatus, SelectableItem,
};
use crate::command::CommandRunner;
use crate::format::{dir_size, format_bytes};
use crate::progress::ProgressReporter;
use anyhow::Result;
use std::path::{Path, PathBuf};

const NAME: &str = "zed-agents";

/// One vetted Zed external agent: the `registry/<id>/` directory plus every
/// process name that proves it live (binary basename, Helper / child names,
/// full-command-line substrings for interpreter-launched servers).
#[derive(Debug, Clone, Copy)]
pub struct ZedAgentTarget {
    /// `registry/<id>/` directory name. Also the selectable-item id.
    pub id: &'static str,
    /// Human-facing name for the scan / selection surfaces.
    pub display: &'static str,
    /// Process names proving the agent live; ANY match (or an Unknown
    /// probe) holds the directory.
    pub process_names: &'static [ProcessName<'static>],
}

/// The vetted agent table. One row per agent this cleaner may delete; an
/// unknown `registry/<id>/` folder is unmanaged (reported, skipped).
pub const ZED_AGENTS: &[ZedAgentTarget] = &[
    ZedAgentTarget {
        id: "antigravity-acp",
        display: "Antigravity ACP",
        process_names: &[
            ProcessName::Exact("agy_acp_server.par"),
            // The .par may exec through an interpreter (comm truncation):
            // match the command line as well. Live re-survey flagged.
            ProcessName::LineContains("agy_acp_server"),
        ],
    },
    ZedAgentTarget {
        id: "claude-acp",
        display: "Claude ACP",
        process_names: &[
            ProcessName::Exact("claude-agent-acp"),
            ProcessName::Exact("claude"),
        ],
    },
    ZedAgentTarget {
        id: "kilo",
        display: "Kilo",
        process_names: &[ProcessName::Exact("kilo")],
    },
    ZedAgentTarget {
        id: "opencode",
        display: "OpenCode",
        // Shared with opencode-v2 (same binary): any live opencode holds
        // both rows — the safe direction for a shared server binary.
        process_names: &[ProcessName::Exact("opencode")],
    },
    ZedAgentTarget {
        id: "opencode-v2",
        display: "OpenCode v2",
        process_names: &[ProcessName::Exact("opencode")],
    },
];

/// `registry/` children that are never candidates, whatever they are.
pub(crate) const PROTECTED_NAMES: &[&str] = &["icons", "registry.json"];

fn registry_dir(home: &Path) -> PathBuf {
    home.join("Library/Application Support/Zed/external_agents/registry")
}

/// One inspected agent directory: the fresh probe state plus the size the
/// plan displays (the ledger re-derives freed bytes at delete time).
struct AgentView {
    target: &'static ZedAgentTarget,
    path: PathBuf,
    size: u64,
    state: RunningState,
}

pub struct ZedAgentsCleaner {
    home: PathBuf,
    runner: Box<dyn CommandRunner>,
    /// The agent table this cleaner walks: [`ZED_AGENTS`] in production.
    /// Tests swap in synthetic rows (never-installed ids, multi-name and
    /// Unknown probes) without touching the vetted table.
    agents: &'static [ZedAgentTarget],
}

impl ZedAgentsCleaner {
    pub fn new(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self {
            home: home.to_path_buf(),
            runner,
            agents: ZED_AGENTS,
        }
    }

    #[cfg(test)]
    fn with_agents(mut self, agents: &'static [ZedAgentTarget]) -> Self {
        self.agents = agents;
        self
    }

    /// Inspects every vetted agent directory plus the unmanaged leftovers:
    /// `(known views, unmanaged names)`. The probe runs fresh on every call
    /// (measure-at-delete-time); `detect` and the selection surfaces share
    /// it so they can never disagree about what is installed.
    fn inspect(&self) -> (Vec<AgentView>, Vec<String>) {
        let registry = registry_dir(&self.home);
        let Ok(entries) = std::fs::read_dir(&registry) else {
            return (Vec::new(), Vec::new());
        };
        let present: std::collections::HashMap<String, PathBuf> = entries
            .flatten()
            .map(|e| (e.file_name().to_string_lossy().to_string(), e.path()))
            .collect();
        let mut views = Vec::new();
        for target in self.agents {
            let Some(path) = present.get(target.id) else {
                continue;
            };
            if !path.is_dir() {
                continue;
            }
            // Size the link itself, never its target: walking an untrusted
            // symlink target for a display number is I/O outside the
            // registry (the deletion seam refuses the link anyway).
            let is_link = std::fs::symlink_metadata(path)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(true);
            views.push(AgentView {
                target,
                path: path.clone(),
                size: if is_link { 0 } else { dir_size(path) },
                state: running_state_for(target.process_names, self.runner.as_ref()),
            });
        }
        views.sort_by_key(|v| std::cmp::Reverse(v.size));
        let mut unmanaged: Vec<String> = present
            .keys()
            .filter(|n| {
                !self.agents.iter().any(|t| t.id == n.as_str())
                    && !PROTECTED_NAMES.contains(&n.as_str())
            })
            .cloned()
            .collect();
        unmanaged.sort();
        (views, unmanaged)
    }

    /// The deletion plan for the selected views: `(deletable items, skips)`.
    /// Running and Unknown agents are skips (fail-closed); a symlinked leaf
    /// is refused before the seam.
    fn plan(
        &self,
        views: &[AgentView],
        unmanaged: &[String],
    ) -> (Vec<(PathBuf, u64)>, Vec<String>) {
        let mut items = Vec::new();
        let mut skips = Vec::new();
        for view in views {
            match view.state {
                RunningState::Stopped => {
                    let is_link = std::fs::symlink_metadata(&view.path)
                        .map(|m| m.file_type().is_symlink())
                        .unwrap_or(true);
                    if is_link {
                        skips.push(format!(
                            "{} is a symlink or cannot be inspected — skipping",
                            view.target.display
                        ));
                    } else {
                        items.push((view.path.clone(), dir_size(&view.path)));
                    }
                }
                RunningState::Running => skips.push(format!(
                    "{} is running — skipping (its agent process is live)",
                    view.target.display
                )),
                RunningState::Unknown => skips.push(format!(
                    "{} cannot be process-checked (pgrep Unknown) — skipping",
                    view.target.display
                )),
            }
        }
        for name in unmanaged {
            skips.push(format!(
                "{name} is not in the vetted agent table — skipping (unmanaged)"
            ));
        }
        (items, skips)
    }
}

impl Cleaner for ZedAgentsCleaner {
    fn name(&self) -> &'static str {
        NAME
    }

    /// Manual: agent runtimes belong to the live desktop. Only stopped
    /// agents are ever deleted, but the target still needs an explicit
    /// selection — never an unattended default (not even with the
    /// include-manual opt-in).
    fn risk(&self) -> crate::cleaner::Risk {
        crate::cleaner::Risk::Manual
    }

    /// False by design: the clean path never quits anything — a running or
    /// unconfirmable agent is skipped, not quit. (The registry-driven
    /// unattended runs still exclude this target on its Moderate risk.)
    fn quits_running_apps(&self) -> bool {
        false
    }

    fn detect(&self) -> ScanResult {
        let (views, _) = self.inspect();
        if views.is_empty() {
            return ScanResult::new(NAME, ScanStatus::NotFound);
        }
        let total: u64 = views.iter().map(|v| v.size).sum();
        let mut r = ScanResult::new(
            NAME,
            if total > 0 {
                ScanStatus::Pruneable(total)
            } else {
                ScanStatus::Clean
            },
        );
        if crate::context::is_verbose() {
            r = r.with_target(registry_dir(&self.home).to_string_lossy().to_string());
        }
        r
    }

    fn sub_targets(&self) -> Vec<(&'static str, u64)> {
        // The xcode precedent: display name + scanned bytes for the TUI /
        // `--sub`-style selection surfaces.
        self.inspect()
            .0
            .into_iter()
            .map(|v| (v.target.display, v.size))
            .collect()
    }

    fn supports_item_selection(&self) -> bool {
        true
    }

    fn selectable_items(&self) -> Result<Vec<SelectableItem>> {
        Ok(self
            .inspect()
            .0
            .into_iter()
            .map(|v| {
                let stopped = v.state.is_proven_stopped();
                SelectableItem {
                    id: v.target.id.to_string(),
                    label: v.target.display.to_string(),
                    detail: Some(format!("zed-agents/{}", v.target.id)),
                    size_bytes: Some(v.size),
                    default_selected: stopped,
                    running: !stopped,
                    warning: match v.state {
                        RunningState::Running => Some(format!(
                            "{} は実行中です（スキップされます）",
                            v.target.display
                        )),
                        RunningState::Unknown => Some(format!(
                            "{} の稼働確認ができませんでした（pgrep失敗：安全のためスキップします）",
                            v.target.display
                        )),
                        RunningState::Stopped => None,
                    },
                }
            })
            .collect())
    }

    /// No confirmations: nothing is ever quit — running agents are skipped,
    /// so there is no quit to confirm.
    fn web_confirmations(
        &self,
        _selected_items: Option<&[String]>,
        _sub: Option<&str>,
    ) -> Vec<crate::cleaner::ConfirmationRequirement> {
        vec![]
    }

    fn clean(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        opts: &CleanOptions,
    ) -> Result<CleanResult> {
        let (views, unmanaged) = self.inspect();
        let selected: Vec<AgentView> = match &opts.selected_items {
            Some(ids) => views
                .into_iter()
                .filter(|v| ids.iter().any(|id| id == v.target.id))
                .collect(),
            None => views,
        };
        // Unmanaged leftovers are reported only on a whole-target run: a
        // per-item selection names vetted ids, and an unknown id matches
        // nothing (fail-closed empty result, never an error).
        let unmanaged_refs: Vec<String> = if opts.selected_items.is_none() {
            unmanaged
        } else {
            Vec::new()
        };
        let (items, skip_reasons) = self.plan(&selected, &unmanaged_refs);

        if dry_run {
            for (path, size) in &items {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                eprintln!(
                    "[dry-run] would remove: zed-agents/{name} ({})",
                    format_bytes(*size)
                );
            }
            for reason in &skip_reasons {
                eprintln!("[dry-run] would skip: {reason}");
            }
            let mut result = crate::trash::planned_result(
                NAME,
                &items,
                opts.trash_mode == crate::trash::TrashMode::Trash,
            );
            result.skipped = skip_reasons
                .into_iter()
                .map(|reason| crate::cleaner::SkippedEntry {
                    path: registry_dir(&self.home),
                    reason: crate::cleaner::SkipCause::Planned(reason),
                })
                .collect();
            return Ok(result);
        }

        let mut result = crate::trash::delete_entries(
            NAME,
            self.runner.as_ref(),
            reporter,
            opts.trash_mode,
            &items,
        );
        result
            .skipped
            .extend(
                skip_reasons
                    .into_iter()
                    .map(|reason| crate::cleaner::SkippedEntry {
                        path: registry_dir(&self.home),
                        reason: crate::cleaner::SkipCause::Reason(reason),
                    }),
            );
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cleaner::Cleaner;
    use crate::command::CommandRunner;
    use std::os::unix::process::ExitStatusExt;

    /// pgrep fixture with per-program-name behavior: names in `running`
    /// exit 0 on `-x`, substrings in `line_running` match on `-f`, names in
    /// `failing` are spawn errors; everything else exits 1. Records every
    /// call for the ledger-pin tests. `Clone` shares the call log, so the
    /// test keeps a watcher while the cleaner owns the runner.
    #[derive(Clone)]
    struct ProbeRunner {
        running: Vec<String>,
        line_running: Vec<String>,
        failing: Vec<String>,
        calls: CallLog,
    }

    /// Shared call log: clones observe the same commands (the cleaner owns
    /// the runner, the test keeps a watcher for its recordings).
    type CallLog = std::sync::Arc<std::sync::Mutex<Vec<(String, Vec<String>)>>>;

    impl ProbeRunner {
        fn new(running: &[&str], line_running: &[&str], failing: &[&str]) -> Self {
            Self {
                running: running.iter().map(|s| s.to_string()).collect(),
                line_running: line_running.iter().map(|s| s.to_string()).collect(),
                failing: failing.iter().map(|s| s.to_string()).collect(),
                calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            }
        }

        fn pgrep_calls(&self) -> Vec<(String, Vec<String>)> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(p, _)| p == "pgrep")
                .cloned()
                .collect()
        }
    }

    impl CommandRunner for ProbeRunner {
        fn run(&self, program: &str, args: &[&str]) -> anyhow::Result<std::process::Output> {
            self.calls.lock().unwrap().push((
                program.to_string(),
                args.iter().map(|s| s.to_string()).collect(),
            ));
            if self
                .failing
                .iter()
                .any(|f| program == f || args.contains(&f.as_str()))
            {
                anyhow::bail!("failed to spawn `{program}`: No such file or directory");
            }
            let matched = match program {
                "pgrep" if args.first() == Some(&"-x") => {
                    let name = args.last().copied().unwrap_or("");
                    self.running.iter().any(|r| r == name)
                }
                "pgrep" => {
                    let pat = args.last().copied().unwrap_or("");
                    self.line_running.iter().any(|r| r == pat)
                }
                _ => false,
            };
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(if matched { 0 } else { 256 }),
                stdout: vec![],
                stderr: vec![],
            })
        }

        fn exists(&self, program: &str) -> bool {
            !self.failing.iter().any(|f| f == program)
        }
    }

    static TWO_AGENTS: &[ZedAgentTarget] = &[
        ZedAgentTarget {
            id: "opencode",
            display: "OpenCode",
            process_names: &[ProcessName::Exact("opencode")],
        },
        ZedAgentTarget {
            id: "kilo",
            display: "Kilo",
            process_names: &[ProcessName::Exact("kilo")],
        },
    ];

    static PAR_AGENT: &[ZedAgentTarget] = &[ZedAgentTarget {
        id: "antigravity-acp",
        display: "Antigravity ACP",
        process_names: &[
            ProcessName::Exact("agy_acp_server.par"),
            ProcessName::LineContains("agy_acp_server"),
        ],
    }];

    /// Creates `registry/<id>/` with a 1 MB file (a multiple of the APFS
    /// page, so `dir_size` measures it exactly).
    fn make_agent_dir(home: &Path, id: &str) -> PathBuf {
        let dir = registry_dir(home).join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("data.bin"), vec![0u8; 1_048_576]).unwrap();
        dir
    }

    fn permanent_opts() -> CleanOptions {
        CleanOptions {
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        }
    }

    #[test]
    fn pins_name_risk_and_never_quits() {
        // Registry pins: 1 cleaner = 1 name, Manual (never unattended,
        // not even with the include-manual opt-in), and the clean path
        // never quits apps (it skips running ones instead).
        let tmp = tempfile::tempdir().unwrap();
        let c = ZedAgentsCleaner::new(tmp.path(), Box::new(ProbeRunner::new(&[], &[], &[])));
        assert_eq!(c.name(), "zed-agents");
        assert_eq!(c.risk(), crate::cleaner::Risk::Manual);
        assert!(!c.auto_clean_allowed(), "Manual never runs unattended");
        assert!(
            !c.quits_running_apps(),
            "the clean path skips running agents instead of quitting them"
        );
        assert!(!c.interactive_gated());
    }

    #[test]
    fn detect_reports_not_found_without_the_registry() {
        let tmp = tempfile::tempdir().unwrap();
        let c = ZedAgentsCleaner::new(tmp.path(), Box::new(ProbeRunner::new(&[], &[], &[])));
        assert!(matches!(
            c.detect().status,
            crate::cleaner::ScanStatus::NotFound
        ));
        // Unknown folders alone are not candidates either.
        std::fs::create_dir_all(registry_dir(tmp.path()).join("future-agent")).unwrap();
        assert!(matches!(
            c.detect().status,
            crate::cleaner::ScanStatus::NotFound
        ));
    }

    #[test]
    fn detect_aggregates_installed_agents_as_pruneable() {
        let tmp = tempfile::tempdir().unwrap();
        make_agent_dir(tmp.path(), "opencode");
        make_agent_dir(tmp.path(), "kilo");
        let c = ZedAgentsCleaner::new(tmp.path(), Box::new(ProbeRunner::new(&[], &[], &[])))
            .with_agents(TWO_AGENTS);
        assert!(
            matches!(c.detect().status, crate::cleaner::ScanStatus::Pruneable(_)),
            "installed agents must scan as pruneable"
        );
        assert_eq!(
            c.detect().bytes_for_test(),
            2 * 1_048_576,
            "detect must sum both agent dirs"
        );
    }

    #[test]
    fn running_agent_survives_while_stopped_agent_is_deleted() {
        // The BDD core: a running agent is skipped (its dir survives), the
        // stopped one is deleted.
        let tmp = tempfile::tempdir().unwrap();
        let running_dir = make_agent_dir(tmp.path(), "opencode");
        let stopped_dir = make_agent_dir(tmp.path(), "kilo");
        let runner = ProbeRunner::new(&["opencode"], &[], &[]);
        let watcher = runner.clone();
        let c = ZedAgentsCleaner::new(tmp.path(), Box::new(runner)).with_agents(TWO_AGENTS);

        let result = c
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &permanent_opts(),
            )
            .expect("clean must succeed");
        assert_eq!(result.name, "zed-agents");
        assert_eq!(result.bytes_freed, 1_048_576);
        assert!(running_dir.exists(), "the running agent must survive");
        assert!(!stopped_dir.exists(), "the stopped agent must be deleted");
        assert_eq!(result.skipped.len(), 1);
        assert!(
            result.skipped[0].reason.to_string().contains("running"),
            "the skip must name the running state, got: {}",
            result.skipped[0].reason
        );
        // Ledger-direct final probes: exactly one pgrep per agent, no
        // re-probing, no osascript/open round-trip.
        assert_eq!(
            watcher.pgrep_calls().len(),
            2,
            "one fresh pgrep per agent, got: {:?}",
            watcher.pgrep_calls()
        );
    }

    #[test]
    fn unknown_probe_skips_with_its_own_warning() {
        // Fail-closed: a pgrep outage deletes nothing and warns distinctly
        // (not as "running", not as "stopped").
        let tmp = tempfile::tempdir().unwrap();
        let dir = make_agent_dir(tmp.path(), "opencode");
        let c = ZedAgentsCleaner::new(tmp.path(), Box::new(ProbeRunner::new(&[], &[], &["pgrep"])))
            .with_agents(TWO_AGENTS);

        let result = c
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &permanent_opts(),
            )
            .expect("an Unknown clean is a skip, not an error");
        assert_eq!(result.bytes_freed, 0);
        assert!(dir.exists(), "Unknown must never delete");
        assert_eq!(result.skipped.len(), 1);
        assert!(
            result.skipped[0].reason.to_string().contains("Unknown"),
            "the skip must name the Unknown state, got: {}",
            result.skipped[0].reason
        );
        assert_eq!(result.exit_code(), 1);

        let items = c.selectable_items().unwrap();
        let item = items.iter().find(|i| i.id == "opencode").unwrap();
        assert!(item.running, "Unknown fails closed on the running flag");
        assert!(
            item.warning.as_deref().unwrap().contains("pgrep"),
            "the selection warning must name the probe failure, got: {:?}",
            item.warning
        );
    }

    #[test]
    fn unmanaged_and_protected_names_are_never_candidates() {
        let tmp = tempfile::tempdir().unwrap();
        make_agent_dir(tmp.path(), "opencode");
        std::fs::create_dir_all(registry_dir(tmp.path()).join("future-agent")).unwrap();
        std::fs::write(
            registry_dir(tmp.path()).join("future-agent/data.bin"),
            vec![0u8; 1_048_576],
        )
        .unwrap();
        std::fs::create_dir_all(registry_dir(tmp.path()).join("icons")).unwrap();
        std::fs::write(registry_dir(tmp.path()).join("registry.json"), b"{}").unwrap();
        let c = ZedAgentsCleaner::new(tmp.path(), Box::new(ProbeRunner::new(&[], &[], &[])))
            .with_agents(TWO_AGENTS);

        let result = c
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &permanent_opts(),
            )
            .expect("clean must succeed");
        assert!(
            registry_dir(tmp.path()).join("future-agent").exists(),
            "an unvetted folder must survive"
        );
        assert!(
            registry_dir(tmp.path()).join("icons").exists()
                && registry_dir(tmp.path()).join("registry.json").exists(),
            "protected names must survive"
        );
        assert!(
            result.skipped.iter().any(|s| s
                .reason
                .to_string()
                .contains("not in the vetted agent table")),
            "the unmanaged folder must be reported"
        );
        assert!(
            !result
                .skipped
                .iter()
                .any(|s| s.reason.to_string().contains("icons")),
            "protected names are not candidates at all, not even skips"
        );
    }

    #[test]
    fn symlinked_agent_leaf_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("data.bin"), vec![0u8; 1_048_576]).unwrap();
        std::fs::create_dir_all(registry_dir(tmp.path())).unwrap();
        std::os::unix::fs::symlink(&outside, registry_dir(tmp.path()).join("opencode")).unwrap();
        // read_dir finds the name; is_dir follows the link — the probe sees
        // it, the plan refuses it before the seam. Sizing must not walk
        // the link target either: the view carries 0.
        let c = ZedAgentsCleaner::new(tmp.path(), Box::new(ProbeRunner::new(&[], &[], &[])))
            .with_agents(TWO_AGENTS);
        let (views, _) = c.inspect();
        let view = views
            .iter()
            .find(|v| v.target.id == "opencode")
            .expect("the linked leaf is still inspected");
        assert_eq!(
            view.size, 0,
            "a symlinked leaf must not be sized by walking its target"
        );
        let result = c
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &permanent_opts(),
            )
            .expect("a refused leaf is a skip, not an error");
        assert_eq!(result.bytes_freed, 0);
        assert!(
            result
                .skipped
                .iter()
                .any(|s| s.reason.to_string().contains("symlink")),
            "the symlink refusal must be reported"
        );
    }

    #[test]
    fn line_contains_match_holds_the_par_agent() {
        // antigravity-acp may exec through an interpreter: the -x name
        // misses, the -f command-line substring holds it (fail-closed).
        let tmp = tempfile::tempdir().unwrap();
        let dir = make_agent_dir(tmp.path(), "antigravity-acp");
        let runner = ProbeRunner::new(&[], &["agy_acp_server"], &[]);
        let watcher = runner.clone();
        let c = ZedAgentsCleaner::new(tmp.path(), Box::new(runner)).with_agents(PAR_AGENT);
        let result = c
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &permanent_opts(),
            )
            .expect("clean must succeed");
        assert!(dir.exists(), "the live .par agent must survive");
        assert_eq!(result.bytes_freed, 0);
        let calls = watcher.pgrep_calls();
        assert!(
            calls
                .iter()
                .any(|(_, a)| a.first().map(|f| f == "-f").unwrap_or(false)),
            "the command-line probe must run, got: {calls:?}"
        );
    }

    #[test]
    fn selected_items_scope_to_named_ids_and_ignore_unknown_ids() {
        let tmp = tempfile::tempdir().unwrap();
        let running_dir = make_agent_dir(tmp.path(), "opencode");
        let stopped_dir = make_agent_dir(tmp.path(), "kilo");
        let c = ZedAgentsCleaner::new(
            tmp.path(),
            Box::new(ProbeRunner::new(&["opencode"], &[], &[])),
        )
        .with_agents(TWO_AGENTS);
        let opts = CleanOptions {
            trash_mode: crate::trash::TrashMode::Permanent,
            selected_items: Some(vec!["kilo".to_string(), "no-such-agent".to_string()]),
            ..Default::default()
        };
        let result = c
            .clean(false, &crate::progress::DeepSuppressReporter, &opts)
            .expect("clean must succeed");
        assert!(!stopped_dir.exists(), "the selected agent must be deleted");
        assert!(running_dir.exists(), "the unselected agent must survive");
        assert!(
            result.skipped.is_empty(),
            "an unknown id matches nothing (fail-closed empty)"
        );

        // The dry run deletes nothing and plans honestly (deletions +
        // planned skips, never a bare byte sum).
        let dry_dir = make_agent_dir(tmp.path(), "kilo");
        let dry = c
            .clean(
                true,
                &crate::progress::DeepSuppressReporter,
                &permanent_opts(),
            )
            .expect("dry run must succeed");
        assert!(dry_dir.exists() && running_dir.exists());
        assert_eq!(dry.bytes_freed, 1_048_576);
        assert_eq!(dry.skipped.len(), 1);
        assert!(dry.skipped[0].reason.is_planned());
    }

    #[test]
    fn vetted_ids_are_unique_and_match_filesystem_names() {
        // The join key of the whole target: the id IS the registry folder
        // name, so a duplicate or an id with a path separator would bind the
        // wrong row. Never representable in the first place.
        let mut seen = std::collections::HashSet::new();
        for t in ZED_AGENTS {
            assert!(seen.insert(t.id), "duplicated zed agent id: {}", t.id);
            assert!(
                !t.id.contains('/') && !t.id.is_empty(),
                "agent id must be a bare folder name, got: {:?}",
                t.id
            );
            assert!(
                !t.process_names.is_empty(),
                "agent {} must name at least one process",
                t.id
            );
        }
    }
}
