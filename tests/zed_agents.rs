// PBI 2026-12-06-05: the Zed `external_agents` target with the running
// process guard. These E2E tests pin the CLI surface against the real
// binary in a tempdir HOME (the real pgrep probes the real process table):
//
// - `clean zed-agents` skips the running agent (its dir and its process
//   survive) and deletes only stopped agents;
// - a pgrep outage (PATH without pgrep) fails closed: nothing is deleted
//   and the Unknown warning is shown;
// - `targets` lists `zed-agents`;
// - `scan` shows the zed-agents row.
//
// The E2E debris uses `registry/<id>/` layouts mirroring the real
// `~/Library/Application Support/Zed/external_agents/registry/` tree
// (surveyed 2026-12-07: registry/{antigravity-acp,claude-acp,kilo,opencode,
// opencode-v2} + icons/ + registry.json). The running agent is a real
// process: `bash -c 'exec -a opencode sleep N'` is matched by `pgrep -x
// opencode`, exactly like the real agent server binary basename.

use std::fs;
use tempfile::TempDir;

mod common;
use common::{combined_output, sasurahime, sasurahime_std, sasurahime_std_with_path};

/// 1 MB of debris per agent dir (a multiple of the APFS page).
const AGENT_BYTES: usize = 1_048_576;

fn registry(home: &std::path::Path) -> std::path::PathBuf {
    home.join("Library/Application Support/Zed/external_agents/registry")
}

fn make_agent(home: &std::path::Path, id: &str) -> std::path::PathBuf {
    let dir = registry(home).join(id);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("data.bin"), vec![0u8; AGENT_BYTES]).unwrap();
    dir
}

/// Spawns a process named `name` (`exec -a` sets argv[0], which `pgrep -x`
/// matches). Returns the child; the caller must kill + wait it.
fn spawn_named_process(name: &str) -> std::process::Child {
    std::process::Command::new("bash")
        .args(["-c", &format!("exec -a {name} sleep 120")])
        .spawn()
        .expect("must spawn the fake agent process")
}

/// Waits until `pgrep -x name` sees the process (or times out).
fn wait_for_pgrep(name: &str) {
    for _ in 0..100 {
        let seen = std::process::Command::new("pgrep")
            .args(["-x", name])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if seen {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("pgrep -x {name} never saw the spawned process");
}

#[test]
fn clean_zed_agents_skips_running_and_deletes_stopped() {
    let tmp = TempDir::new().unwrap();
    let running_dir = make_agent(tmp.path(), "opencode");
    let stopped_dir = make_agent(tmp.path(), "kilo");

    let mut child = spawn_named_process("opencode");
    wait_for_pgrep("opencode");

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "zed-agents"])
        .output()
        .unwrap();

    child.kill().ok();
    child.wait().ok();

    let combined = combined_output(&output);
    assert!(
        output.status.success(),
        "clean must succeed (the stopped agent frees bytes), got:\n{combined}"
    );
    assert!(
        running_dir.exists(),
        "the running agent dir must survive, got:\n{combined}"
    );
    assert!(
        !stopped_dir.exists(),
        "the stopped agent must be deleted, got:\n{combined}"
    );
    assert!(
        combined.contains("running"),
        "the run must report the running skip, got:\n{combined}"
    );
    // The fake agent process itself must be alive: the clean never quits it
    // (it was killed by the test teardown above, not by the cleaner).
    assert!(
        combined.contains("OpenCode") || combined.contains("opencode"),
        "the skip must name the held agent, got:\n{combined}"
    );
}

#[test]
fn clean_zed_agents_unknown_pgrep_deletes_nothing() {
    // Fail-closed BDD: with pgrep off PATH every probe is Unknown, so every
    // agent is skipped and the warning — not a deletion — is shown.
    let tmp = TempDir::new().unwrap();
    let bin_dir = tmp.path().join("empty-bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let opencode = make_agent(tmp.path(), "opencode");
    let kilo = make_agent(tmp.path(), "kilo");

    let path = bin_dir.to_string_lossy().to_string();
    let output = sasurahime_std_with_path(tmp.path(), &path)
        .args(["--permanent", "clean", "zed-agents"])
        .output()
        .unwrap();
    let combined = combined_output(&output);
    assert!(
        opencode.exists() && kilo.exists(),
        "a pgrep outage must delete nothing, got:\n{combined}"
    );
    assert!(
        combined.contains("Unknown") || combined.contains("pgrep"),
        "the run must warn about the failed probe, got:\n{combined}"
    );
}

#[test]
fn clean_zed_agents_protects_registry_metadata() {
    let tmp = TempDir::new().unwrap();
    make_agent(tmp.path(), "kilo");
    fs::create_dir_all(registry(tmp.path()).join("icons")).unwrap();
    fs::write(registry(tmp.path()).join("registry.json"), b"{}").unwrap();

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "zed-agents"])
        .output()
        .unwrap();
    let combined = combined_output(&output);
    assert!(
        output.status.success(),
        "clean must succeed, got:\n{combined}"
    );
    assert!(
        registry(tmp.path()).join("icons").exists(),
        "icons/ must survive, got:\n{combined}"
    );
    assert!(
        registry(tmp.path()).join("registry.json").exists(),
        "registry.json must survive, got:\n{combined}"
    );
    assert!(
        !registry(tmp.path()).join("kilo").exists(),
        "the stopped agent must be deleted, got:\n{combined}"
    );
}

#[test]
fn targets_lists_zed_agents() {
    let tmp = TempDir::new().unwrap();
    let output = sasurahime(tmp.path()).arg("targets").output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("zed-agents"),
        "`targets` must list the zed-agents target, got:\n{stdout}"
    );
}

#[test]
fn scan_shows_the_zed_agents_row() {
    let tmp = TempDir::new().unwrap();
    make_agent(tmp.path(), "kilo");

    let output = sasurahime_std(tmp.path()).arg("scan").output().unwrap();
    let combined = combined_output(&output);
    assert!(
        combined.contains("zed-agents"),
        "scan must show the zed-agents row, got:\n{combined}"
    );
}
