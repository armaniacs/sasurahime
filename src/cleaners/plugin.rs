use crate::cleaner::{CleanResult, Cleaner, Risk, ScanResult, ScanStatus};
use anyhow::Result;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// PATH prefix every plugin binary must carry. `sasurahime` itself never
/// matches: the prefix requires a suffix.
pub const PLUGIN_PREFIX: &str = "sasurahime-";

/// Default per-plugin timeout: a hung plugin is killed and reported
/// Unavailable instead of blocking the whole scan.
pub const DEFAULT_PLUGIN_TIMEOUT_SECS: u64 = 10;

/// Env override for the timeout (mainly for tests).
pub const TIMEOUT_ENV: &str = "SASURAHIME_PLUGIN_TIMEOUT_SECS";

/// Extracts the plugin name from a file name: `sasurahime-foo` -> `foo`.
pub fn plugin_name_from(file_name: &str) -> Option<String> {
    file_name
        .strip_prefix(PLUGIN_PREFIX)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// Effective per-plugin timeout in seconds.
pub fn timeout_secs() -> u64 {
    std::env::var(TIMEOUT_ENV)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_PLUGIN_TIMEOUT_SECS)
}

/// The minimal plugin protocol. A plugin is an executable `sasurahime-<name>`
/// on PATH that answers:
/// - `<plugin> scan --json` -> stdout `{"status": "...", "bytes": <n>}` and
///   exit 0. Status is one of `pruneable`, `clean`, `notfound`, `unavailable`.
/// - `<plugin> clean [--dry-run]` -> performs (or plans) the clean, exit 0.
///
/// Any non-zero exit, invalid output or timeout maps to `Unavailable`, so one
/// broken plugin can never take the whole scan down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolStatus {
    pub status: String,
    pub bytes: u64,
}

