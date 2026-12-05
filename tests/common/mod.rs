//! Shared test fixtures for the integration tests.
//!
//! Established by the tests/ fixture-dedup audit (PBI 2026-12-03-03): the
//! E2E spawn builders, fake-tool installers, config writers, HOME debris
//! builders, output combiner, seam mocks and mtime helpers used to live as
//! per-file copies across 8 audited clusters. The helper bodies are moves of
//! the audited copies, so test behavior is unchanged; only the
//! parameterizations the PBI sanctioned are new (the `record_calls` flag on
//! [`install_fake_tool`], the `sasurahime_std*` variants for the
//! `std::process::Command`-based tests).
//!
//! The directory + `mod.rs` form is required: a `tests/common.rs` file would
//! be auto-detected by cargo as its own (empty) test binary. Every test
//! binary compiles the whole module but uses only a subset of it, so dead
//! code is allowed module-wide.

#![allow(dead_code)]

use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use sasurahime::cleaner::CleanOptions;
use sasurahime::command::CommandRunner;
use sasurahime::progress::ProgressReporter;
use sasurahime::trash::TrashMode;

// ── E2E spawn builders ──────────────────────────────────────────────────────

/// Stand-in for `/` when a test build of the binary looks up the system app
/// folders, so spawned tests never walk the apps installed on this machine.
pub const SYSTEM_ROOT_VAR: &str = "SASURAHIME_TEST_SYSTEM_ROOT";

pub fn system_root(home: &Path) -> PathBuf {
    home.join("test-system-root")
}

/// Spawns the crate binary with `home` as HOME and PATH pinned to
/// `/usr/bin:/bin`. The assert_cmd variant used by most E2E tests; the
/// raw-std variant is [`sasurahime_std`].
pub fn sasurahime(home: &Path) -> assert_cmd::Command {
    let mut cmd = assert_cmd::Command::cargo_bin("sasurahime").unwrap();
    cmd.env("HOME", home);
    cmd.env("PATH", "/usr/bin:/bin");
    cmd.env(SYSTEM_ROOT_VAR, system_root(home));
    cmd
}

/// Spawns the crate binary with no env pin at all: the child inherits the
/// test process environment (the tests/coverage.rs shape).
pub fn sasurahime_bare() -> assert_cmd::Command {
    assert_cmd::Command::cargo_bin("sasurahime").unwrap()
}

/// The `std::process::Command` variant of [`sasurahime`], for tests that
/// drive the child through the raw std API (explicit stdin piping, `spawn`).
pub fn sasurahime_std(home: &Path) -> std::process::Command {
    let bin = env!("CARGO_BIN_EXE_sasurahime");
    let mut cmd = std::process::Command::new(bin);
    cmd.env("HOME", home);
    cmd.env("PATH", "/usr/bin:/bin");
    cmd.env(SYSTEM_ROOT_VAR, system_root(home));
    cmd
}

/// std variant with an explicit PATH: fake plugin executables are
/// discovered on `path` (the tests/plugin.rs 2-arg shape).
pub fn sasurahime_std_with_path(home: &Path, path: &str) -> std::process::Command {
    let bin = env!("CARGO_BIN_EXE_sasurahime");
    let mut cmd = std::process::Command::new(bin);
    cmd.env("HOME", home);
    cmd.env("PATH", path);
    cmd.env(SYSTEM_ROOT_VAR, system_root(home));
    cmd
}

// ── Fake-tool installers ────────────────────────────────────────────────────

