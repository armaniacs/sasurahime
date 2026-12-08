use crate::command::CommandRunner;
use crate::format::dir_size;
use std::path::Path;

use super::{apps, base_path, ProcessHint};

/// The legacy bool projection, kept for the sibling surfaces that cannot
/// change in this PBI (`library_caches::mark_running`,
/// `app_support::{running_apps, quit_gate}`, the web snapshot): `false`
/// when the probe fails.
///
/// Owned flows (this module's `collect_hints`, `hint/cleaner`,
/// `cleaners/zed_agents`) MUST NOT use this — they use the 3-valued
/// [`crate::cleaner::running_state`] core with the fail-closed mapping
/// (`Unknown` → treated as running → skip + warn). Flipping this shared
/// projection to fail-closed is a cross-PBI follow-up: it needs the two
/// fail-open pins updated alongside it
/// (`library_caches::tests::mark_running_false_when_pgrep_unavailable`,
/// `web::api::snapshot::tests::refresh_snapshot_lists_hint_apps_above_threshold`).
pub(crate) fn is_running(process_name: &str, runner: &dyn CommandRunner) -> bool {
    runner
        .run("pgrep", &["-x", process_name])
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Collect hints for known applications whose cache size exceeds the threshold.
pub fn collect_hints(home: &Path, runner: &dyn CommandRunner) -> Vec<ProcessHint> {
    let mut hints: Vec<ProcessHint> = apps::KNOWN_ENTRIES
        .iter()
        .filter(|e| !e.skip)
        .filter_map(|entry| {
            let base = base_path(home, entry.base_dir);
            // Same metric as scan and explore (`format::dir_size`): one size
            // standard everywhere, no `du` round-trip or dual accounting.
            let size_bytes: u64 = entry
                .path_suffixes
                .iter()
                .map(|s| dir_size(&base.join(s)))
                .sum();
            if size_bytes <= entry.threshold_bytes {
                return None;
            }
            // Legacy mapping (PBI 2026-12-06-05 scoping): a failed probe
            // reports false here. The web snapshot (`web/api/snapshot`,
            // forbidden in this PBI) pins that contract with a
            // pgrep-bailing mock runner, so the fail-closed mapping lives at
            // clean time (`static_sub_hint`, `quit_app_and_wait`, the
            // no-quit-app guard) where no forbidden pin constrains it — the
            // display may under-report Unknown as idle, but the deletion
            // never proceeds under it. Flipping this display mapping is the
            // same cross-PBI follow-up as `is_running`.
            let running = entry
                .process_name
                .map(|name| is_running(name, runner))
                .unwrap_or(false);
            Some(ProcessHint {
                entry,
                size_bytes,
                running,
            })
        })
        .collect();

    hints.sort_by_key(|h| std::cmp::Reverse(h.size_bytes));
    hints.truncate(5);
    hints
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cleaner::{running_state, RunningState};
    use crate::command::CommandRunner;
    use std::os::unix::process::ExitStatusExt;

    /// pgrep fixture: names in `running` exit 0, names in `failing` are a
    /// spawn error (pgrep missing / PATH broken), names in `error_exit`
    /// exit 2 (pgrep usage/internal error — proves nothing), everything
    /// else exits 1.
    struct ProbeRunner {
        running: Vec<String>,
        failing: Vec<String>,
        error_exit: Vec<String>,
    }

    impl CommandRunner for ProbeRunner {
        fn run(&self, program: &str, args: &[&str]) -> anyhow::Result<std::process::Output> {
            assert_eq!(program, "pgrep");
            let name = args.last().copied().unwrap_or("");
            if self.failing.iter().any(|f| f == name) {
                anyhow::bail!("failed to spawn `pgrep`: No such file or directory");
            }
            let code = if self.running.iter().any(|r| r == name) {
                0
            } else if self.error_exit.iter().any(|r| r == name) {
                2 << 8
            } else {
                256
            };
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(code),
                stdout: vec![],
                stderr: vec![],
            })
        }

        fn exists(&self, _: &str) -> bool {
            true
        }
    }

    #[test]
    fn running_state_reports_running_for_a_live_process() {
        let runner = ProbeRunner {
            running: vec!["Code".to_string()],
            failing: vec![],
            error_exit: vec![],
        };
        assert_eq!(running_state(&["Code"], &runner), RunningState::Running);
    }

    #[test]
    fn running_state_matches_any_of_several_names() {
        // Multi-name core (PBI 2026-12-06-05): the body name, a Helper name,
        // a child-process name — any live match is Running.
        let runner = ProbeRunner {
            running: vec!["claude-agent-acp".to_string()],
            failing: vec![],
            error_exit: vec![],
        };
        assert_eq!(
            running_state(&["claude-agent-acp", "claude"], &runner),
            RunningState::Running
        );
        assert_eq!(
            running_state(&["Code", "Code Helper"], &runner),
            RunningState::Stopped
        );
    }

    #[test]
    fn running_state_is_unknown_when_the_probe_fails() {
        // Fail-closed: a pgrep spawn failure is Unknown, never Stopped.
        let runner = ProbeRunner {
            running: vec![],
            failing: vec!["Code".to_string()],
            error_exit: vec![],
        };
        assert_eq!(running_state(&["Code"], &runner), RunningState::Unknown);
    }

    #[test]
    fn running_state_prefers_a_live_match_over_a_failed_probe() {
        // One name provably running answers the question even when a
        // sibling probe fails: the guard outcome (skip) is identical, but
        // the state stays truthful for the warning text.
        let runner = ProbeRunner {
            running: vec!["a".to_string()],
            failing: vec!["b".to_string()],
            error_exit: vec![],
        };
        assert_eq!(running_state(&["a", "b"], &runner), RunningState::Running);
        assert_eq!(running_state(&["b", "c"], &runner), RunningState::Unknown);
    }

    #[test]
    fn running_state_is_unknown_when_pgrep_exits_error() {
        // pgrep exit 2 (usage/internal error) proves nothing about
        // liveness: it is Unknown, never "proven absent".
        let runner = ProbeRunner {
            running: vec![],
            failing: vec![],
            error_exit: vec!["Code".to_string()],
        };
        assert_eq!(running_state(&["Code"], &runner), RunningState::Unknown);
    }

    #[test]
    fn running_state_with_no_names_is_stopped() {
        // The process-name-less entry shape: nothing to look for.
        let runner = ProbeRunner {
            running: vec![],
            failing: vec![],
            error_exit: vec![],
        };
        assert_eq!(running_state(&[], &runner), RunningState::Stopped);
    }

    #[test]
    fn is_running_keeps_the_legacy_projection_for_sibling_surfaces() {
        // `is_running` is the legacy bool contract the sibling surfaces
        // (library-caches, app-support, web snapshot) still depend on: a
        // failed probe reports false. Owned flows use the 3-valued
        // `running_state` core with the fail-closed mapping instead — the
        // cross-PBI follow-up flips this projection together with the two
        // fail-open pins named on `is_running`.
        let stopped = ProbeRunner {
            running: vec![],
            failing: vec![],
            error_exit: vec![],
        };
        assert!(!is_running("Code", &stopped));
        let running = ProbeRunner {
            running: vec!["Code".to_string()],
            failing: vec![],
            error_exit: vec![],
        };
        assert!(is_running("Code", &running));
        let unknown = ProbeRunner {
            running: vec![],
            failing: vec!["Code".to_string()],
            error_exit: vec![],
        };
        assert!(
            !is_running("Code", &unknown),
            "legacy contract: a failed probe reports false here (owned flows fail closed via running_state)"
        );
    }
}