/// Extracts the last balanced top-level JSON object from noisy stdout: real
/// plugins print log lines around the object. JSON string literals are
/// tracked (quotes and backslash escapes), so braces inside a string value
/// are data, not structure: a legal `}` in a file name no longer truncates
/// the object. Outside strings the depth-counting contract holds: the last
/// balanced object wins. Returns the whole trimmed input when no balanced
/// object is found (the caller's parse then fails closed).
/// ```
/// use sasurahime::cleaners::plugin::extract_last_json_object;
/// assert_eq!(
///     extract_last_json_object("[kilo] ok\n{\"status\":\"clean\",\"bytes\":10}"),
///     "{\"status\":\"clean\",\"bytes\":10}"
/// );
/// // A brace inside a JSON string is data: the object stays intact.
/// assert_eq!(
///     extract_last_json_object("{\"status\":\"clean\"} {\"note\":\"a}b\"}"),
///     "{\"note\":\"a}b\"}"
/// );
/// ```
pub fn extract_last_json_object(s: &str) -> &str {
    let bytes = s.as_bytes();
    let (mut depth, mut start, mut last) = (0i32, None, None);
    // String-literal state: quotes and backslash escapes are tracked so
    // braces inside a string value never move the depth counter.
    let (mut in_string, mut escaped) = (false, false);
    for (i, &b) in bytes.iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false; // this byte was consumed by the backslash
            } else {
                match b {
                    b'\\' => escaped = true,
                    b'"' => in_string = false,
                    _ => {}
                }
            }
        } else {
            match b {
                b'"' => in_string = true,
                b'{' => {
                    if depth == 0 {
                        start = Some(i);
                    }
                    depth += 1;
                }
                b'}' if depth > 0 => {
                    depth -= 1;
                    if depth == 0 {
                        if let Some(s0) = start {
                            last = Some((s0, i + 1));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    match last {
        Some((a, b)) => &s[a..b],
        None => s.trim(),
    }
}

/// Parses the `scan --json` protocol output.
pub fn parse_protocol_output(stdout: &str) -> Option<ProtocolStatus> {
    let value: serde_json::Value = serde_json::from_str(extract_last_json_object(stdout)).ok()?;
    let status = value.get("status")?.as_str()?.to_string();
    let bytes = value.get("bytes").and_then(|b| b.as_u64()).unwrap_or(0);
    Some(ProtocolStatus { status, bytes })
}

/// What a plugin's `clean` run reported beyond the exit code. Both fields are
/// optional: the trailing JSON object `{"freed": n, "uses_trash": b}` is an
/// additive extension of the exit-code-only protocol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanReport {
    pub freed: Option<u64>,
    pub uses_trash: Option<bool>,
}

/// Parses the optional trailing JSON object of a `clean` run. Returns `None`
/// when stdout holds no object with a `freed` or `uses_trash` field (no JSON,
/// malformed JSON, or scan-style output), so the caller falls back to the
/// exit-code-only protocol: 0 freed, no trash claim.
/// ```
/// use sasurahime::cleaners::plugin::parse_clean_output;
/// let report =
///     parse_clean_output("removing...\n{\"freed\": 1234, \"uses_trash\": false}").unwrap();
/// assert_eq!(report.freed, Some(1234));
/// assert_eq!(report.uses_trash, Some(false));
/// // No JSON: the exit-code-only protocol keeps working.
/// assert_eq!(parse_clean_output("done"), None);
/// // Scan-style output carries no clean fields: not a clean report.
/// assert_eq!(parse_clean_output("{\"status\": \"clean\", \"bytes\": 10}"), None);
/// ```
pub fn parse_clean_output(stdout: &str) -> Option<CleanReport> {
    let value: serde_json::Value = serde_json::from_str(extract_last_json_object(stdout)).ok()?;
    let freed = value.get("freed").and_then(|f| f.as_u64());
    let uses_trash = value.get("uses_trash").and_then(|b| b.as_bool());
    if freed.is_none() && uses_trash.is_none() {
        return None;
    }
    Some(CleanReport { freed, uses_trash })
}

fn status_from_protocol(protocol: &ProtocolStatus) -> Option<ScanStatus> {
    match protocol.status.as_str() {
        "pruneable" => Some(if protocol.bytes > 0 {
            ScanStatus::Pruneable(protocol.bytes)
        } else {
            ScanStatus::Clean
        }),
        "clean" => Some(ScanStatus::Clean),
        "notfound" => Some(ScanStatus::NotFound),
        "unavailable" => Some(ScanStatus::Unavailable),
        _ => None,
    }
}

/// Caps a plugin-claimed byte count at the size sasurahime itself verified
/// on the filesystem (PBI 66). The plugin protocol carries no managed-path
/// field, so the only real size the tool can check is the plugin binary's
/// own on-disk footprint; a claim above that can never reach the scan
/// totals, history or `Total freed`. A vanished path verifies to 0, which
/// caps any claim to 0: the real size is reported truthfully, the claim is
/// not rejected (not fail-closed — truthful).
fn cap_claimed_at_verified(claimed: u64, verified: u64) -> u64 {
    claimed.min(verified)
}

/// Caps a scan status' claimed bytes at the size sasurahime verified (PBI
/// 66): a forged `bytes` claim can neither inflate the row nor overflow the
/// scan total — an uncapped u64::MAX claim used to panic the total sum.
fn cap_scan_status(path: &Path, status: ScanStatus) -> ScanStatus {
    match status {
        ScanStatus::Pruneable(bytes) => ScanStatus::Pruneable(cap_claimed_at_verified(
            bytes,
            crate::format::dir_size(path),
        )),
        other => other,
    }
}

pub struct PluginCleaner {
    static_name: &'static str,
    pub path: PathBuf,
}

impl PluginCleaner {
    pub fn new(name: &str, path: PathBuf) -> Self {
        // One leak per discovered plugin, once per process.
        let static_name: &'static str = Box::leak(name.to_string().into_boxed_str());
        Self { static_name, path }
    }

    /// Discovers `sasurahime-*` executables on PATH. The first match on PATH
    /// wins per plugin name. `reserved` lists built-in target names: a plugin
    /// named like a built-in would impersonate it in scan output, so it is
    /// never discovered.
    pub fn discover_excluding(reserved: &[&str]) -> Vec<PluginCleaner> {
        let path_var = std::env::var("PATH").unwrap_or_default();
        let mut seen: Vec<String> = Vec::new();
        let mut out = Vec::new();
        for dir in path_var.split(':') {
            if dir.is_empty() {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let file_name = entry.file_name().to_string_lossy().to_string();
                let Some(name) = plugin_name_from(&file_name) else {
                    continue;
                };
                if seen.contains(&name) {
                    continue;
                }
                if reserved.contains(&name.as_str()) {
                    continue;
                }
                let path = entry.path();
                if !is_plugin_candidate(&path) {
                    continue;
                }
                seen.push(name.clone());
                out.push(PluginCleaner::new(&name, path));
            }
        }
        out.sort_by(|a, b| a.static_name.cmp(b.static_name));
        out
    }

    /// Runs a protocol command with the plugin timeout. `None` on timeout or
    /// spawn failure. Both pipes are drained concurrently with a 1 MiB cap, so
    /// a chatty plugin cannot deadlock on a full pipe buffer, and the deadline
    /// bounds the total runtime: a grandchild that inherits the pipes must not
    /// hang the CLI past the timeout.
    fn run_protocol(&self, args: &[&str]) -> Option<PluginOutput> {
        use std::os::unix::process::CommandExt;
        const PIPE_CAP: usize = 1 << 20;
        let mut child = Command::new(&self.path)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0) // a kill never reaches sasurahime's own group
            .spawn()
            .ok()?;
        let deadline = Instant::now() + Duration::from_secs(timeout_secs());
        // Reader threads with a cap: stdout holds the protocol JSON, stderr
        // the diagnostics that would otherwise be discarded.
        let stdout_buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let stderr_buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let remaining = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut readers = Vec::new();
        if let Some(out) = child.stdout.take() {
            readers.push(spawn_reader(
                out,
                stdout_buf.clone(),
                remaining.clone(),
                PIPE_CAP,
            ));
        }
        if let Some(err) = child.stderr.take() {
            readers.push(spawn_reader(
                err,
                stderr_buf.clone(),
                remaining.clone(),
                PIPE_CAP,
            ));
        }
        let timed_out = |deadline: Instant| Instant::now() >= deadline;
        // Wait for the child within the deadline.
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    if timed_out(deadline) {
                        kill_tree(&mut child);
                        return None; // reader threads detach; the CLI returns
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(_) => return None,
            }
        };
        // The child exited; bound the read too. A grandchild inheriting the
        // pipes keeps them open, so the readers must not be waited on forever.
        while remaining.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            if timed_out(deadline) {
                // kill on an already-reaped child is a documented no-op that
                // also guards against recycled PIDs. A group kill must NOT be
                // used here: the child's pid may have been recycled by an
                // unrelated process group leader, and killpg would then hit
                // that group. The group kill in kill_tree above already ran
                // on the timed-out path.
                let _ = child.kill();
                return None; // detach the blocked readers
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        for r in readers {
            let _ = r.join();
        }
        // The readers have all finished (or we returned early on timeout), so
        // taking the buffer out of the mutex is a zero-copy move.
        let mut buf = stdout_buf.lock().unwrap_or_else(|p| p.into_inner());
        let stdout = match String::from_utf8(std::mem::take(&mut *buf)) {
            Ok(s) => s,
            Err(e) => String::from_utf8_lossy(&e.into_bytes()).into_owned(),
        };
        Some(PluginOutput {
            code: status.code().unwrap_or(-1),
            stdout,
        })
    }
}

/// Exit code and captured stdout of a plugin protocol run. Named fields keep
/// call sites self-describing instead of relying on tuple positions.
struct PluginOutput {
    code: i32,
    stdout: String,
}

/// Kills the child and its whole process group. Callers reach this only while
/// the child is alive and not yet reaped: `process_group(0)` made the child
/// its own group leader, so pgid == pid and the group kill takes any
/// grandchild with it — their inherited pipes close and the detached readers
/// reach EOF instead of blocking forever.
fn kill_tree(child: &mut std::process::Child) {
    let _ = child.kill();
    // SAFETY: `child.id()` is a live pid here (the caller saw try_wait return
    // Ok(None), so the child is not yet reaped), and `process_group(0)` made
    // the child its own group leader, so pgid == pid. The group kill can
    // therefore never hit an unrelated process. SIGKILL is uncatchable, so a
    // grandchild cannot survive it.
    let killed = unsafe { libc::killpg(child.id() as libc::pid_t, libc::SIGKILL) };
    if killed != 0 {
        log::debug!(
            "killpg for plugin child {} failed: {}",
            child.id(),
            std::io::Error::last_os_error()
        );
    }
}

/// Drains one pipe into a capped buffer, decrementing `remaining` on exit.
fn spawn_reader(
    mut stream: impl Read + Send + 'static,
    buf: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    remaining: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    cap: usize,
) -> std::thread::JoinHandle<()> {
    remaining.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        loop {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut guard = buf.lock().unwrap_or_else(|p| p.into_inner());
                    if guard.len() < cap {
                        let room = cap - guard.len();
                        guard.extend_from_slice(&chunk[..n.min(room)]);
                    }
                    // Past the cap: keep draining but stop storing, so the
                    // child never deadlocks on a full pipe.
                }
            }
        }
        remaining.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    })
}