/// Installs a fake tool that appends its args to `bin_dir/calls_<name>.txt`
/// when `record_calls` is true, else a no-op script that exits 0. The
/// recorded-call shape is what the CLI-delegation tests assert on; the
/// no-record shape only needs the tool to exist (tests/interactive.rs).
pub fn install_fake_tool(bin_dir: &Path, name: &str, record_calls: bool) {
    let script = if record_calls {
        let calls_file = bin_dir.join(format!("calls_{name}.txt"));
        format!(
            "#!/bin/sh\necho \"$@\" >> \"{}\"\nexit 0\n",
            calls_file.display()
        )
    } else {
        "#!/bin/sh\nexit 0\n".to_string()
    };
    let path = bin_dir.join(name);
    std::fs::write(&path, script).unwrap();
    #[cfg(unix)]
    {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// Reads back what a `record_calls` fake tool appended.
pub fn recorded_calls(bin_dir: &Path, name: &str) -> String {
    std::fs::read_to_string(bin_dir.join(format!("calls_{name}.txt"))).unwrap_or_default()
}

/// Installs an executable plugin script: `body` is written verbatim and the
/// file gets mode 0o755.
pub fn install_plugin(dir: &Path, name: &str, body: &str) {
    let plugin = dir.join(name);
    std::fs::write(&plugin, body).unwrap();
    std::fs::set_permissions(&plugin, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Installs an executable `#!/bin/sh` script with `body` as its body (the
/// tests/scan_coverage.rs shape for arbitrary tool stubs).
pub fn install_script(bin_dir: &Path, name: &str, body: &str) {
    std::fs::create_dir_all(bin_dir).unwrap();
    let path = bin_dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

// ── Config writers ──────────────────────────────────────────────────────────

/// Writes `~/.config/sasurahime/config.toml` with `body`.
pub fn write_config(home: &Path, body: &str) {
    let dir = home.join(".config/sasurahime");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.toml"), body).unwrap();
}

/// The `[policy]`-section name of [`write_config`] (same file, same body;
/// the [policy] tests read better with it).
pub fn write_policy(home: &Path, policy: &str) {
    write_config(home, policy);
}

// ── HOME debris builders ────────────────────────────────────────────────────

/// 2 MB of debris in a KNOWN_ENTRIES directory, a multiple of the 4096-byte
/// APFS page so `format::dir_size` (st_blocks × 512) measures it exactly —
/// comfortably above the 1 MB log threshold.
pub const HINTS_DEBRIS_BYTES: usize = 2_097_152;

/// Creates debris for the no-quit "Diagnostic Reports" hint entry
/// (~/Library/Logs/DiagnosticReports, threshold 1 MB). The no-quit
/// KNOWN_ENTRIES keep the run deterministic in a tempdir HOME (no osascript,
/// no relaunch — the quit path itself is pinned by the RecordingRunner tests
/// in src/hint/mod.rs), and the directory is in the library_logs cleaner's
/// SKIP_DIRS, so only the hints cleaner could ever touch it here.
pub fn make_hint_debris(home: &Path) -> PathBuf {
    make_diagnostic_reports(home)
}

/// Creates debris for the no-quit "Diagnostic Reports" hint entry
/// (~/Library/Logs/DiagnosticReports, threshold 1 MB).
pub fn make_diagnostic_reports(home: &Path) -> PathBuf {
    let dir = home.join("Library/Logs/DiagnosticReports");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("crash-report.ips"), vec![0u8; HINTS_DEBRIS_BYTES]).unwrap();
    dir
}

/// Creates debris for the no-quit "Crash Reporter logs" hint entry
/// (~/Library/Logs/CrashReporter, threshold 1 MB).
pub fn make_crash_reporter_logs(home: &Path) -> PathBuf {
    let dir = home.join("Library/Logs/CrashReporter");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("crash-reporter.log"),
        vec![0u8; HINTS_DEBRIS_BYTES],
    )
    .unwrap();
    dir
}

/// Creates `size_bytes` of debris for the no-quit "Diagnostic Reports" hint
/// entry (~/Library/Logs/DiagnosticReports, threshold 1 MB), a multiple of
/// the 4096-byte APFS page so `format::dir_size` (st_blocks × 512) measures
/// it exactly.
pub fn make_diagnostic_reports_with_bytes(home: &Path, size_bytes: usize) -> PathBuf {
    let dir = home.join("Library/Logs/DiagnosticReports");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("crash-report.ips"), vec![0u8; size_bytes]).unwrap();
    dir
}

/// Creates `size_bytes` of debris in a KNOWN_ENTRIES log directory
/// (~/Library/Logs/<log_dir>, threshold 1 MB), a multiple of the 4096-byte
/// APFS page so `format::dir_size` (st_blocks × 512) measures it exactly.
pub fn make_log_dir_debris(home: &Path, log_dir: &str, size_bytes: usize) -> PathBuf {
    let dir = home.join("Library/Logs").join(log_dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("debris.log"), vec![0u8; size_bytes]).unwrap();
    dir
}

/// The library-logs `BloatApp` fixture: `crash.log` one byte over the
/// 100 MiB threshold.
pub fn create_large_log(home: &Path) {
    let dir = home.join("Library/Logs/BloatApp");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("crash.log"), vec![0u8; (100 * 1024 * 1024) + 1]).unwrap();
}

// ── mtime helpers ───────────────────────────────────────────────────────────

/// Set the modification time of a file or directory to `mtime`.
///
/// std::fs::set_times requires an open fd, and write-open is impossible
/// for directories, so dirs open read-only (futimens accepts that).
/// Copied byte-identical from `src/test_helpers.rs`, which stays
/// `#[cfg(test)]`-gated and unreachable from integration tests.
pub fn set_mtime(path: &Path, mtime: SystemTime) {
    let f = if path.is_dir() {
        std::fs::File::open(path)
    } else {
        std::fs::File::options().write(true).open(path)
    }
    .unwrap_or_else(|e| panic!("test fixture {path:?} must open for set_times: {e}"));
    f.set_times(std::fs::FileTimes::new().set_modified(mtime))
        .unwrap_or_else(|e| panic!("set_times failed on test fixture {path:?}: {e}"));
}

/// `days_old` days ago (the age the fixture builders use).
pub fn aged(days_old: u64) -> SystemTime {
    SystemTime::now() - Duration::from_secs(days_old * 86_400)
}

/// 2020-01-01 00:00 — comfortably older than any day threshold. The
/// `touch -t` form pins an absolute date at second granularity; the
/// relative [`set_mtime`] form is finer-grained. The two families are not
/// interchangeable.
pub fn set_old_mtime(path: &Path) {
    let status = std::process::Command::new("touch")
        .args(["-t", "202001010000"])
        .arg(path)
        .status()
        .expect("touch available on macOS");
    assert!(status.success());
}

/// An act cache whose mtime is 2020-01-01 (the auto-policy fixtures).
pub fn make_old_act_cache(home: &Path) -> PathBuf {
    let act_cache = home.join(".cache/act");
    std::fs::create_dir_all(&act_cache).unwrap();
    std::fs::write(act_cache.join("dummy"), [0u8; 4096]).unwrap();
    set_old_mtime(&act_cache);
    act_cache
}

// ── Output combiner ─────────────────────────────────────────────────────────

/// stdout + stderr of a finished child, the shape most CLI assertions scan.
pub fn combined_output(output: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

// ── The PBI-102 seam mocks (no statics: parallel-safe to share) ────────────

/// A runner whose external calls (only `chflags`, under Permanent mode)
/// succeed; the deletion itself is std::fs under Permanent.
pub struct TestRunner;

impl CommandRunner for TestRunner {
    fn run(&self, program: &str, _args: &[&str]) -> anyhow::Result<std::process::Output> {
        Ok(std::process::Output {
            status: std::process::ExitStatus::from_raw(0),
            stdout: format!("{program} ok\n").into_bytes(),
            stderr: vec![],
        })
    }

    fn exists(&self, _program: &str) -> bool {
        true
    }
}

/// A reporter without live rendering: the mock port never asks for a screen.
pub struct QuietReporter;

impl ProgressReporter for QuietReporter {
    fn show_spinner(&self) -> bool {
        false
    }
    fn progress_init(&self, _label: &str, _total: usize) {}
    fn progress_tick(&self, _path: &Path, _current: usize, _size: u64) {}
    fn progress_finish(&self) {}
}

/// Clean options with the trash bypassed: in-process deletion assertions go
/// through std::fs and never contact the real Finder trash (the
/// select_port.rs precedent).
pub fn permanent_opts() -> CleanOptions {
    CleanOptions {
        trash_mode: TrashMode::Permanent,
        ..Default::default()
    }
}
