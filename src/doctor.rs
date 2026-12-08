use std::path::Path;

use crate::command::SystemCommandRunner;

/// Paths that macOS Full Disk Access (FDA) gates. `read_dir` on each is the
/// probe: the result is only whether the directory can be listed, never what
/// it contains. Paths relative to HOME.
pub const PROTECTED_PATHS: &[&str] = &[
    "Library/Mail",
    "Library/Application Support/MobileSync/Backup",
    ".Trash",
];

/// Outcome of probing one protected path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProbeOutcome {
    /// `read_dir` succeeded: no problem.
    Readable,
    /// `read_dir` failed with `PermissionDenied`: FDA is missing.
    Denied,
    /// The path does not exist: the user does not use it, never a problem.
    Missing,
}

impl ProbeOutcome {
    pub(crate) fn from_error_kind(kind: std::io::ErrorKind) -> Self {
        match kind {
            std::io::ErrorKind::PermissionDenied => ProbeOutcome::Denied,
            _ => ProbeOutcome::Missing,
        }
    }
}

pub(crate) struct Probe {
    /// Path relative to HOME, for display.
    pub display: &'static str,
    pub outcome: ProbeOutcome,
}

/// Probes every protected path with `read_dir` and aggregates the results.
/// Non-existent paths are `Missing`, not problems.
pub(crate) fn probe(home: &Path) -> Vec<Probe> {
    PROTECTED_PATHS
        .iter()
        .map(|rel| {
            let outcome = match std::fs::read_dir(home.join(rel)) {
                Ok(_) => ProbeOutcome::Readable,
                Err(e) => ProbeOutcome::from_error_kind(e.kind()),
            };
            Probe {
                display: rel,
                outcome,
            }
        })
        .collect()
}

/// Paths that could not be read because Full Disk Access is missing.
/// Shared by `doctor` and the scan note.
pub(crate) fn denied_paths(home: &Path) -> Vec<&'static str> {
    probe(home)
        .into_iter()
        .filter(|p| p.outcome == ProbeOutcome::Denied)
        .map(|p| p.display)
        .collect()
}

/// The pgrep availability verdict (PBI 2026-12-06-05): every running guard
/// in the codebase probes through `pgrep` (`hint/detector`,
/// `cleaners/zed_agents`, `xcode`), and a missing/broken pgrep fails
/// closed to `Unknown` (skip + warn) instead of deleting under a live app.
/// `None` means process detection works; `Some` is the warning to show.
///
/// The unit under test is this pure mapping; `run` feeds it with the
/// no-match probe (`pgrep_usable`), which spawns exactly one search for
/// an impossible name — the check itself can never hang or match
/// anything, and the 30s `command.rs` timeout that bounds every real
/// probe surfaces as `Unknown` at each call site, never here).
pub(crate) fn pgrep_report(pgrep_available: bool) -> Option<&'static str> {
    if pgrep_available {
        None
    } else {
        Some(
            "pgrep is not available on PATH: running-process checks fail closed \
             to Unknown (running agents and app caches are skipped, never deleted). \
             Install procps / fix PATH, then run `sasurahime doctor` again.",
        )
    }
}

/// Runs a no-match probe: `pgrep -x` against a name that cannot exist
/// must exit 1. Presence on PATH is not enough — a pgrep that cannot
/// spawn or answer would silently turn every running guard Unknown, so
/// `doctor` verifies the probe actually works. Read-only and fast: the
/// query matches nothing by construction.
pub(crate) fn pgrep_usable(runner: &dyn crate::command::CommandRunner) -> bool {
    if !runner.exists("pgrep") {
        return false;
    }
    matches!(
        runner.run("pgrep", &["-x", "sasurahime-no-such-process-7f3a"]),
        Ok(out) if out.status.code() == Some(1)
    )
}