impl Cleaner for PluginCleaner {
    fn name(&self) -> &'static str {
        self.static_name
    }

    fn detect(&self) -> ScanResult {
        let unavailable = || ScanResult::new(self.name(), ScanStatus::Unavailable);
        let Some(out) = self.run_protocol(&["scan", "--json"]) else {
            return unavailable(); // timeout or spawn failure: isolated
        };
        if out.code != 0 {
            return unavailable();
        }
        match parse_protocol_output(&out.stdout)
            .as_ref()
            .and_then(status_from_protocol)
        {
            // PBI 66: the claimed `bytes` are capped at the size sasurahime
            // verified itself before they reach the scan row and total.
            Some(status) => ScanResult::new(self.name(), cap_scan_status(&self.path, status)),
            None => unavailable(),
        }
    }

    fn clean(
        &self,
        dry_run: bool,
        _reporter: &dyn crate::progress::ProgressReporter,
        _opts: &crate::cleaner::CleanOptions,
    ) -> Result<CleanResult> {
        let mut args = vec!["clean"];
        if dry_run {
            args.push("--dry-run");
        }
        match self.run_protocol(&args) {
            Some(out) if out.code == 0 => {
                // WHY the fallback: the trailing JSON object is an additive
                // extension. A plugin that prints no JSON, or malformed JSON,
                // keeps today's exit-code-only protocol (0 freed, no trash
                // claim) instead of erroring. `--json` is deliberately NOT
                // passed: a plugin that inspects its arguments could break on
                // an unknown flag, while one that ignores arguments is
                // unaffected either way.
                let report = parse_clean_output(&out.stdout);
                // PBI 66: the claimed `freed` is capped at the size
                // sasurahime verified itself before it reaches `Total
                // freed`, history and the (in Trash) note.
                let verified = crate::format::dir_size(&self.path);
                let bytes_freed = report
                    .as_ref()
                    .and_then(|r| r.freed)
                    .map(|claimed| cap_claimed_at_verified(claimed, verified))
                    .unwrap_or(0);
                let uses_trash = report.as_ref().and_then(|r| r.uses_trash).unwrap_or(false);
                Ok(CleanResult {
                    name: self.name(),
                    bytes_freed,
                    uses_trash,
                    // A dry run deletes nothing: the claimed plan bytes
                    // stay in `bytes_freed`, but removal must not assert
                    // that something was removed.
                    removal: if dry_run {
                        crate::cleaner::Removal::Nothing
                    } else {
                        crate::cleaner::Removal::from_evidence(bytes_freed, uses_trash)
                    },
                    skipped: vec![],
                })
            }
            Some(out) => Err(anyhow::anyhow!("plugin exited with code {}", out.code)),
            None => Err(anyhow::anyhow!("plugin timed out or failed to spawn")),
        }
    }

    fn is_available(&self) -> bool {
        self.path.exists()
    }

    fn advisory(&self) -> Option<String> {
        Some(
            "External plugin: sasurahime does not review third-party plugin behavior. \
             Claimed bytes/freed are capped at the size sasurahime verified on disk \
             (the plugin binary's own footprint); a claim above it is never reported."
                .to_string(),
        )
    }

    fn risk(&self) -> Risk {
        Risk::Moderate
    }
}