/// Runs the `doctor` subcommand: reports protected paths that Full Disk
/// Access gates, with granting instructions, plus the pgrep availability
/// the process guards depend on. Informational only: never changes any
/// configuration.
pub fn run(home: &Path) {
    println!("Checking Full Disk Access (FDA)...");

    let denied = denied_paths(home);

    println!("\nChecking process detection (pgrep)...");
    let pgrep_warning = pgrep_report(pgrep_usable(&SystemCommandRunner));
    match &pgrep_warning {
        None => println!("pgrep is available."),
        Some(w) => println!("Warning: {w}"),
    }

    if denied.is_empty() && pgrep_warning.is_none() {
        println!("No problems found: all protected paths are readable.");
        return;
    }

    if !denied.is_empty() {
        println!(
            "\n{} path(s) could not be read because Full Disk Access is missing:",
            denied.len()
        );
        for rel in &denied {
            println!("  - ~/{rel}");
        }
        println!("\nTo fix this, grant Full Disk Access to your terminal app");
        println!("(FDA is granted per parent process, not per command):");
        println!("  System Settings > Privacy & Security > Full Disk Access");
        println!("then restart the terminal and run `sasurahime doctor` again.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe_one(home: &Path, rel: &str) -> ProbeOutcome {
        probe(home)
            .into_iter()
            .find(|p| p.display == rel)
            .map(|p| p.outcome)
            .unwrap()
    }

    #[test]
    fn missing_paths_are_not_problems() {
        let tmp = tempfile::TempDir::new().unwrap();
        assert_eq!(probe_one(tmp.path(), "Library/Mail"), ProbeOutcome::Missing);
        assert!(denied_paths(tmp.path()).is_empty());
    }

    #[test]
    fn denied_paths_are_aggregated() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mail = tmp.path().join("Library/Mail");
        std::fs::create_dir_all(&mail).unwrap();
        let backup = tmp
            .path()
            .join("Library/Application Support/MobileSync/Backup");
        std::fs::create_dir_all(&backup).unwrap();
        for p in [&mail, &backup] {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o000)).unwrap();
            }
        }
        let denied = denied_paths(tmp.path());
        assert_eq!(
            denied,
            vec![
                "Library/Mail",
                "Library/Application Support/MobileSync/Backup"
            ],
            "only denied paths are reported"
        );
        for p in [&mail, &backup] {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
    }

    #[test]
    fn error_kinds_map_to_outcomes() {
        assert_eq!(
            ProbeOutcome::from_error_kind(std::io::ErrorKind::PermissionDenied),
            ProbeOutcome::Denied
        );
        assert_eq!(
            ProbeOutcome::from_error_kind(std::io::ErrorKind::NotFound),
            ProbeOutcome::Missing
        );
        assert_eq!(
            ProbeOutcome::from_error_kind(std::io::ErrorKind::Other),
            ProbeOutcome::Missing
        );
    }

    #[test]
    fn probe_never_reads_contents() {
        // A readable directory is probed by listing only; a file in place of a
        // directory fails as Missing (not a directory), never Denied.
        let tmp = tempfile::TempDir::new().unwrap();
        let mail = tmp.path().join("Library/Mail");
        std::fs::create_dir_all(tmp.path().join("Library")).unwrap();
        std::fs::write(&mail, b"not a directory").unwrap();
        assert_eq!(probe_one(tmp.path(), "Library/Mail"), ProbeOutcome::Missing);
    }

    #[test]
    fn pgrep_report_is_silent_when_pgrep_is_available() {
        assert_eq!(pgrep_report(true), None);
    }

    #[test]
    fn pgrep_usable_requires_a_working_no_match_probe() {
        use crate::test_helpers::MockRunner;
        // Present and answering: exit 1 on the impossible name.
        assert!(pgrep_usable(
            &MockRunner::new().with_exit_code("pgrep", 1 << 8)
        ));
        // Missing from PATH.
        assert!(!pgrep_usable(&MockRunner::new().with_not_found()));
        // Present but broken: spawn failure, error exit, or an
        // impossible match (exit 0) all read as unusable.
        assert!(!pgrep_usable(&MockRunner::new().with_failure("pgrep")));
        assert!(!pgrep_usable(
            &MockRunner::new().with_exit_code("pgrep", 2 << 8)
        ));
        assert!(!pgrep_usable(&MockRunner::new().with_success("pgrep")));
    }

    #[test]
    fn pgrep_report_warns_fail_closed_when_pgrep_is_missing() {
        // PBI 2026-12-06-05: a missing pgrep is a warning naming the
        // fail-closed Unknown behavior — never a silent pass, and worded so
        // the E2E "no problems" pins ("No problems", no "could not be read")
        // still hold on a clean machine.
        let warning = pgrep_report(false).expect("a missing pgrep must warn");
        assert!(
            warning.contains("pgrep") && warning.contains("Unknown"),
            "the warning must name pgrep and the Unknown state, got: {warning}"
        );
        assert!(
            !warning.contains("could not be read"),
            "the pgrep wording must not collide with the FDA wording, got: {warning}"
        );
    }
}