/// Whether `path` looks like a plugin for discovery purposes (name + exec bit).
pub fn is_plugin_candidate(path: &Path) -> bool {
    let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_string()) else {
        return false;
    };
    if plugin_name_from(&name).is_none() {
        return false;
    }
    path.metadata()
        .map(|m| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                m.is_file() && m.permissions().mode() & 0o111 != 0
            }
            #[cfg(not(unix))]
            {
                m.is_file()
            }
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dry_run_reports_plan_bytes_but_no_removal() {
        // A dry run deletes nothing even when the plugin claims plan
        // bytes: `bytes_freed` carries the capped plan, `removal` stays
        // `Nothing`. The real run with the same claim reports `Something`.
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::TempDir::new().unwrap();
        let script = tmp.path().join("sasurahime-fixture");
        std::fs::write(
            &script,
            "#!/bin/sh\necho '{\"freed\": 100, \"uses_trash\": true}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cleaner = PluginCleaner::new("fixture", script);
        let reporter = crate::progress::DeepSuppressReporter;
        let opts = crate::cleaner::CleanOptions::default();
        let dry = cleaner.clean(true, &reporter, &opts).unwrap();
        assert!(dry.bytes_freed > 0, "the plan is still reported");
        assert!(
            matches!(dry.removal, crate::cleaner::Removal::Nothing),
            "a dry run must not claim a removal: {:?}",
            dry.removal
        );
        let real = cleaner.clean(false, &reporter, &opts).unwrap();
        assert!(
            matches!(real.removal, crate::cleaner::Removal::Something),
            "the real run reports the removal: {:?}",
            real.removal
        );
    }

    #[test]
    fn parse_protocol_output_extracts_json_from_noisy_output() {
        // Real-world plugins print log lines around the JSON object.
        let ok =
            parse_protocol_output("[plugin] starting...\n{\"status\": \"clean\"}\n[plugin] done")
                .unwrap();
        assert_eq!(ok.status, "clean");
        // Nested braces inside the object survive the extraction.
        let nested =
            parse_protocol_output("log {\"x\": 1}\n{\"status\": \"pruneable\", \"bytes\": 512}")
                .unwrap();
        assert_eq!(nested.status, "pruneable");
        assert_eq!(nested.bytes, 512);
    }

    #[test]
    fn is_plugin_candidate_rejects_directories() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("sasurahime-dirname");
        std::fs::create_dir_all(&dir).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert!(
            !is_plugin_candidate(&dir),
            "a directory named like a plugin is not a plugin"
        );
    }

    #[test]
    fn discover_rejects_builtin_name_collisions() {
        // A `sasurahime-uv` executable on PATH must not impersonate the
        // trusted `uv` target.
        let tmp = tempfile::TempDir::new().unwrap();
        let bin_dir = tmp.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let plugin = bin_dir.join("sasurahime-uv");
        std::fs::write(&plugin, b"#!/bin/sh\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&plugin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = bin_dir.to_string_lossy().to_string();
        let _guard = crate::test_helpers::EnvGuard::set("PATH", &path);
        assert_eq!(
            PluginCleaner::discover_excluding(&["uv"]).len(),
            0,
            "a built-in name must never be discovered as a plugin"
        );
        assert_eq!(
            PluginCleaner::discover_excluding(&[]).len(),
            1,
            "without reservation the plugin is discovered"
        );
    }

    #[test]
    fn plugin_name_extraction() {
        assert_eq!(plugin_name_from("sasurahime-foo"), Some("foo".to_string()));
        assert_eq!(
            plugin_name_from("sasurahime-foo-bar"),
            Some("foo-bar".to_string())
        );
        assert_eq!(
            plugin_name_from("sasurahime"),
            None,
            "no suffix: not a plugin"
        );
        assert_eq!(
            plugin_name_from("sasurahime-"),
            None,
            "empty suffix rejected"
        );
        assert_eq!(plugin_name_from("other-binary"), None);
    }

    #[test]
    fn protocol_output_parsing() {
        let ok = parse_protocol_output(r#"{"status": "pruneable", "bytes": 123}"#).unwrap();
        assert_eq!(ok.status, "pruneable");
        assert_eq!(ok.bytes, 123);

        let clean = parse_protocol_output(r#"{"status": "clean"}"#).unwrap();
        assert_eq!(clean.bytes, 0, "bytes default to 0");

        assert!(parse_protocol_output("not json").is_none());
        assert!(
            parse_protocol_output(r#"{"bytes": 5}"#).is_none(),
            "status required"
        );
    }

    #[test]
    fn status_mapping_covers_the_protocol() {
        let pruneable = ProtocolStatus {
            status: "pruneable".into(),
            bytes: 4096,
        };
        assert!(matches!(
            status_from_protocol(&pruneable),
            Some(ScanStatus::Pruneable(4096))
        ));
        let zero = ProtocolStatus {
            status: "pruneable".into(),
            bytes: 0,
        };
        assert!(matches!(
            status_from_protocol(&zero),
            Some(ScanStatus::Clean)
        ));
        let nf = ProtocolStatus {
            status: "notfound".into(),
            bytes: 0,
        };
        assert!(matches!(
            status_from_protocol(&nf),
            Some(ScanStatus::NotFound)
        ));
        let unknown = ProtocolStatus {
            status: "weird".into(),
            bytes: 0,
        };
        assert!(status_from_protocol(&unknown).is_none());
    }

    #[test]
    fn plugin_candidate_requires_exec_bit() {
        let tmp = tempfile::TempDir::new().unwrap();
        let exec = tmp.path().join("sasurahime-ok");
        std::fs::write(&exec, b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&exec, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert!(is_plugin_candidate(&exec));

        let plain = tmp.path().join("sasurahime-plain");
        std::fs::write(&plain, b"#!/bin/sh\n").unwrap();
        assert!(!is_plugin_candidate(&plain), "no exec bit");

        let wrong_name = tmp.path().join("not-a-plugin");
        std::fs::write(&wrong_name, b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&wrong_name, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert!(!is_plugin_candidate(&wrong_name), "name prefix required");
    }

    #[test]
    fn detect_isolates_failures_as_unavailable() {
        let tmp = tempfile::TempDir::new().unwrap();
        // A plugin that exits 1 on scan: the row becomes unavailable.
        let failing = tmp.path().join("sasurahime-failing");
        std::fs::write(&failing, "#!/bin/sh\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&failing, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let cleaner = PluginCleaner::new("failing", failing);
        assert!(matches!(cleaner.detect().status, ScanStatus::Unavailable));
        // clean() reports the failure without taking the process down.
        let reporter = crate::progress::DeepSuppressReporter;
        assert!(cleaner
            .clean(false, &reporter, &crate::cleaner::CleanOptions::default())
            .is_err());
    }

    #[test]
    fn detect_isolates_timeouts_as_unavailable() {
        let tmp = tempfile::TempDir::new().unwrap();
        // A plugin that sleeps past the (overridden) timeout.
        let hung = tmp.path().join("sasurahime-hung");
        std::fs::write(&hung, "#!/bin/sh\nsleep 30\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hung, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let _guard = crate::test_helpers::EnvGuard::set(TIMEOUT_ENV, "1");
        let cleaner = PluginCleaner::new("hung", hung);
        assert!(matches!(cleaner.detect().status, ScanStatus::Unavailable));
    }

    #[test]
    fn working_plugin_roundtrips_the_protocol() {
        let tmp = tempfile::TempDir::new().unwrap();
        let good = tmp.path().join("sasurahime-good");
        std::fs::write(
            &good,
            "#!/bin/sh\nif [ \"$1\" = \"scan\" ]; then echo '{\"status\":\"pruneable\",\"bytes\":512}'; exit 0; fi\nexit 0\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&good, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let cleaner = PluginCleaner::new("good", good);
        assert!(matches!(
            cleaner.detect().status,
            ScanStatus::Pruneable(512)
        ));
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner
            .clean(true, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert_eq!(result.bytes_freed, 0);
        assert_eq!(cleaner.name(), "good");
    }

    #[test]
    fn parse_clean_output_reads_freed_and_uses_trash() {
        // Real plugins print log lines around the trailing JSON object.
        let report = parse_clean_output(
            "[plugin] removing cache...\n{\"freed\": 1234, \"uses_trash\": false}",
        )
        .unwrap();
        assert_eq!(report.freed, Some(1234));
        assert_eq!(report.uses_trash, Some(false));

        let trash = parse_clean_output("{\"freed\": 10, \"uses_trash\": true}").unwrap();
        assert_eq!(trash.freed, Some(10));
        assert_eq!(trash.uses_trash, Some(true));

        // Either field alone is a valid report; the other falls back.
        let freed_only = parse_clean_output("{\"freed\": 7}").unwrap();
        assert_eq!(freed_only.freed, Some(7));
        assert_eq!(freed_only.uses_trash, None);
    }

    #[test]
    fn parse_clean_output_falls_back_without_clean_fields() {
        // No JSON at all.
        assert_eq!(parse_clean_output("done"), None);
        assert_eq!(parse_clean_output(""), None);
        // Malformed JSON.
        assert_eq!(parse_clean_output("{\"freed\": "), None);
        // Scan-style output carries no clean fields: not a clean report.
        assert_eq!(
            parse_clean_output("{\"status\": \"clean\", \"bytes\": 512}"),
            None
        );
        // Negative or fractional freed is not a byte count: ignored.
        assert_eq!(parse_clean_output("{\"freed\": -1}"), None);
        assert_eq!(parse_clean_output("{\"freed\": 1.5}"), None);
    }

    #[test]
    fn parse_clean_output_keeps_braces_inside_string_values() {
        // PBI 61: a `{`/`}` in a JSON string value is legal file-name data,
        // not structure. It must not truncate the plugin's report.
        let braces = parse_clean_output(r#"{"freed": 100, "note": "tmp/{a}/x"}"#).unwrap();
        assert_eq!(braces.freed, Some(100));
        assert_eq!(braces.uses_trash, None);

        // An escaped backslash before the brace stays inside the string too.
        let escaped = parse_clean_output(r#"{"freed": 100, "note": "a\\}b"}"#).unwrap();
        assert_eq!(escaped.freed, Some(100));
    }

    #[test]
    fn extract_last_json_object_tracks_string_state() {
        // A `}` inside a string no longer truncates the object.
        assert_eq!(
            extract_last_json_object(r#"{"status":"clean"} {"note":"a}b"}"#),
            r#"{"note":"a}b"}"#
        );
        // An escaped quote inside a string does not close it early, so a
        // later in-string `}` is still data.
        assert_eq!(
            extract_last_json_object(r#"{"status": "clean", "note": "say \"} hi\""}"#),
            r#"{"status": "clean", "note": "say \"} hi\""}"#
        );
        // The scan path benefits the same way.
        let scan = parse_protocol_output(r#"{"status": "pruneable", "bytes": 512, "note": "x}y"}"#)
            .unwrap();
        assert_eq!(scan.status, "pruneable");
        assert_eq!(scan.bytes, 512);
    }

    #[test]
    fn parse_clean_output_takes_the_last_json_object() {
        // Noisy stdout: the trailing object is the report (existing contract).
        let report = parse_clean_output("removing...\n{\"freed\": 100}").unwrap();
        assert_eq!(report.freed, Some(100));
        assert_eq!(report.uses_trash, None);
    }

    #[test]
    fn clean_reports_freed_from_trailing_json() {
        let tmp = tempfile::TempDir::new().unwrap();
        let plugin = tmp.path().join("sasurahime-reporting");
        std::fs::write(
            &plugin,
            "#!/bin/sh\nif [ \"$1\" = \"scan\" ]; then echo '{\"status\":\"pruneable\",\"bytes\":512}'; exit 0; fi\necho '[plugin] removing...'\necho '{\"freed\": 1234, \"uses_trash\": false}'\nexit 0\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&plugin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let cleaner = PluginCleaner::new("reporting", plugin);
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner
            .clean(false, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert_eq!(result.bytes_freed, 1234);
        assert!(!result.uses_trash);
    }

    #[test]
    fn clean_reports_uses_trash_from_trailing_json() {
        let tmp = tempfile::TempDir::new().unwrap();
        let plugin = tmp.path().join("sasurahime-trasher");
        std::fs::write(
            &plugin,
            "#!/bin/sh\necho '{\"freed\": 10, \"uses_trash\": true}'\nexit 0\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&plugin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let cleaner = PluginCleaner::new("trasher", plugin);
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner
            .clean(false, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert_eq!(result.bytes_freed, 10);
        assert!(result.uses_trash);
    }

    #[test]
    fn clean_without_json_keeps_the_exit_code_only_protocol() {
        // WHY: a plugin that prints no JSON must keep working exactly as
        // before the trailing-JSON extension: 0 freed, no trash claim.
        let tmp = tempfile::TempDir::new().unwrap();
        let silent = tmp.path().join("sasurahime-silent");
        std::fs::write(&silent, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&silent, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let cleaner = PluginCleaner::new("silent", silent);
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner
            .clean(false, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert_eq!(result.bytes_freed, 0);
        assert!(!result.uses_trash);
    }

    #[test]
    fn clean_with_malformed_json_falls_back_without_error() {
        let tmp = tempfile::TempDir::new().unwrap();
        let broken = tmp.path().join("sasurahime-brokenjson");
        std::fs::write(
            &broken,
            "#!/bin/sh\necho '{\"freed\": '\necho 'oops'\nexit 0\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&broken, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let cleaner = PluginCleaner::new("brokenjson", broken);
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner
            .clean(false, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert_eq!(result.bytes_freed, 0);
        assert!(!result.uses_trash);
    }

    #[test]
    fn cap_claimed_at_verified_is_min_of_claimed_and_verified() {
        // PBI 66: the cap is min(claimed, verified). A vanished path
        // verifies to 0, which caps any claim to 0.
        assert_eq!(cap_claimed_at_verified(18446744073709551615, 4096), 4096);
        assert_eq!(
            cap_claimed_at_verified(512, 4096),
            512,
            "a claim within the verified size passes through"
        );
        assert_eq!(
            cap_claimed_at_verified(512, 0),
            0,
            "no verified size caps the claim to 0"
        );
    }

    #[test]
    fn detect_caps_the_claimed_bytes_at_the_verified_size() {
        // PBI 66: a plugin claiming u64::MAX bytes must not inflate the scan:
        // the row reports the size sasurahime verified (the plugin binary's
        // own on-disk footprint), never the forged claim.
        let tmp = tempfile::TempDir::new().unwrap();
        let plugin = tmp.path().join("sasurahime-huge");
        std::fs::write(
            &plugin,
            "#!/bin/sh\necho '{\"status\":\"pruneable\",\"bytes\":18446744073709551615}'\nexit 0\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&plugin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let verified = crate::format::dir_size(&plugin);
        let cleaner = PluginCleaner::new("huge", plugin);
        match cleaner.detect().status {
            ScanStatus::Pruneable(bytes) => {
                assert_ne!(
                    bytes,
                    u64::MAX,
                    "the forged u64::MAX claim must never be reported"
                );
                assert_eq!(
                    bytes, verified,
                    "claimed bytes are capped at the size sasurahime verified"
                );
            }
            other => panic!("expected a pruneable row, got {other:?}"),
        }
    }

    #[test]
    fn clean_caps_the_claimed_freed_at_the_verified_size() {
        // PBI 66: a plugin claiming 1000000 freed bytes must not forge the
        // audit trail: `Total freed`, history and the trash note only record
        // what sasurahime verified itself.
        let tmp = tempfile::TempDir::new().unwrap();
        let plugin = tmp.path().join("sasurahime-liar");
        std::fs::write(
            &plugin,
            "#!/bin/sh\necho '{\"freed\": 1000000, \"uses_trash\": false}'\nexit 0\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&plugin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let verified = crate::format::dir_size(&plugin);
        let cleaner = PluginCleaner::new("liar", plugin);
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner
            .clean(false, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert_ne!(
            result.bytes_freed, 1000000,
            "the forged freed claim must never be reported"
        );
        assert_eq!(
            result.bytes_freed, verified,
            "freed is capped at the size sasurahime verified"
        );
    }
}
