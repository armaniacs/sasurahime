use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant, SystemTime};
use wait_timeout::ChildExt as _;

mod common;
use common::set_mtime;

struct Server {
    child: Child,
    port: u16,
    code: String,
    _tmp: tempfile::TempDir,
}

// WHY this exists: the web E2E tests are heavy (each spawns a `sasurahime
// web` child server and writes/deletes fixture files). Under `cargo test`
// the default harness runs all tests as threads of one process, so this
// mutex serializes them to avoid CPU and disk I/O contention. Under
// cargo-nextest it cannot serialize anything because each test runs in its
// own process. Introduced with the web E2E suite in 8443090; the
// serialization purpose is inferred from that harness behavior, as the
// introducing commit records no explicit reason.
static HEAVY: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn drain(pipe: std::process::ChildStdout) {
    use std::io::Read as _;
    let mut pipe = pipe;
    let mut buf = [0u8; 8192];
    while pipe.read(&mut buf).is_ok_and(|n| n > 0) {}
}

fn drain_stderr(pipe: std::process::ChildStderr) {
    use std::io::Read as _;
    let mut pipe = pipe;
    let mut buf = [0u8; 8192];
    while pipe.read(&mut buf).is_ok_and(|n| n > 0) {}
}

fn setup_home() -> tempfile::TempDir {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let config_dir = tmp.path().join(".config/sasurahime");
    std::fs::create_dir_all(&config_dir).expect("config dir");
    std::fs::write(config_dir.join("config.toml"), "trash_mode = false\n").expect("config file");
    tmp
}

fn spawn(extra: &[&str], tmp: tempfile::TempDir) -> Server {
    spawn_with_env(extra, tmp, &[])
}

fn spawn_with_env(extra: &[&str], tmp: tempfile::TempDir, envs: &[(&str, &str)]) -> Server {
    let bin = assert_cmd::cargo::cargo_bin("sasurahime");
    let mut cmd = Command::new(bin);
    cmd.arg("web")
        .arg("--no-open")
        .arg("--port")
        .arg("0")
        .args(extra)
        .env("HOME", tmp.path())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("spawn server");
    let stderr = child.stderr.take().expect("stderr");
    let mut reader = BufReader::new(stderr);
    let deadline = Instant::now() + Duration::from_secs(60);
    let (port, code) = loop {
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("timed out waiting for server URL");
        }
        let mut line = String::new();
        reader.read_line(&mut line).expect("stderr line");
        let line = line.trim().to_string();
        if let Some(rest) = line.strip_prefix("http://127.0.0.1:") {
            if let Some((port_part, code_part)) = rest.split_once("/#exchange=") {
                let port: u16 = port_part.parse().expect("port");
                assert_ne!(port, 0, "ephemeral port must resolve");
                break (port, code_part.to_string());
            }
        }
    };
    let stdout = child.stdout.take().expect("stdout");
    std::thread::spawn(move || drain(stdout));
    let rest = reader.into_inner();
    std::thread::spawn(move || drain_stderr(rest));
    Server {
        child,
        port,
        code,
        _tmp: tmp,
    }
}

fn start(extra: &[&str]) -> Server {
    let tmp = setup_home();
    spawn(extra, tmp)
}

fn send_raw(port: u16, bytes: &[u8]) -> Vec<u8> {
    let mut stream = TcpStream::connect(format!("127.0.0.1:{port}")).expect("connect to server");
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .expect("read timeout");
    stream.write_all(bytes).expect("write request");
    let mut out = Vec::new();
    stream.read_to_end(&mut out).expect("read response");
    out
}

fn parse_response(raw: &[u8]) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("header terminator");
    let (head, body) = raw.split_at(sep + 4);
    let head = String::from_utf8_lossy(head);
    let mut lines = head.lines();
    let status_line = lines.next().expect("status line");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse()
        .expect("status number");
    let headers = lines
        .filter_map(|line| {
            line.split_once(':')
                .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        })
        .collect();
    (status, headers, body.to_vec())
}

fn request(
    port: u16,
    method: &str,
    path: &str,
    token: Option<&str>,
    host: Option<&str>,
    with_origin: bool,
    body: &[u8],
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let host = host.map_or_else(
        || format!("127.0.0.1:{port}"),
        std::string::ToString::to_string,
    );
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n");
    if with_origin {
        head.push_str(&format!("Origin: http://127.0.0.1:{port}\r\n"));
    }
    if let Some(token) = token {
        head.push_str(&format!("X-Sasurahime-Token: {token}\r\n"));
    }
    if !body.is_empty() {
        head.push_str("Content-Type: application/json\r\n");
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    let mut bytes = head.into_bytes();
    bytes.extend_from_slice(body);
    parse_response(&send_raw(port, &bytes))
}

fn request_h(
    port: u16,
    method: &str,
    path: &str,
    token: Option<&str>,
    extra: &[(&str, &str)],
    body: &[u8],
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let host = format!("127.0.0.1:{port}");
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n");
    head.push_str(&format!("Origin: http://127.0.0.1:{port}\r\n"));
    if let Some(token) = token {
        head.push_str(&format!("X-Sasurahime-Token: {token}\r\n"));
    }
    for (key, value) in extra {
        head.push_str(&format!("{key}: {value}\r\n"));
    }
    if !body.is_empty() {
        head.push_str("Content-Type: application/json\r\n");
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    let mut bytes = head.into_bytes();
    bytes.extend_from_slice(body);
    parse_response(&send_raw(port, &bytes))
}

fn get(port: u16, path: &str, token: Option<&str>) -> (u16, Vec<(String, String)>, Vec<u8>) {
    request(port, "GET", path, token, None, false, &[])
}

fn post_json(
    port: u16,
    path: &str,
    token: Option<&str>,
    body: &[u8],
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    request(port, "POST", path, token, None, true, body)
}

fn json_body(raw: &[u8]) -> serde_json::Value {
    serde_json::from_slice(raw).expect("json body")
}

fn exchange(server: &Server) -> String {
    let payload = format!("{{\"code\":\"{}\"}}", server.code);
    let (status, _, body) = post_json(server.port, "/api/auth/exchange", None, payload.as_bytes());
    assert_eq!(status, 200, "exchange: {}", String::from_utf8_lossy(&body));
    let value = json_body(&body);
    let token = value["token"].as_str().expect("token").to_string();
    assert_eq!(token.len(), 64);
    token
}

/// Cap for one observation recorded by `poll_until`'s done closure. Large
/// bodies (full JSON documents) would otherwise explode the timeout panic
/// message, so longer observations are cut here.
const OBSERVATION_MAX_CHARS: usize = 200;

fn truncate_observation(observation: &str) -> String {
    if observation.chars().count() <= OBSERVATION_MAX_CHARS {
        return observation.to_string();
    }
    let mut cut: String = observation.chars().take(OBSERVATION_MAX_CHARS).collect();
    cut.push_str("...");
    cut
}

fn poll_until(timeout: Duration, step: Duration, mut done: impl FnMut() -> Option<String>) {
    let start = Instant::now();
    let deadline = start + timeout;
    loop {
        match done() {
            None => return,
            Some(observation) => {
                if Instant::now() > deadline {
                    // The observation that trips the deadline is the final one:
                    // the panic can only fire after done() returned Some, so
                    // there is always a last observation to report.
                    let elapsed = start.elapsed();
                    let last = truncate_observation(&observation);
                    panic!(
                        "poll_until timed out after {elapsed:?} (timeout {timeout:?}, \
                         step {step:?}); last observation: {last}"
                    );
                }
            }
        }
        std::thread::sleep(step);
    }
}

fn seed_old_logs(home: &Path, count: usize) {
    let dir = home.join(".local/share/kilo/log");
    std::fs::create_dir_all(&dir).expect("log dir");
    let old = SystemTime::now() - Duration::from_secs(30 * 86_400);
    let chunk = vec![b'x'; 1024];
    for i in 0..count {
        let path = dir.join(format!("old-{i}.log"));
        std::fs::write(&path, &chunk).expect("log file");
        set_mtime(&path, old);
    }
}

fn config_path(home: &Path) -> PathBuf {
    home.join(".config/sasurahime/config.toml")
}

#[test]
fn exchange_then_meta_fields() {
    let mut server = start(&[]);
    let token = exchange(&server);
    let (status, _, body) = get(server.port, "/api/meta", Some(&token));
    assert_eq!(status, 200);
    let value = json_body(&body);
    assert!(value["version"].is_string());
    assert_eq!(value["frozen"], false);
    assert_eq!(value["language"], "ja");
    assert!(value["target_count"].as_u64().unwrap_or(0) > 0);
    let (status, _, _) = get(server.port, "/api/meta", None);
    assert_eq!(status, 401);
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn evil_host_is_forbidden() {
    let mut server = start(&[]);
    let token = exchange(&server);
    let (status, _, _) = request(
        server.port,
        "GET",
        "/api/meta",
        Some(&token),
        Some("evil.com"),
        false,
        &[],
    );
    assert_eq!(status, 403);
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn exchange_code_single_use() {
    let mut server = start(&[]);
    let payload = format!("{{\"code\":\"{}\"}}", server.code);
    let (first, _, _) = post_json(server.port, "/api/auth/exchange", None, payload.as_bytes());
    assert_eq!(first, 200);
    let (second, _, body) = post_json(server.port, "/api/auth/exchange", None, payload.as_bytes());
    assert_eq!(second, 401);
    assert_eq!(json_body(&body)["error"]["code"], "invalid_code");
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn scan_refresh_flow() {
    let _heavy = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let mut server = start(&[]);
    let token = exchange(&server);
    let (status, _, body) = get(server.port, "/api/views/scan", Some(&token));
    assert_eq!(status, 200);
    let value = json_body(&body);
    assert!(value["stale"].is_boolean());
    let (status, _, _) = post_json(server.port, "/api/views/scan/refresh", Some(&token), &[]);
    assert_eq!(status, 202);
    poll_until(Duration::from_secs(90), Duration::from_millis(500), || {
        let (status, _, body) = get(server.port, "/api/views/scan", Some(&token));
        if status != 200 {
            return Some(format!("status={status}"));
        }
        let value = json_body(&body);
        let stale_cleared = value["stale"] == false;
        let has_targets = value["targets"].as_array().is_some_and(|t| !t.is_empty());
        if stale_cleared && has_targets {
            return None;
        }
        Some(format!(
            "status={status} stale_cleared={stale_cleared} has_targets={has_targets}"
        ))
    });
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn static_views_all_ok() {
    let mut server = start(&[]);
    let token = exchange(&server);
    for path in [
        "/api/views/targets",
        "/api/views/history",
        "/api/views/doctor",
        "/api/views/explore-map",
        "/api/views/config",
    ] {
        let (status, _, body) = get(server.port, path, Some(&token));
        assert_eq!(status, 200, "{path}: {}", String::from_utf8_lossy(&body));
    }
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn export_formats() {
    let mut server = start(&[]);
    let token = exchange(&server);
    let (status, _, body) = get(server.port, "/api/export/scan.csv", Some(&token));
    assert_eq!(status, 200);
    let text = String::from_utf8(body).expect("csv utf8");
    assert!(text.starts_with("name,size_bytes,status,risk,estimable\r\n"));
    assert!(text.contains("\r\n"));
    let (status, _, _) = get(server.port, "/api/export/scan.json", Some(&token));
    assert_eq!(status, 200);
    let (status, _, body) = get(server.port, "/api/export/snapshot.html", Some(&token));
    assert_eq!(status, 200);
    let html = String::from_utf8(body).expect("html utf8");
    assert!(!html.contains("<script"));
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn policy_preview_without_write() {
    let mut server = start(&[]);
    let token = exchange(&server);
    let home = server._tmp.path().to_path_buf();
    let before = std::fs::metadata(config_path(&home))
        .expect("config")
        .modified()
        .expect("mtime");
    let payload = br#"{"older_than_days":null,"larger_than_mb":null,"include_manual":false}"#;
    let (status, _, body) = post_json(server.port, "/api/policy/preview", Some(&token), payload);
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let value = json_body(&body);
    assert!(value["run"].is_array());
    assert!(value["skipped"].is_array());
    let after = std::fs::metadata(config_path(&home))
        .expect("config")
        .modified()
        .expect("mtime");
    assert_eq!(before, after);
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn jobs_lifecycle_with_duplicate_conflict() {
    let _heavy = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = setup_home();
    seed_old_logs(tmp.path(), 60);
    let mut server = spawn(&[], tmp);
    let token = exchange(&server);
    let payload = br#"{"target":"logs","dry_run":true}"#;
    let (status, _, body) = post_json(server.port, "/api/jobs", Some(&token), payload);
    assert_eq!(status, 202, "{}", String::from_utf8_lossy(&body));
    let job_id = json_body(&body)["job_id"].as_u64().expect("job id");
    let (status, _, body) = post_json(
        server.port,
        &format!("/api/jobs/{job_id}/confirm"),
        Some(&token),
        &[],
    );
    assert_eq!(status, 202, "{}", String::from_utf8_lossy(&body));
    let (status, _, _) = post_json(server.port, "/api/jobs", Some(&token), payload);
    assert_eq!(status, 409);
    poll_until(Duration::from_secs(90), Duration::from_millis(500), || {
        let (status, _, body) = get(server.port, &format!("/api/jobs/{job_id}"), Some(&token));
        if status == 200 && json_body(&body)["job"]["state"] == "done" {
            return None;
        }
        Some(format!(
            "status={status} body={}",
            String::from_utf8_lossy(&body)
        ))
    });
    let (status, _, body) = get(
        server.port,
        &format!("/api/jobs/{job_id}/events"),
        Some(&token),
    );
    assert_eq!(status, 200);
    assert!(String::from_utf8_lossy(&body).contains("event:"));
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn frozen_server_rejects_jobs_but_allows_preview() {
    let mut server = start(&["--frozen"]);
    let token = exchange(&server);
    let payload = br#"{"target":"logs","dry_run":true}"#;
    let (status, _, body) = post_json(server.port, "/api/jobs", Some(&token), payload);
    assert_eq!(status, 409);
    assert_eq!(json_body(&body)["error"]["code"], "frozen_mode");
    let preview = br#"{"older_than_days":null,"larger_than_mb":null,"include_manual":false}"#;
    let (status, _, _) = post_json(server.port, "/api/policy/preview", Some(&token), preview);
    assert_eq!(status, 200);
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn duplicate_host_header_is_forbidden() {
    let mut server = start(&[]);
    let token = exchange(&server);
    let raw = format!(
        "GET /api/meta HTTP/1.1\r\nHost: 127.0.0.1:{0}\r\nHost: 127.0.0.1:{0}\r\nX-Sasurahime-Token: {token}\r\nConnection: close\r\n\r\n",
        server.port
    );
    let response = send_raw(server.port, raw.as_bytes());
    let (status, _, _) = parse_response(&response);
    assert_eq!(status, 403);
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn origin_less_post_is_forbidden() {
    let mut server = start(&[]);
    let token = exchange(&server);
    let raw = format!(
        "POST /api/views/scan/refresh HTTP/1.1\r\nHost: 127.0.0.1:{0}\r\nX-Sasurahime-Token: {token}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        server.port
    );
    let response = send_raw(server.port, raw.as_bytes());
    let (status, _, _) = parse_response(&response);
    assert_eq!(status, 403);
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn kill_child_ends_process() {
    let mut server = start(&[]);
    let _ = exchange(&server);
    server.child.kill().expect("kill");
    let _ = server.child.wait();
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

type ParsedResponse = (u16, Vec<(String, String)>, Vec<u8>);

fn parse_response_opt(raw: &[u8]) -> Option<ParsedResponse> {
    let sep = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let (head, body) = raw.split_at(sep + 4);
    let head = String::from_utf8_lossy(head);
    let mut lines = head.lines();
    let status: u16 = lines.next()?.split_whitespace().nth(1)?.parse().ok()?;
    let headers = lines
        .filter_map(|line| {
            line.split_once(':')
                .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        })
        .collect();
    Some((status, headers, body.to_vec()))
}

#[test]
fn sigint_shutdown_exits_zero() {
    let mut server = start(&[]);
    let _ = exchange(&server);
    let pid = server.child.id() as libc::pid_t;
    unsafe {
        assert_eq!(libc::kill(pid, libc::SIGINT), 0, "SIGINT delivery");
    }
    let status = server
        .child
        .wait_timeout(Duration::from_secs(60))
        .expect("wait")
        .expect("process ended after SIGINT");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn sse_streams_live_frames() {
    let _heavy = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = setup_home();
    seed_old_logs(tmp.path(), 30);
    let mut server = spawn(&[], tmp);
    let token = exchange(&server);
    let payload = br#"{"target":"logs","dry_run":true}"#;
    let (status, _, body) = post_json(server.port, "/api/jobs", Some(&token), payload);
    assert_eq!(status, 202, "{}", String::from_utf8_lossy(&body));
    let job_id = json_body(&body)["job_id"].as_u64().expect("job id");
    let (status, _, _) = post_json(
        server.port,
        &format!("/api/jobs/{job_id}/confirm"),
        Some(&token),
        &[],
    );
    assert_eq!(status, 202);
    let raw = format!(
        "GET /api/jobs/{job_id}/events HTTP/1.1\r\nHost: 127.0.0.1:{0}\r\nX-Sasurahime-Token: {token}\r\nConnection: close\r\n\r\n",
        server.port
    );
    let mut stream =
        TcpStream::connect(format!("127.0.0.1:{}", server.port)).expect("events connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(90)))
        .expect("read timeout");
    stream.write_all(raw.as_bytes()).expect("events request");
    let mut out = Vec::new();
    stream.read_to_end(&mut out).expect("events stream");
    let text = String::from_utf8_lossy(&out);
    assert!(text.contains("event: started"), "started frame");
    assert!(text.contains("event: done"), "done frame");
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn concurrent_reads_during_job() {
    let _heavy = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = setup_home();
    seed_old_logs(tmp.path(), 30);
    let mut server = spawn(&[], tmp);
    let token = exchange(&server);
    let payload = br#"{"target":"logs","dry_run":true}"#;
    let (status, _, body) = post_json(server.port, "/api/jobs", Some(&token), payload);
    assert_eq!(status, 202, "{}", String::from_utf8_lossy(&body));
    let job_id = json_body(&body)["job_id"].as_u64().expect("job id");
    let (status, _, _) = post_json(
        server.port,
        &format!("/api/jobs/{job_id}/confirm"),
        Some(&token),
        &[],
    );
    assert_eq!(status, 202);
    let port = server.port;
    let mut handles = Vec::new();
    for _ in 0..8 {
        let token = token.clone();
        handles.push(std::thread::spawn(move || {
            for _ in 0..10 {
                let (status, _, _) = get(port, "/api/meta", Some(&token));
                assert_eq!(status, 200);
            }
        }));
    }
    for handle in handles {
        handle.join().expect("reader thread");
    }
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn config_put_round_trip_and_conflict() {
    let mut server = start(&[]);
    let token = exchange(&server);
    let (status, _, body) = get(server.port, "/api/views/config", Some(&token));
    assert_eq!(status, 200);
    let version = json_body(&body)["config_version"]
        .as_u64()
        .expect("version");
    let payload = format!(
        "{{\"version\":{version},\"fields\":{{\"logs_keep_days\":45,\"trash_mode\":true}}}}"
    );
    let (status, _, body) = post_json_raw(
        server.port,
        "/api/config",
        Some(&token),
        payload.as_bytes(),
        "PUT",
    );
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let new_version = json_body(&body)["config_version"]
        .as_u64()
        .expect("new version");
    assert_ne!(new_version, version);
    let (status, _, body) = get(server.port, "/api/views/config", Some(&token));
    assert_eq!(status, 200);
    assert_eq!(json_body(&body)["logs_keep_days"], 45);
    let stale = format!("{{\"version\":{version},\"fields\":{{\"logs_keep_days\":46}}}}");
    let (status, _, body) = post_json_raw(
        server.port,
        "/api/config",
        Some(&token),
        stale.as_bytes(),
        "PUT",
    );
    assert_eq!(status, 409);
    assert_eq!(json_body(&body)["error"]["code"], "config_conflict");
    let bad = format!("{{\"version\":{new_version},\"fields\":{{\"logs_keep_days\":0}}}}");
    let (status, _, _) = post_json_raw(
        server.port,
        "/api/config",
        Some(&token),
        bad.as_bytes(),
        "PUT",
    );
    assert_eq!(status, 400);
    let _ = server.child.kill();
    let _ = server.child.wait();
}

fn post_json_raw(
    port: u16,
    path: &str,
    token: Option<&str>,
    body: &[u8],
    method: &str,
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    request(port, method, path, token, None, true, body)
}

#[test]
fn config_put_accepts_web_ui_shaped_flat_payload() {
    let mut server = start(&[]);
    let token = exchange(&server);
    let (status, _, body) = get(server.port, "/api/views/config", Some(&token));
    assert_eq!(status, 200);
    let version = json_body(&body)["config_version"]
        .as_u64()
        .expect("version");

    let payload = format!(
        "{{\"version\":{version},\"fields\":{{\"trash_mode\":true,\"logs_keep_days\":45,\"policy_older_than_days\":30,\"policy_larger_than_mb\":100,\"policy_include_manual\":true}}}}"
    );
    let (status, _, body) = post_json_raw(
        server.port,
        "/api/config",
        Some(&token),
        payload.as_bytes(),
        "PUT",
    );
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let new_version = json_body(&body)["config_version"]
        .as_u64()
        .expect("new version");
    assert_ne!(new_version, version);

    let (status, _, body) = get(server.port, "/api/views/config", Some(&token));
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let view = json_body(&body);
    assert_eq!(view["trash_mode"], true);
    assert_eq!(view["logs_keep_days"], 45);
    assert_eq!(view["policy"]["older_than_days"], 30);
    assert_eq!(view["policy"]["larger_than_mb"], 100);
    assert_eq!(view["policy"]["include_manual"], true);

    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn config_put_accepts_cleared_thresholds_and_omitted_logs_keep_days() {
    let mut server = start(&[]);
    let token = exchange(&server);
    let (status, _, body) = get(server.port, "/api/views/config", Some(&token));
    assert_eq!(status, 200);
    let version = json_body(&body)["config_version"]
        .as_u64()
        .expect("version");

    let payload = format!(
        "{{\"version\":{version},\"fields\":{{\"trash_mode\":false,\"policy_older_than_days\":30,\"policy_larger_than_mb\":100,\"policy_include_manual\":false,\"logs_keep_days\":45}}}}"
    );
    let (status, _, body) = post_json_raw(
        server.port,
        "/api/config",
        Some(&token),
        payload.as_bytes(),
        "PUT",
    );
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let version = json_body(&body)["config_version"]
        .as_u64()
        .expect("version");

    let payload = format!(
        "{{\"version\":{version},\"fields\":{{\"trash_mode\":false,\"policy_older_than_days\":null,\"policy_larger_than_mb\":null,\"policy_include_manual\":false}}}}"
    );
    let (status, _, body) = post_json_raw(
        server.port,
        "/api/config",
        Some(&token),
        payload.as_bytes(),
        "PUT",
    );
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));

    let (status, _, body) = get(server.port, "/api/views/config", Some(&token));
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let view = json_body(&body);
    assert_eq!(view["trash_mode"], false);
    assert_eq!(view["logs_keep_days"], 45);
    assert!(view["policy"]["older_than_days"].is_null());
    assert!(view["policy"]["larger_than_mb"].is_null());
    assert_eq!(view["policy"]["include_manual"], false);

    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn config_put_rejects_contract_violations() {
    let mut server = start(&[]);
    let token = exchange(&server);
    let (status, _, body) = get(server.port, "/api/views/config", Some(&token));
    assert_eq!(status, 200);
    let version = json_body(&body)["config_version"]
        .as_u64()
        .expect("version");

    let cases: [(&str, &str); 3] = [
        (
            &format!("{{\"version\":{version},\"fields\":{{\"trash_mode\":\"true\"}}}}"),
            "invalid_body",
        ),
        (
            &format!("{{\"version\":{version},\"fields\":{{\"policy\":{{\"present\":true}}}}}}"),
            "invalid_field",
        ),
        (
            &format!("{{\"version\":{version},\"fields\":{{\"logs_keep_days\":null}}}}"),
            "invalid_body",
        ),
    ];

    for (payload, expected_code) in cases {
        let (status, _, body) = post_json_raw(
            server.port,
            "/api/config",
            Some(&token),
            payload.as_bytes(),
            "PUT",
        );
        assert_eq!(
            status,
            400,
            "payload={payload} body={}",
            String::from_utf8_lossy(&body)
        );
        assert_eq!(
            json_body(&body)["error"]["code"],
            expected_code,
            "payload={payload}"
        );
    }

    let (status, _, body) = get(server.port, "/api/views/config", Some(&token));
    assert_eq!(status, 200);
    assert_eq!(json_body(&body)["trash_mode"], false);

    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn job_cancel_preview_then_confirm_conflict() {
    let mut server = start(&[]);
    let token = exchange(&server);
    let payload = br#"{"target":"logs","dry_run":true}"#;
    let (status, _, body) = post_json(server.port, "/api/jobs", Some(&token), payload);
    assert_eq!(status, 202, "{}", String::from_utf8_lossy(&body));
    let job_id = json_body(&body)["job_id"].as_u64().expect("job id");
    let (status, _, _) = post_json(
        server.port,
        &format!("/api/jobs/{job_id}/cancel"),
        Some(&token),
        &[],
    );
    assert_eq!(status, 200);
    let (status, _, _) = post_json(
        server.port,
        &format!("/api/jobs/{job_id}/confirm"),
        Some(&token),
        &[],
    );
    assert_eq!(status, 409);
    let (status, _, body) = get(server.port, &format!("/api/jobs/{job_id}"), Some(&token));
    assert_eq!(status, 200);
    assert_eq!(json_body(&body)["job"]["state"], "cancelled");
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn unknown_job_ids_are_404() {
    let mut server = start(&[]);
    let token = exchange(&server);
    for path in [
        "/api/jobs/999999".to_string(),
        "/api/jobs/abc".to_string(),
        "/api/jobs/999999/confirm".to_string(),
        "/api/jobs/999999/cancel".to_string(),
        "/api/jobs/999999/events".to_string(),
    ] {
        let method = if path.ends_with("/confirm") || path.ends_with("/cancel") {
            "POST"
        } else {
            "GET"
        };
        let origin = method == "POST";
        let (status, _, _) = request(server.port, method, &path, Some(&token), None, origin, &[]);
        assert_eq!(status, 404, "{path}");
    }
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn job_creation_validation_rejects() {
    let mut server = start(&[]);
    let token = exchange(&server);
    let (status, _, _) = post_json(
        server.port,
        "/api/jobs",
        Some(&token),
        br#"{"target":"logs","dry_run":false}"#,
    );
    assert_eq!(status, 400);
    let (status, _, body) = post_json(
        server.port,
        "/api/jobs",
        Some(&token),
        br#"{"target":"no-such-target","dry_run":true}"#,
    );
    assert_eq!(status, 404, "{}", String::from_utf8_lossy(&body));
    let (status, _, _) = post_json(
        server.port,
        "/api/jobs",
        Some(&token),
        br#"{"dry_run":true}"#,
    );
    assert_eq!(status, 400);
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn head_returns_headers_without_body() {
    let mut server = start(&[]);
    let token = exchange(&server);
    let (status, headers, body) = request(
        server.port,
        "HEAD",
        "/api/meta",
        Some(&token),
        None,
        false,
        &[],
    );
    assert_eq!(status, 200);
    assert!(body.is_empty());
    assert!(header(&headers, "content-type").is_some());
    let (status, _, body) = request(server.port, "HEAD", "/", None, None, false, &[]);
    assert_eq!(status, 200);
    assert!(body.is_empty());
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn oversized_body_is_rejected() {
    let mut server = start(&[]);
    let big = vec![b'x'; 70_000];
    let (status, _, _) = post_json(server.port, "/api/auth/exchange", None, &big);
    assert_eq!(status, 413);
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn invalid_json_body_is_400() {
    let mut server = start(&[]);
    let token = exchange(&server);
    let (status, _, body) = post_json(server.port, "/api/policy/preview", Some(&token), b"{bad");
    assert_eq!(status, 400, "{}", String::from_utf8_lossy(&body));
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn unknown_path_is_404_envelope() {
    let mut server = start(&[]);
    let token = exchange(&server);
    let (status, _, body) = get(server.port, "/api/nope", Some(&token));
    assert_eq!(status, 404);
    assert_eq!(json_body(&body)["error"]["code"], "not_found");
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn asset_traversal_never_succeeds() {
    let mut server = start(&[]);
    let _ = exchange(&server);
    for path in ["/../Cargo.toml", "/..%2fCargo.toml", "/%2e%2e/Cargo.toml"] {
        let raw = format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{0}\r\nConnection: close\r\n\r\n",
            server.port
        );
        let response = send_raw(server.port, raw.as_bytes());
        if let Some((status, _, body)) = parse_response_opt(&response) {
            assert_ne!(status, 200, "{path}");
            assert!(!String::from_utf8_lossy(&body).contains("[package]"));
        }
    }
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn scan_matches_cli_json() {
    let _heavy = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = setup_home();
    let home = tmp.path().to_path_buf();
    seed_old_logs(&home, 15);
    let mut server = spawn(&[], tmp);
    let token = exchange(&server);
    poll_until(Duration::from_secs(90), Duration::from_millis(500), || {
        let (status, _, body) = get(server.port, "/api/views/scan", Some(&token));
        if status != 200 {
            return Some(format!("status={status}"));
        }
        let value = json_body(&body);
        let stale_cleared = value["stale"] == false;
        let has_targets = value["targets"].as_array().is_some_and(|t| !t.is_empty());
        if stale_cleared && has_targets {
            return None;
        }
        Some(format!(
            "status={status} stale_cleared={stale_cleared} has_targets={has_targets}"
        ))
    });
    let (status, _, body) = get(server.port, "/api/views/scan", Some(&token));
    assert_eq!(status, 200);
    let mut api_names: Vec<String> = json_body(&body)["targets"]
        .as_array()
        .expect("targets")
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_string))
        .collect();
    api_names.sort();
    let bin = assert_cmd::cargo::cargo_bin("sasurahime");
    let output = Command::new(bin)
        .arg("scan")
        .arg("--json")
        .env("HOME", &home)
        .output()
        .expect("scan --json");
    assert!(output.status.success());
    let doc: serde_json::Value = serde_json::from_slice(&output.stdout).expect("cli json");
    let mut cli_names: Vec<String> = doc["targets"]
        .as_array()
        .expect("cli targets")
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_string))
        .collect();
    cli_names.sort();
    assert_eq!(api_names, cli_names);
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn history_records_completed_job() {
    let _heavy = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = setup_home();
    seed_old_logs(tmp.path(), 30);
    let mut server = spawn(&[], tmp);
    let token = exchange(&server);
    let payload = br#"{"target":"logs","dry_run":true}"#;
    let (status, _, body) = post_json(server.port, "/api/jobs", Some(&token), payload);
    assert_eq!(status, 202, "{}", String::from_utf8_lossy(&body));
    let job_id = json_body(&body)["job_id"].as_u64().expect("job id");
    let (status, _, _) = post_json(
        server.port,
        &format!("/api/jobs/{job_id}/confirm"),
        Some(&token),
        &[],
    );
    assert_eq!(status, 202);
    poll_until(Duration::from_secs(90), Duration::from_millis(500), || {
        let (status, _, body) = get(server.port, &format!("/api/jobs/{job_id}"), Some(&token));
        if status == 200 && json_body(&body)["job"]["state"] == "done" {
            return None;
        }
        Some(format!(
            "status={status} body={}",
            String::from_utf8_lossy(&body)
        ))
    });
    let (status, _, body) = get(server.port, "/api/views/history", Some(&token));
    assert_eq!(status, 200);
    let entries = json_body(&body)["entries"]
        .as_array()
        .expect("entries")
        .clone();
    assert!(entries.iter().any(|e| e["cleaner"] == "logs"));
    let timeseries = json_body(&body)["timeseries"]
        .as_array()
        .expect("timeseries")
        .clone();
    assert!(!timeseries.is_empty());
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn web_job_real_clean_appends_one_cli_shaped_history_row() {
    let _heavy = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = setup_home();
    let home = tmp.path().to_path_buf();
    let history_path = home.join(".local/share/sasurahime/history.json");

    // Given: history.json already holds one CLI-clean entry (both routes must
    // produce the same shape), and fresh logs debris for the web job to free.
    seed_old_logs(tmp.path(), 30);
    let cli = common::sasurahime(tmp.path())
        .args(["clean", "logs"])
        .output()
        .expect("CLI clean runs");
    assert!(cli.status.success(), "CLI clean failed");
    let before = read_history_rows(&history_path);
    assert_eq!(before.len(), 1, "the CLI clean must have recorded one row");
    assert!(
        before[0]["freed_bytes"].as_u64().unwrap_or(0) > 0,
        "CLI fixture must free bytes"
    );
    seed_old_logs(tmp.path(), 30);

    // When: a web job runs the same target as a real clean and succeeds.
    let mut server = spawn(&[], tmp);
    let token = exchange(&server);
    let payload = br#"{"target":"logs","dry_run":true}"#;
    let (status, _, body) = post_json(server.port, "/api/jobs", Some(&token), payload);
    assert_eq!(status, 202, "{}", String::from_utf8_lossy(&body));
    let job_id = json_body(&body)["job_id"].as_u64().expect("job id");
    let (status, _, body) = post_json(
        server.port,
        &format!("/api/jobs/{job_id}/confirm"),
        Some(&token),
        &[],
    );
    assert_eq!(status, 202, "{}", String::from_utf8_lossy(&body));
    poll_until(Duration::from_secs(90), Duration::from_millis(500), || {
        let (status, _, body) = get(server.port, &format!("/api/jobs/{job_id}"), Some(&token));
        if status == 200 && json_body(&body)["job"]["state"] == "done" {
            return None;
        }
        Some(format!(
            "status={status} body={}",
            String::from_utf8_lossy(&body)
        ))
    });
    let (_, _, body) = get(server.port, &format!("/api/jobs/{job_id}"), Some(&token));
    let job = json_body(&body)["job"].clone();

    // Then: exactly one row is appended, shaped like the CLI row (same keys,
    // owner-written fields), and visible in the history view and in stats.
    // The row is identified by the job outcome, not by a timestamp delta:
    // the owner writes second-granularity RFC3339 stamps, so a fast run can
    // land in the same second as the CLI row.
    let after = read_history_rows(&history_path);
    assert_eq!(after.len(), 2, "exactly one row must be appended");
    let job_freed = job["freed_bytes"].as_u64().expect("job freed bytes");
    assert!(
        job_freed > 0,
        "fixture must free bytes (zero-byte runs are never recorded)"
    );
    let web_row = after
        .iter()
        .find(|e| e["freed_bytes"].as_u64() == Some(job_freed))
        .expect("the appended web row must carry the job's freed bytes");
    let keys = |v: &serde_json::Value| {
        v.as_object()
            .expect("history row object")
            .keys()
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(
        keys(web_row),
        keys(&before[0]),
        "web row must be CLI-shaped"
    );
    assert_eq!(web_row["cleaner"], "logs");
    let web_freed = web_row["freed_bytes"].as_u64().expect("web freed bytes");
    assert_eq!(
        web_row["skipped_count"], job["skipped"],
        "history must match the job outcome"
    );
    assert_eq!(web_row["moved_to_trash"], false);
    assert!(sasurahime::history::is_rfc3339_local_offset_shape(
        web_row["timestamp"].as_str().expect("web timestamp")
    ));

    let (status, _, body) = get(server.port, "/api/views/history", Some(&token));
    assert_eq!(status, 200);
    let hv = json_body(&body);
    let entries = hv["entries"].as_array().expect("entries");
    assert!(
        entries
            .iter()
            .any(|e| e["timestamp"] == web_row["timestamp"]
                && e["freed_bytes"] == web_row["freed_bytes"]),
        "the web row must be visible in /api/views/history"
    );

    let expected_total = sasurahime::format::format_bytes(
        before[0]["freed_bytes"].as_u64().unwrap_or(0) + web_freed,
    );
    let out = common::sasurahime(&home)
        .args(["stats"])
        .output()
        .expect("stats runs");
    assert!(out.status.success(), "stats failed");
    let stats_text = String::from_utf8_lossy(&out.stdout);
    assert!(
        stats_text.contains(&expected_total),
        "stats total must include the web-job bytes ({expected_total}): {stats_text}"
    );
    let runs_line = stats_text
        .lines()
        .find(|l| l.contains("Runs:"))
        .expect("stats must print a Runs line");
    let runs: String = runs_line
        .rsplit(':')
        .next()
        .unwrap_or_default()
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    assert_eq!(
        runs, "2",
        "stats must count both the CLI and the web run: {stats_text}"
    );

    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn web_preview_batch_preview_and_cancel_record_no_history() {
    let _heavy = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = setup_home();
    let history_path = tmp.path().join(".local/share/sasurahime/history.json");
    seed_old_logs(tmp.path(), 30);
    let mut server = spawn(&[], tmp);
    let token = exchange(&server);

    // Preview job (dry-run): the create response carries the preview shape.
    // (The logs cleaner reports 0 freed on dry-run — the ledger measures on
    // real deletion — so the pin here is the absence of history rows, not
    // the byte count.)
    let payload = br#"{"target":"logs","dry_run":true}"#;
    let (status, _, body) = post_json(server.port, "/api/jobs", Some(&token), payload);
    assert_eq!(status, 202, "{}", String::from_utf8_lossy(&body));
    assert!(
        json_body(&body)["preview"]["freed_bytes"]
            .as_u64()
            .is_some(),
        "preview response must carry the freed-bytes field"
    );

    // Batch preview (dry-run items).
    let batch = br#"{"items":[{"target":"logs","sub":null},{"target":"uv","sub":null}]}"#;
    let (status, _, body) = post_json(server.port, "/api/batches", Some(&token), batch);
    assert_eq!(status, 202, "{}", String::from_utf8_lossy(&body));
    let batch_id = json_body(&body)["batch_id"].as_u64().expect("batch id");
    poll_until(Duration::from_secs(90), Duration::from_millis(500), || {
        let (status, _, body) = get(
            server.port,
            &format!("/api/batches/{batch_id}"),
            Some(&token),
        );
        if status == 200 && json_body(&body)["batch"]["state"] == "ready" {
            return None;
        }
        Some(format!(
            "status={status} body={}",
            String::from_utf8_lossy(&body)
        ))
    });

    // Cancel a preview job before it can ever run.
    let (status, _, body) = post_json(server.port, "/api/jobs", Some(&token), payload);
    assert_eq!(status, 202, "{}", String::from_utf8_lossy(&body));
    let cancel_id = json_body(&body)["job_id"].as_u64().expect("job id");
    let (status, _, body) = post_json(
        server.port,
        &format!("/api/jobs/{cancel_id}/cancel"),
        Some(&token),
        &[],
    );
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));

    assert!(
        !history_path.exists(),
        "previews, batch previews and cancels must never write history"
    );
    let _ = server.child.kill();
    let _ = server.child.wait();
}

fn read_history_rows(path: &Path) -> Vec<serde_json::Value> {
    let text = std::fs::read_to_string(path).expect("history.json readable");
    serde_json::from_str(&text).expect("history.json is a JSON array")
}

#[test]
fn events_require_auth() {
    let mut server = start(&[]);
    let (status, _, _) = get(server.port, "/api/jobs/1/events", None);
    assert_eq!(status, 401);
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn snapshot_html_carries_no_secrets() {
    let mut server = start(&[]);
    let token = exchange(&server);
    let (status, _, body) = get(server.port, "/api/export/snapshot.html", Some(&token));
    assert_eq!(status, 200);
    let html = String::from_utf8(body).expect("html utf8");
    assert!(!html.contains(&token));
    assert!(!html.contains("exchange="));
    assert!(!html.contains("X-Sasurahime-Token"));
    assert!(!html.contains("127.0.0.1"));
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn index_serves_shell_with_csp() {
    let mut server = start(&[]);
    let (status, headers, body) = get(server.port, "/", None);
    assert_eq!(status, 200);
    assert!(header(&headers, "content-type").is_some_and(|v| v.contains("text/html")));
    assert!(header(&headers, "content-security-policy").is_some_and(|v| v.contains("default-src")));
    assert!(String::from_utf8_lossy(&body).contains("<script type=\"module\""));
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn jobs_reject_unsupported_special_targets() {
    let mut server = start(&[]);
    let token = exchange(&server);
    for target in ["all", "caches", "trash"] {
        let payload = format!(r#"{{"target":"{target}","dry_run":true}}"#);
        let (status, _, body) =
            post_json(server.port, "/api/jobs", Some(&token), payload.as_bytes());
        assert_eq!(
            status,
            400,
            "target {target}: {}",
            String::from_utf8_lossy(&body)
        );
        let v = json_body(&body);
        assert_eq!(v["error"]["code"], "unsupported_target", "target {target}");
        assert!(
            v["error"]["message"]
                .as_str()
                .is_some_and(|m| !m.is_empty()),
            "target {target}: error message should be non-empty"
        );
        assert!(v.get("job_id").is_none(), "target {target}: no job_id");
        assert!(v.get("preview").is_none(), "target {target}: no preview");
    }

    let payload = br#"{"target":"all","dry_run":false}"#;
    let (status, _, body) = post_json(server.port, "/api/jobs", Some(&token), payload);
    assert_eq!(
        status,
        400,
        "unsupported target should take precedence over dry_run validation: {}",
        String::from_utf8_lossy(&body)
    );
    let v = json_body(&body);
    assert_eq!(v["error"]["code"], "unsupported_target");
    assert!(
        v["error"]["message"]
            .as_str()
            .is_some_and(|m| !m.is_empty()),
        "error message should be non-empty"
    );
    assert!(v.get("job_id").is_none(), "no job_id");
    assert!(v.get("preview").is_none(), "no preview");
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn views_targets_excludes_unsupported_special_targets() {
    let mut server = start(&[]);
    let token = exchange(&server);
    let (status, _, body) = get(server.port, "/api/views/targets", Some(&token));
    assert_eq!(status, 200);
    let v = json_body(&body);
    let names: Vec<&str> = v["targets"]
        .as_array()
        .expect("targets array")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    for forbidden in ["all", "caches", "trash"] {
        assert!(
            !names.contains(&forbidden),
            "targets should not include {forbidden}"
        );
    }
    assert!(names.contains(&"uv"), "should still include normal targets");
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn jobs_create_supported_target_still_works() {
    let _heavy = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = setup_home();
    seed_old_logs(tmp.path(), 60);
    let mut server = spawn(&[], tmp);
    let token = exchange(&server);
    let payload = br#"{"target":"logs","dry_run":true}"#;
    let (status, _, body) = post_json(server.port, "/api/jobs", Some(&token), payload);
    assert_eq!(status, 202, "{}", String::from_utf8_lossy(&body));
    let v = json_body(&body);
    assert!(v["job_id"].as_u64().is_some());
    assert!(v["preview"]["freed_bytes"].as_u64().is_some());
    let _ = server.child.kill();
    let _ = server.child.wait();
}

fn post_with_headers(
    port: u16,
    path: &str,
    with_origin: bool,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut head =
        format!("POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    if with_origin {
        head.push_str(&format!("Origin: http://127.0.0.1:{port}\r\n"));
    }
    for (k, v) in extra_headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    head.push_str("\r\n");
    let mut bytes = head.into_bytes();
    bytes.extend_from_slice(body);
    parse_response(&send_raw(port, &bytes))
}

#[test]
fn exchange_sets_resume_cookie_and_resume_reissues_token() {
    let mut server = start(&[]);
    let payload = format!("{{\"code\":\"{}\"}}", server.code);
    let (status, headers, body) =
        post_json(server.port, "/api/auth/exchange", None, payload.as_bytes());
    assert_eq!(status, 200, "exchange: {}", String::from_utf8_lossy(&body));
    let original_token = json_body(&body)["token"]
        .as_str()
        .expect("token")
        .to_string();
    assert_eq!(original_token.len(), 64);

    let set_cookie = header(&headers, "set-cookie").expect("Set-Cookie header");
    assert!(
        set_cookie.contains("sasurahime_resume="),
        "Set-Cookie missing cookie name: {set_cookie}"
    );
    assert!(
        set_cookie.contains("HttpOnly"),
        "Set-Cookie missing HttpOnly: {set_cookie}"
    );
    assert!(
        set_cookie.contains("SameSite=Strict"),
        "Set-Cookie missing SameSite=Strict: {set_cookie}"
    );
    assert!(
        set_cookie.contains("Path=/api/auth/resume"),
        "Set-Cookie missing Path=/api/auth/resume: {set_cookie}"
    );
    assert!(
        !set_cookie.contains("Secure"),
        "Set-Cookie must not set Secure over HTTP: {set_cookie}"
    );

    let cookie_pair = set_cookie
        .split(';')
        .next()
        .expect("cookie pair")
        .trim()
        .to_string();
    let cookie_secret = cookie_pair
        .strip_prefix("sasurahime_resume=")
        .expect("cookie prefix");
    assert_eq!(cookie_secret.len(), 64);
    assert_ne!(cookie_secret, original_token);

    let (status, _, body) = post_with_headers(
        server.port,
        "/api/auth/resume",
        true,
        &[("Cookie", &cookie_pair), ("X-Sasurahime-Intent", "resume")],
        &[],
    );
    assert_eq!(status, 200, "resume: {}", String::from_utf8_lossy(&body));
    let resumed_token = json_body(&body)["token"]
        .as_str()
        .expect("resumed token")
        .to_string();
    assert_eq!(resumed_token, original_token);

    let (status, _, _) = get(server.port, "/api/meta", Some(&resumed_token));
    assert_eq!(status, 200);

    // Missing Origin -> 403
    let (status, _, _) = post_with_headers(
        server.port,
        "/api/auth/resume",
        false,
        &[("Cookie", &cookie_pair), ("X-Sasurahime-Intent", "resume")],
        &[],
    );
    assert_eq!(status, 403);

    // Missing X-Sasurahime-Intent -> 401
    let (status, _, _) = post_with_headers(
        server.port,
        "/api/auth/resume",
        true,
        &[("Cookie", &cookie_pair)],
        &[],
    );
    assert_eq!(status, 401);

    // Wrong cookie -> 401
    let wrong_cookie = format!("sasurahime_resume={}", "0".repeat(64));
    let (status, _, _) = post_with_headers(
        server.port,
        "/api/auth/resume",
        true,
        &[("Cookie", &wrong_cookie), ("X-Sasurahime-Intent", "resume")],
        &[],
    );
    assert_eq!(status, 401);

    // Missing cookie -> 401
    let (status, _, _) = post_with_headers(
        server.port,
        "/api/auth/resume",
        true,
        &[("X-Sasurahime-Intent", "resume")],
        &[],
    );
    assert_eq!(status, 401);

    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn shutdown_endpoint_stops_server_cleanly_including_frozen() {
    for extra in [&[][..], &["--frozen"][..]] {
        let mut server = start(extra);
        let token = exchange(&server);

        let (status, _, _) = post_json(server.port, "/api/server/shutdown", None, &[]);
        assert_eq!(status, 401);

        let (status, _, _) = post_with_headers(
            server.port,
            "/api/server/shutdown",
            false,
            &[("X-Sasurahime-Token", &token)],
            &[],
        );
        assert_eq!(status, 403);

        let (status, _, body) = post_json(server.port, "/api/server/shutdown", Some(&token), &[]);
        assert_eq!(status, 200, "shutdown: {}", String::from_utf8_lossy(&body));
        assert_eq!(json_body(&body)["shutting_down"], true);

        let exit_status = server
            .child
            .wait_timeout(Duration::from_secs(15))
            .expect("wait_timeout")
            .expect("server should exit after shutdown");
        assert_eq!(exit_status.code(), Some(0));
    }
}

#[test]
fn scan_status_and_events_require_auth_and_stream_digest_to_done() {
    let _heavy = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let mut server = start(&[]);
    let token = exchange(&server);

    // Unauthenticated requests -> 401
    let (status, _, _) = get(server.port, "/api/views/scan/status", None);
    assert_eq!(status, 401);
    let (status, _, _) = get(server.port, "/api/views/scan/events", None);
    assert_eq!(status, 401);

    // Authenticated status -> 200 JSON
    let (status, _, body) = get(server.port, "/api/views/scan/status", Some(&token));
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let status_json = json_body(&body);
    assert!(status_json["scanning"].is_boolean());
    assert!(status_json["stale"].is_boolean());

    // Trigger refresh and stream /api/views/scan/events over TCP
    let (status, _, _) = post_json(server.port, "/api/views/scan/refresh", Some(&token), &[]);
    assert_eq!(status, 202);

    let raw = format!(
        "GET /api/views/scan/events HTTP/1.1\r\nHost: 127.0.0.1:{0}\r\nX-Sasurahime-Token: {token}\r\nConnection: close\r\n\r\n",
        server.port
    );
    let mut stream =
        TcpStream::connect(format!("127.0.0.1:{}", server.port)).expect("scan events connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(90)))
        .expect("read timeout");
    stream.write_all(raw.as_bytes()).expect("scan events req");
    let mut out = Vec::new();
    stream.read_to_end(&mut out).expect("scan events read");
    let text = String::from_utf8_lossy(&out);
    assert!(text.contains("200 OK"), "expected 200 OK, got: {text}");
    assert!(
        text.to_ascii_lowercase().contains("text/event-stream"),
        "expected text/event-stream, got: {text}"
    );
    assert!(
        text.contains("event: digest"),
        "expected digest frame: {text}"
    );
    assert!(text.contains("event: done"), "expected done frame: {text}");
    assert!(
        text.contains("\"phase\":\"scan\""),
        "expected scan phase in digest: {text}"
    );

    let (status, _, body) = get(server.port, "/api/views/scan/status", Some(&token));
    assert_eq!(status, 200);
    let after = json_body(&body);
    assert_eq!(after["scanning"], false);
    assert_eq!(after["stale"], false);

    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn jobs_preview_async_streams_digest_and_allows_confirm() {
    let _heavy = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = setup_home();
    seed_old_logs(tmp.path(), 30);
    let mut server = spawn(&[], tmp);
    let token = exchange(&server);

    // Auth required
    let (status, _, _) = post_json(
        server.port,
        "/api/jobs/preview",
        None,
        br#"{"target":"logs"}"#,
    );
    assert_eq!(status, 401);

    // Start async preview
    let (status, _, body) = post_json(
        server.port,
        "/api/jobs/preview",
        Some(&token),
        br#"{"target":"logs"}"#,
    );
    assert_eq!(status, 202, "{}", String::from_utf8_lossy(&body));
    let v = json_body(&body);
    let job_id = v["job_id"].as_u64().expect("job_id");
    assert_eq!(v["state"], "previewing");

    // Stream preview SSE to completion
    let raw = format!(
        "GET /api/jobs/{job_id}/events HTTP/1.1\r\nHost: 127.0.0.1:{0}\r\nX-Sasurahime-Token: {token}\r\nConnection: close\r\n\r\n",
        server.port
    );
    let mut stream =
        TcpStream::connect(format!("127.0.0.1:{}", server.port)).expect("preview events connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .expect("read timeout");
    stream
        .write_all(raw.as_bytes())
        .expect("preview events req");
    let mut out = Vec::new();
    stream.read_to_end(&mut out).expect("preview events read");
    let text = String::from_utf8_lossy(&out);
    assert!(
        text.contains("event: preview"),
        "expected preview event: {text}"
    );
    assert!(text.contains("event: done"), "expected done event: {text}");

    let (status, _, body) = get(server.port, &format!("/api/jobs/{job_id}"), Some(&token));
    assert_eq!(status, 200);
    let job_json = json_body(&body);
    assert_eq!(job_json["job"]["state"], "preview");
    assert!(job_json["job"]["freed_bytes"].as_u64().is_some());

    // Confirm and run actual clean
    let (status, _, _) = post_json(
        server.port,
        &format!("/api/jobs/{job_id}/confirm"),
        Some(&token),
        &[],
    );
    assert_eq!(status, 202);
    poll_until(Duration::from_secs(60), Duration::from_millis(250), || {
        let (status, _, body) = get(server.port, &format!("/api/jobs/{job_id}"), Some(&token));
        if status == 200 && json_body(&body)["job"]["state"] == "done" {
            return None;
        }
        Some(format!(
            "status={status} body={}",
            String::from_utf8_lossy(&body)
        ))
    });

    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn batches_async_preview_streams_digest_and_returns_results() {
    let _heavy = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = setup_home();
    seed_old_logs(tmp.path(), 30);
    let mut server = spawn(&[], tmp);
    let token = exchange(&server);

    let payload = br#"{"items":[{"target":"logs","sub":null},{"target":"uv","sub":null}]}"#;
    let (status, _, body) = post_json(server.port, "/api/batches", Some(&token), payload);
    assert_eq!(status, 202, "{}", String::from_utf8_lossy(&body));
    let batch_id = json_body(&body)["batch_id"].as_u64().expect("batch_id");
    assert_eq!(json_body(&body)["state"], "previewing");

    let raw = format!(
        "GET /api/batches/{batch_id}/events HTTP/1.1\r\nHost: 127.0.0.1:{0}\r\nX-Sasurahime-Token: {token}\r\nConnection: close\r\n\r\n",
        server.port
    );
    let mut stream =
        TcpStream::connect(format!("127.0.0.1:{}", server.port)).expect("batch events connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .expect("read timeout");
    stream.write_all(raw.as_bytes()).expect("batch events req");
    let mut out = Vec::new();
    stream.read_to_end(&mut out).expect("batch events read");
    let text = String::from_utf8_lossy(&out);
    assert!(
        text.contains("event: digest"),
        "expected digest event: {text}"
    );
    assert!(text.contains("event: done"), "expected done event: {text}");

    let (status, _, body) = get(
        server.port,
        &format!("/api/batches/{batch_id}"),
        Some(&token),
    );
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let batch = json_body(&body);
    assert_eq!(batch["batch"]["state"], "ready");
    let results = batch["batch"]["results"].as_array().expect("results array");
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["target"], "logs");
    assert!(results[0]["job_id"].as_u64().is_some());
    assert!(results[0]["preview"]["freed_bytes"].as_u64().is_some());
    assert_eq!(results[1]["target"], "uv");

    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn frozen_rejects_async_preview_and_batches() {
    let mut server = start(&["--frozen"]);
    let token = exchange(&server);

    let (status, _, body) = post_json(
        server.port,
        "/api/jobs/preview",
        Some(&token),
        br#"{"target":"logs"}"#,
    );
    assert_eq!(status, 409);
    assert_eq!(json_body(&body)["error"]["code"], "frozen_mode");

    let (status, _, body) = post_json(
        server.port,
        "/api/batches",
        Some(&token),
        br#"{"items":[{"target":"logs"}]}"#,
    );
    assert_eq!(status, 409);
    assert_eq!(json_body(&body)["error"]["code"], "frozen_mode");

    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn jobs_events_stream_delivers_digest_during_execution() {
    let _heavy = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = setup_home();
    seed_old_logs(tmp.path(), 30);
    let mut server = spawn(&[], tmp);
    let token = exchange(&server);

    let (status, _, body) = post_json(
        server.port,
        "/api/jobs",
        Some(&token),
        br#"{"target":"logs","dry_run":true}"#,
    );
    assert_eq!(status, 202);
    let job_id = json_body(&body)["job_id"].as_u64().expect("job_id");
    let (status, _, _) = post_json(
        server.port,
        &format!("/api/jobs/{job_id}/confirm"),
        Some(&token),
        &[],
    );
    assert_eq!(status, 202);

    let raw = format!(
        "GET /api/jobs/{job_id}/events HTTP/1.1\r\nHost: 127.0.0.1:{0}\r\nX-Sasurahime-Token: {token}\r\nConnection: close\r\n\r\n",
        server.port
    );
    let mut stream =
        TcpStream::connect(format!("127.0.0.1:{}", server.port)).expect("events connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(90)))
        .expect("read timeout");
    stream.write_all(raw.as_bytes()).expect("events req");
    let mut out = Vec::new();
    stream.read_to_end(&mut out).expect("events read");
    let text = String::from_utf8_lossy(&out);
    assert!(text.contains("event: started"), "started frame");
    assert!(text.contains("event: digest"), "digest frame: {text}");
    assert!(text.contains("event: done"), "done frame");
    assert!(
        !text.contains("/var/folders") && !text.contains("/tmp/"),
        "must not leak full OS path in SSE digest: {text}"
    );

    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn e2e_interactive_item_selection_endpoint_allowlist_and_subset_clean() {
    let _heavy = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = setup_home();
    let caches = tmp.path().join("Library/Caches");
    let ts_dir = caches.join("typescript");
    let gopls_dir = caches.join("gopls");
    std::fs::create_dir_all(&ts_dir).expect("ts dir");
    std::fs::create_dir_all(&gopls_dir).expect("gopls dir");
    let payload = vec![0u8; 65 * 1024 * 1024];
    std::fs::write(ts_dir.join("cache.bin"), &payload).expect("ts cache");
    std::fs::write(gopls_dir.join("cache.bin"), &payload).expect("gopls cache");

    // 1) --frozen mode allows GET /api/targets/:name/items and rejects uv with 400 items_not_supported
    let tmp_frozen = setup_home();
    let f_caches = tmp_frozen.path().join("Library/Caches");
    std::fs::create_dir_all(f_caches.join("typescript")).expect("frozen ts");
    std::fs::write(f_caches.join("typescript/cache.bin"), &payload).expect("frozen ts file");
    let mut frozen_server = spawn(&["--frozen"], tmp_frozen);
    let frozen_token = exchange(&frozen_server);
    let (st, _, body) = get(
        frozen_server.port,
        "/api/targets/library-caches/items",
        Some(&frozen_token),
    );
    assert_eq!(st, 200, "{}", String::from_utf8_lossy(&body));
    let fv = json_body(&body);
    assert_eq!(fv["supports_items"], true);
    assert!(fv["items"]
        .as_array()
        .is_some_and(|arr| arr.iter().any(|i| i["id"] == "typescript")));
    let (st_uv, _, uv_body) = get(
        frozen_server.port,
        "/api/targets/uv/items",
        Some(&frozen_token),
    );
    assert_eq!(st_uv, 400);
    assert_eq!(json_body(&uv_body)["error"]["code"], "items_not_supported");
    let _ = frozen_server.child.kill();
    let _ = frozen_server.child.wait();

    // 2) Normal mode: list items, reject traversal item, clean only selected subset
    let mut server = spawn(&[], tmp);
    let token = exchange(&server);

    let (st, _, body) = get(
        server.port,
        "/api/targets/library-caches/items",
        Some(&token),
    );
    assert_eq!(st, 200);
    let items_json = json_body(&body);
    let items = items_json["items"].as_array().expect("items array");
    assert!(items.iter().any(|i| i["id"] == "typescript"));
    assert!(items.iter().any(|i| i["id"] == "gopls"));

    let (bad_st, _, bad_body) = post_json(
        server.port,
        "/api/jobs",
        Some(&token),
        br#"{"target":"library-caches","items":["../etc"],"dry_run":true}"#,
    );
    assert_eq!(bad_st, 400);
    assert_eq!(json_body(&bad_body)["error"]["code"], "invalid_item");

    let (create_st, _, create_body) = post_json(
        server.port,
        "/api/jobs",
        Some(&token),
        br#"{"target":"library-caches","items":["typescript"],"dry_run":true}"#,
    );
    assert_eq!(create_st, 202, "{}", String::from_utf8_lossy(&create_body));
    let created = json_body(&create_body);
    let job_id = created["job_id"].as_u64().expect("job_id");
    assert!(
        created["preview"]["freed_bytes"].as_u64().unwrap_or(0) > 0,
        "expected preview freed_bytes > 0: {created}"
    );

    let (confirm_st, _, confirm_body) = post_json(
        server.port,
        &format!("/api/jobs/{job_id}/confirm"),
        Some(&token),
        &[],
    );
    assert_eq!(
        confirm_st,
        202,
        "{}",
        String::from_utf8_lossy(&confirm_body)
    );
    poll_until(Duration::from_secs(60), Duration::from_millis(200), || {
        let (s, _, b) = get(server.port, &format!("/api/jobs/{job_id}"), Some(&token));
        if s == 200 && json_body(&b)["job"]["state"] == "done" {
            return None;
        }
        Some(format!("status={s} body={}", String::from_utf8_lossy(&b)))
    });

    assert!(
        !ts_dir.exists(),
        "selected typescript cache must be deleted"
    );
    assert!(
        gopls_dir.exists(),
        "unselected gopls cache must be preserved"
    );

    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn e2e_ai_agents_items_defaults_and_selected_session_clean() {
    // PBI 2026-12-02-01 Task 2: the Web UI route is one of the two
    // explicit-selection deletion paths of the ai-agents cleaner (a
    // non-TTY CLI clean deletes nothing). Both candidate families must
    // surface through GET /api/targets/:name/items with the defaults
    // contract (cache pre-selected, sessions never), and a job that
    // selects one session must delete that unit — the jsonl AND its
    // sibling `<uuid>/` directory — leaving everything else intact.
    let _heavy = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = setup_home();
    let enc = "-Users-yaar-Documents-proj-a";
    let s1 = "11111111-2222-3333-4444-555555555555";
    let s2 = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    let claude = tmp.path().join(".claude");
    let proj = claude.join("projects").join(enc);
    std::fs::create_dir_all(proj.join(s1)).expect("s1 sibling dir");
    std::fs::write(proj.join(format!("{s1}.jsonl")), vec![0u8; 4096]).expect("s1 jsonl");
    std::fs::write(proj.join(s1).join("sub.json"), b"x").expect("s1 sibling file");
    std::fs::write(proj.join(format!("{s2}.jsonl")), vec![0u8; 4096]).expect("s2 jsonl");
    let snapshots = claude.join("shell-snapshots");
    std::fs::create_dir_all(&snapshots).expect("snapshots dir");
    std::fs::write(snapshots.join("old.sh"), vec![0u8; 4096]).expect("old.sh");
    std::fs::write(claude.join("settings.json"), b"{}").expect("settings.json");
    let old = SystemTime::now() - Duration::from_secs(40 * 86_400);
    for path in [
        proj.join(format!("{s1}.jsonl")),
        proj.join(format!("{s2}.jsonl")),
        snapshots.join("old.sh"),
    ] {
        set_mtime(&path, old);
    }

    let mut server = spawn(&[], tmp);
    let token = exchange(&server);

    // GET items: both families with the defaults contract, and nothing
    // outside the allowlist.
    let (st, _, body) = get(server.port, "/api/targets/ai-agents/items", Some(&token));
    assert_eq!(st, 200, "{}", String::from_utf8_lossy(&body));
    let v = json_body(&body);
    assert_eq!(v["supports_items"], true);
    let items = v["items"].as_array().expect("items array");
    let s1_id = format!("claude/projects/{enc}/{s1}");
    let s1_item = items
        .iter()
        .find(|i| i["id"] == s1_id)
        .expect("the s1 session item");
    assert_eq!(
        s1_item["default_selected"], false,
        "sessions must never be pre-selected"
    );
    assert!(
        s1_item["size_bytes"].as_u64().unwrap_or(0) > 0,
        "the session item size must include the jsonl: {s1_item}"
    );
    let s2_item = items
        .iter()
        .find(|i| i["id"] == format!("claude/projects/{enc}/{s2}"))
        .expect("the s2 session item");
    assert_eq!(s2_item["default_selected"], false);
    let snap_item = items
        .iter()
        .find(|i| i["id"] == "claude/shell-snapshots/old.sh")
        .expect("the aged snapshot item");
    assert_eq!(
        snap_item["default_selected"], true,
        "cache candidates are pre-selected"
    );
    assert!(
        !items
            .iter()
            .any(|i| i["id"].as_str().is_some_and(|id| id.contains("settings"))),
        "a file outside the allowlist must never become an item: {items:?}"
    );

    // Select only s1, confirm, and wait for the job to finish.
    let (create_st, _, create_body) = post_json(
        server.port,
        "/api/jobs",
        Some(&token),
        format!(r#"{{"target":"ai-agents","items":["{s1_id}"],"dry_run":true}}"#).as_bytes(),
    );
    assert_eq!(create_st, 202, "{}", String::from_utf8_lossy(&create_body));
    let job_id = json_body(&create_body)["job_id"].as_u64().expect("job_id");
    let (confirm_st, _, confirm_body) = post_json(
        server.port,
        &format!("/api/jobs/{job_id}/confirm"),
        Some(&token),
        &[],
    );
    assert_eq!(
        confirm_st,
        202,
        "{}",
        String::from_utf8_lossy(&confirm_body)
    );
    poll_until(Duration::from_secs(60), Duration::from_millis(200), || {
        let (s, _, b) = get(server.port, &format!("/api/jobs/{job_id}"), Some(&token));
        if s == 200 && json_body(&b)["job"]["state"] == "done" {
            return None;
        }
        Some(format!("status={s} body={}", String::from_utf8_lossy(&b)))
    });

    assert!(
        !proj.join(format!("{s1}.jsonl")).exists(),
        "the selected session jsonl must be deleted"
    );
    assert!(
        !proj.join(s1).exists(),
        "the sibling dir must be deleted with the selected session"
    );
    assert!(
        proj.join(format!("{s2}.jsonl")).exists(),
        "the unselected session must survive"
    );
    assert!(
        snapshots.join("old.sh").exists(),
        "the unselected cache must survive"
    );
    assert!(
        claude.join("settings.json").exists(),
        "the allowlisted-out file must survive"
    );

    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn e2e_apfs_thin_urgency4_confirmation_gate_and_sudo_commands() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = setup_home();
    let stub_bin = tmp.path().join("stub-bin");
    std::fs::create_dir_all(&stub_bin).expect("stub bin");
    let tmutil_path = stub_bin.join("tmutil");
    std::fs::write(
        &tmutil_path,
        r#"#!/bin/sh
case "$1" in
  listlocalsnapshots)
    echo "Snapshots for disk /:"
    echo "com.apple.TimeMachine.2026-05-10-120000.local"
    exit 0
    ;;
  thinlocalsnapshots)
    exit 0
    ;;
  deletelocalsnapshots)
    echo "must be root" >&2
    exit 1
    ;;
esac
exit 0
"#,
    )
    .expect("write stub tmutil");
    std::fs::set_permissions(&tmutil_path, std::fs::Permissions::from_mode(0o755))
        .expect("chmod tmutil");

    let orig_path = std::env::var("PATH").unwrap_or_default();
    let custom_path = format!("{}:{orig_path}", stub_bin.display());
    let mut server = spawn_with_env(&[], tmp, &[("PATH", &custom_path)]);
    let token = exchange(&server);

    // Part A: Urgency 4 confirmation gate
    let (st, _, body) = post_json(
        server.port,
        "/api/jobs",
        Some(&token),
        br#"{"target":"apfs-snapshot","dry_run":true,"thin":{"size":"1GB","urgency":4}}"#,
    );
    assert_eq!(st, 202, "{}", String::from_utf8_lossy(&body));
    let v = json_body(&body);
    let job_id = v["job_id"].as_u64().expect("job_id");
    assert_eq!(
        v["preview"]["confirmations_required"][0]["id"],
        "apfs_snapshot_urgency_4"
    );

    let (deny_st, _, deny_body) = post_json(
        server.port,
        &format!("/api/jobs/{job_id}/confirm"),
        Some(&token),
        &[],
    );
    assert_eq!(deny_st, 400);
    assert_eq!(
        json_body(&deny_body)["error"]["code"],
        "confirmation_required"
    );

    let (get_st, _, get_body) = get(server.port, &format!("/api/jobs/{job_id}"), Some(&token));
    assert_eq!(get_st, 200);
    assert_eq!(json_body(&get_body)["job"]["state"], "preview");

    let (ok_st, _, ok_body) = post_json(
        server.port,
        &format!("/api/jobs/{job_id}/confirm"),
        Some(&token),
        br#"{"confirmed_warnings":["apfs_snapshot_urgency_4"]}"#,
    );
    assert_eq!(ok_st, 202, "{}", String::from_utf8_lossy(&ok_body));
    poll_until(Duration::from_secs(30), Duration::from_millis(150), || {
        let (s, _, b) = get(server.port, &format!("/api/jobs/{job_id}"), Some(&token));
        if s == 200 && json_body(&b)["job"]["state"] == "done" {
            return None;
        }
        Some(format!("status={s} body={}", String::from_utf8_lossy(&b)))
    });

    // Part B: Selected snapshot delete failure exposes validated sudo_commands
    let (snap_st, _, snap_body) = post_json(
        server.port,
        "/api/jobs",
        Some(&token),
        br#"{"target":"apfs-snapshot","items":["com.apple.TimeMachine.2026-05-10-120000.local"],"dry_run":true}"#,
    );
    assert_eq!(snap_st, 202, "{}", String::from_utf8_lossy(&snap_body));
    let snap_id = json_body(&snap_body)["job_id"]
        .as_u64()
        .expect("snap job_id");
    let (c_st, _, _) = post_json(
        server.port,
        &format!("/api/jobs/{snap_id}/confirm"),
        Some(&token),
        &[],
    );
    assert_eq!(c_st, 202);
    poll_until(Duration::from_secs(30), Duration::from_millis(150), || {
        let (s, _, b) = get(server.port, &format!("/api/jobs/{snap_id}"), Some(&token));
        if s == 200 && json_body(&b)["job"]["state"] == "done" {
            return None;
        }
        Some(format!("status={s} body={}", String::from_utf8_lossy(&b)))
    });
    let (g_st, _, g_body) = get(server.port, &format!("/api/jobs/{snap_id}"), Some(&token));
    assert_eq!(g_st, 200);
    let gv = json_body(&g_body);
    assert_eq!(
        gv["job"]["sudo_commands"][0],
        "sudo tmutil deletelocalsnapshots 2026-05-10-120000"
    );
    assert_eq!(gv["job"]["skipped_details"][0]["path"], "2026-05-10-120000");

    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn e2e_permission_denied_skip_reports_sanitized_skipped_details() {
    use std::os::unix::fs::PermissionsExt as _;

    struct RestorePerms(PathBuf);
    impl Drop for RestorePerms {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }

    let tmp = setup_home();
    let locked_dir = tmp.path().join("Library/Logs/locked-app");
    std::fs::create_dir_all(&locked_dir).expect("locked dir");
    let child_log = locked_dir.join("nested.log");
    std::fs::write(&child_log, vec![b'x'; 2048]).expect("child log");
    let old = SystemTime::now() - Duration::from_secs(120 * 86_400);
    set_mtime(&child_log, old);
    set_mtime(&locked_dir, old);
    std::fs::set_permissions(&locked_dir, std::fs::Permissions::from_mode(0o500))
        .expect("chmod 0500");
    let _restore = RestorePerms(locked_dir.clone());

    let mut server = spawn(&[], tmp);
    let token = exchange(&server);

    let (items_st, _, items_body) =
        get(server.port, "/api/targets/library-logs/items", Some(&token));
    assert_eq!(items_st, 200);
    assert!(json_body(&items_body)["items"]
        .as_array()
        .is_some_and(|arr| arr.iter().any(|i| i["id"] == "locked-app")));

    let (create_st, _, create_body) = post_json(
        server.port,
        "/api/jobs",
        Some(&token),
        br#"{"target":"library-logs","items":["locked-app"],"dry_run":true}"#,
    );
    assert_eq!(create_st, 202, "{}", String::from_utf8_lossy(&create_body));
    let job_id = json_body(&create_body)["job_id"].as_u64().expect("job_id");

    let (conf_st, _, _) = post_json(
        server.port,
        &format!("/api/jobs/{job_id}/confirm"),
        Some(&token),
        &[],
    );
    assert_eq!(conf_st, 202);
    poll_until(Duration::from_secs(30), Duration::from_millis(150), || {
        let (s, _, b) = get(server.port, &format!("/api/jobs/{job_id}"), Some(&token));
        if s == 200 && json_body(&b)["job"]["state"] == "done" {
            return None;
        }
        Some(format!("status={s} body={}", String::from_utf8_lossy(&b)))
    });

    let (get_st, _, get_body) = get(server.port, &format!("/api/jobs/{job_id}"), Some(&token));
    assert_eq!(get_st, 200);
    let body_str = String::from_utf8_lossy(&get_body);
    assert!(
        !body_str.contains("/var/folders") && !body_str.contains("/tmp/"),
        "must not leak raw OS temp paths: {body_str}"
    );
    let jv = json_body(&get_body);
    let skipped = jv["job"]["skipped_details"]
        .as_array()
        .expect("skipped_details array");
    assert_eq!(skipped.len(), 1, "{jv}");
    assert_eq!(skipped[0]["path"], "~/Library/Logs/locked-app");
    assert_eq!(skipped[0]["category"], "permission_denied");
    let reason = skipped[0]["reason"].as_str().unwrap_or("");
    assert!(reason.contains("権限がない"), "{jv}");
    assert!(
        skipped[0]["advice"].as_str().is_some_and(|a| !a.is_empty()),
        "{jv}"
    );
    assert!(
        skipped[0]["detail"].as_str().is_some_and(|d| !d.is_empty()),
        "{jv}"
    );
    // The shape the result view reads as "nothing was deleted".
    assert_eq!(jv["job"]["freed_bytes"], 0, "{jv}");
    assert_eq!(jv["job"]["uses_trash"], false, "{jv}");
    assert_eq!(jv["job"]["removal"], "nothing", "{jv}");
    assert_eq!(jv["job"]["skipped"], 1, "{jv}");

    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn e2e_explore_scan_sse_results_preview_clean_reveal_and_history_isolation() {
    use std::os::unix::fs::PermissionsExt as _;

    let _heavy = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = setup_home();
    let caches = tmp.path().join(".cache");
    let uv_dir = caches.join("uv");
    let huge_unmanaged = caches.join("huge-unmanaged");
    let small_unmanaged = caches.join("small-unmanaged");
    std::fs::create_dir_all(&uv_dir).expect("uv dir");
    std::fs::create_dir_all(&huge_unmanaged).expect("huge unmanaged dir");
    std::fs::create_dir_all(&small_unmanaged).expect("small unmanaged dir");
    std::fs::write(uv_dir.join("pkg.bin"), vec![b'u'; 2048]).expect("uv file");
    std::fs::write(huge_unmanaged.join("huge.bin"), vec![b'h'; 16384]).expect("huge file");
    std::fs::write(small_unmanaged.join("small.bin"), vec![b's'; 4096]).expect("small file");

    let stub_bin = tmp.path().join("stub-bin");
    std::fs::create_dir_all(&stub_bin).expect("stub bin");
    let open_log = tmp.path().join("open_calls.log");
    let open_path = stub_bin.join("open");
    std::fs::write(
        &open_path,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
            open_log.display()
        ),
    )
    .expect("write stub open");
    std::fs::set_permissions(&open_path, std::fs::Permissions::from_mode(0o755))
        .expect("chmod open");
    let orig_path = std::env::var("PATH").unwrap_or_default();
    let custom_path = format!("{}:{orig_path}", stub_bin.display());

    let mut server = spawn_with_env(&[], tmp, &[("PATH", &custom_path)]);
    let token = exchange(&server);

    // Unauthenticated explore endpoints must return 401
    assert_eq!(get(server.port, "/api/explore/results", None).0, 401);
    assert_eq!(get(server.port, "/api/explore/events", None).0, 401);
    assert_eq!(
        post_json(server.port, "/api/explore/scan", None, b"{}").0,
        401
    );
    assert_eq!(
        post_json(
            server.port,
            "/api/explore/clean",
            None,
            br#"{"paths":["~/.cache/huge-unmanaged"],"dry_run":true}"#
        )
        .0,
        401
    );
    assert_eq!(
        post_json(
            server.port,
            "/api/explore/reveal",
            None,
            br#"{"path":"~/.cache/huge-unmanaged"}"#
        )
        .0,
        401
    );

    // Start explore scan
    let (scan_st, _, scan_body) = post_json(
        server.port,
        "/api/explore/scan",
        Some(&token),
        br#"{"preset":"caches"}"#,
    );
    assert_eq!(scan_st, 202, "{}", String::from_utf8_lossy(&scan_body));
    assert_eq!(json_body(&scan_body)["accepted"], true);
    assert_eq!(json_body(&scan_body)["preset"], "caches");

    // Stream /api/explore/events to done
    let raw = format!(
        "GET /api/explore/events HTTP/1.1\r\nHost: 127.0.0.1:{0}\r\nX-Sasurahime-Token: {token}\r\nConnection: close\r\n\r\n",
        server.port
    );
    let mut stream =
        TcpStream::connect(format!("127.0.0.1:{}", server.port)).expect("explore events connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .expect("read timeout");
    stream
        .write_all(raw.as_bytes())
        .expect("explore events req");
    let mut out = Vec::new();
    stream.read_to_end(&mut out).expect("explore events read");
    let sse_text = String::from_utf8_lossy(&out);
    assert!(sse_text.contains("200 OK"), "{sse_text}");
    assert!(
        sse_text.to_ascii_lowercase().contains("text/event-stream"),
        "{sse_text}"
    );
    assert!(sse_text.contains("event: digest"), "{sse_text}");
    assert!(sse_text.contains(r#""phase":"explore""#), "{sse_text}");
    assert!(sse_text.contains("event: done"), "{sse_text}");
    assert!(
        !sse_text.contains("/var/folders") && !sse_text.contains("/tmp/"),
        "explore SSE leaked raw temp path: {sse_text}"
    );

    // Fetch results: sorted size-desc, managed_target tagged, display_path sanitized
    let (res_st, _, res_body) = get(server.port, "/api/explore/results", Some(&token));
    assert_eq!(res_st, 200);
    let res_text = String::from_utf8_lossy(&res_body);
    assert!(
        !res_text.contains("/var/folders") && !res_text.contains("/tmp/"),
        "explore results leaked raw temp path: {res_text}"
    );
    let rv = json_body(&res_body);
    assert_eq!(rv["active"], false);
    assert_eq!(rv["preset"], "caches");
    assert_eq!(rv["managed"][0]["display_path"], "~/.cache/uv");
    assert_eq!(rv["managed"][0]["managed_target"], "uv");
    let unmanaged = rv["unmanaged"].as_array().expect("unmanaged array");
    assert_eq!(unmanaged.len(), 2);
    assert_eq!(unmanaged[0]["display_path"], "~/.cache/huge-unmanaged");
    assert_eq!(unmanaged[1]["display_path"], "~/.cache/small-unmanaged");
    assert!(unmanaged[0]["managed_target"].is_null());
    assert!(
        unmanaged[0]["size_bytes"].as_u64().unwrap()
            >= unmanaged[1]["size_bytes"].as_u64().unwrap()
    );

    // Reveal calls stubbed open -R without launching Finder
    let (rev_st, _, rev_body) = post_json(
        server.port,
        "/api/explore/reveal",
        Some(&token),
        br#"{"path":"~/.cache/huge-unmanaged"}"#,
    );
    assert_eq!(rev_st, 200, "{}", String::from_utf8_lossy(&rev_body));
    assert_eq!(json_body(&rev_body)["revealed"], true);
    let logged = std::fs::read_to_string(&open_log).expect("open calls log");
    assert!(logged.contains("-R "), "{logged}");
    assert!(logged.contains("huge-unmanaged"), "{logged}");

    // Dry-run preview does not delete
    let (dry_st, _, dry_body) = post_json(
        server.port,
        "/api/explore/clean",
        Some(&token),
        br#"{"paths":["~/.cache/huge-unmanaged"],"dry_run":true}"#,
    );
    assert_eq!(dry_st, 200, "{}", String::from_utf8_lossy(&dry_body));
    let dv = json_body(&dry_body);
    assert_eq!(dv["dry_run"], true);
    assert!(dv["total_bytes"].as_u64().unwrap() >= 16384);
    assert!(huge_unmanaged.exists());

    // Actual clean deletes unmanaged, preserves managed & unselected, updates results & history
    let (clean_st, _, clean_body) = post_json(
        server.port,
        "/api/explore/clean",
        Some(&token),
        br#"{"paths":["~/.cache/huge-unmanaged"],"dry_run":false}"#,
    );
    assert_eq!(clean_st, 200, "{}", String::from_utf8_lossy(&clean_body));
    let cv = json_body(&clean_body);
    assert_eq!(cv["dry_run"], false);
    assert!(cv["freed_bytes"].as_u64().unwrap() >= 16384);
    assert_eq!(cv["uses_trash"], false);
    assert_eq!(cv["removal"], "something");
    assert_eq!(cv["skipped_count"], 0);
    assert!(!huge_unmanaged.exists());
    assert!(uv_dir.exists());
    assert!(small_unmanaged.exists());

    let (after_st, _, after_body) = get(server.port, "/api/explore/results", Some(&token));
    assert_eq!(after_st, 200);
    assert!(json_body(&after_body)["unmanaged"]
        .as_array()
        .unwrap()
        .iter()
        .all(|item| item["display_path"] != "~/.cache/huge-unmanaged"));

    let (hist_st, _, hist_body) = get(server.port, "/api/views/history", Some(&token));
    assert_eq!(hist_st, 200);
    let hv = json_body(&hist_body);
    let entries = hv["entries"].as_array().expect("history entries");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["cleaner"], "explore");
    assert_eq!(entries[0]["freed_bytes"], cv["freed_bytes"]);
    assert_eq!(entries[0]["moved_to_trash"], false);

    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn e2e_explore_frozen_mode_allows_scan_results_reveal_and_rejects_clean() {
    use std::os::unix::fs::PermissionsExt as _;

    let _heavy = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = setup_home();
    let unmanaged = tmp.path().join(".cache/frozen-unmanaged");
    std::fs::create_dir_all(&unmanaged).expect("unmanaged dir");
    std::fs::write(unmanaged.join("blob.bin"), vec![b'f'; 4096]).expect("blob");

    let stub_bin = tmp.path().join("stub-bin");
    std::fs::create_dir_all(&stub_bin).expect("stub bin");
    let open_path = stub_bin.join("open");
    std::fs::write(&open_path, "#!/bin/sh\nexit 0\n").expect("write stub open");
    std::fs::set_permissions(&open_path, std::fs::Permissions::from_mode(0o755))
        .expect("chmod open");
    let orig_path = std::env::var("PATH").unwrap_or_default();
    let custom_path = format!("{}:{orig_path}", stub_bin.display());

    let mut server = spawn_with_env(&["--frozen"], tmp, &[("PATH", &custom_path)]);
    let token = exchange(&server);

    let (scan_st, _, _) = post_json(
        server.port,
        "/api/explore/scan",
        Some(&token),
        br#"{"preset":"caches"}"#,
    );
    assert_eq!(scan_st, 202);
    poll_until(Duration::from_secs(30), Duration::from_millis(100), || {
        let (s, _, b) = get(server.port, "/api/explore/results", Some(&token));
        if s != 200 {
            return Some(format!("status={s}"));
        }
        let v = json_body(&b);
        let scan_done = v["active"] == false;
        let has_computed_at = v["computed_at_secs"].is_u64();
        if scan_done && has_computed_at {
            return None;
        }
        Some(format!(
            "status={s} scan_done={scan_done} has_computed_at={has_computed_at}"
        ))
    });

    let (rev_st, _, rev_body) = post_json(
        server.port,
        "/api/explore/reveal",
        Some(&token),
        br#"{"path":"~/.cache/frozen-unmanaged"}"#,
    );
    assert_eq!(rev_st, 200, "{}", String::from_utf8_lossy(&rev_body));

    let (clean_st, _, clean_body) = post_json(
        server.port,
        "/api/explore/clean",
        Some(&token),
        br#"{"paths":["~/.cache/frozen-unmanaged"],"dry_run":false}"#,
    );
    assert_eq!(clean_st, 409);
    assert_eq!(json_body(&clean_body)["error"]["code"], "frozen_mode");
    assert!(unmanaged.exists());

    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn e2e_explore_clean_rejects_unsafe_unexplored_and_managed_paths() {
    let _heavy = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = setup_home();
    let caches = tmp.path().join(".cache");
    let uv_dir = caches.join("uv");
    let unmanaged = caches.join("safe-unmanaged");
    let secret = tmp.path().join("Documents/keep");
    std::fs::create_dir_all(&uv_dir).expect("uv dir");
    std::fs::create_dir_all(&unmanaged).expect("unmanaged dir");
    std::fs::create_dir_all(&secret).expect("secret dir");
    std::fs::write(uv_dir.join("pkg.bin"), vec![b'u'; 1024]).expect("uv");
    std::fs::write(unmanaged.join("a.bin"), vec![b'a'; 2048]).expect("unmanaged");
    std::fs::write(secret.join("note.txt"), b"keep").expect("secret");
    std::os::unix::fs::symlink(&secret, caches.join("evil-link")).expect("symlink");

    let home_str = tmp.path().to_string_lossy().to_string();
    let mut server = spawn(&[], tmp);
    let token = exchange(&server);

    let (scan_st, _, _) = post_json(
        server.port,
        "/api/explore/scan",
        Some(&token),
        br#"{"preset":"caches"}"#,
    );
    assert_eq!(scan_st, 202);
    poll_until(Duration::from_secs(30), Duration::from_millis(100), || {
        let (s, _, b) = get(server.port, "/api/explore/results", Some(&token));
        if s != 200 {
            return Some(format!("status={s}"));
        }
        let v = json_body(&b);
        let scan_done = v["active"] == false;
        let has_computed_at = v["computed_at_secs"].is_u64();
        if scan_done && has_computed_at {
            return None;
        }
        Some(format!(
            "status={s} scan_done={scan_done} has_computed_at={has_computed_at}"
        ))
    });

    for bad_path in [
        "../etc".to_string(),
        "/System".to_string(),
        "/".to_string(),
        "~".to_string(),
        home_str,
        "~/.cache/uv".to_string(),
        "~/.cache/evil-link".to_string(),
    ] {
        let payload = serde_json::json!({"paths": [bad_path], "dry_run": false});
        let (st, _, body) = post_json(
            server.port,
            "/api/explore/clean",
            Some(&token),
            &serde_json::to_vec(&payload).unwrap(),
        );
        assert_eq!(
            st,
            400,
            "for {bad_path}: {}",
            String::from_utf8_lossy(&body)
        );
        assert_eq!(
            json_body(&body)["error"]["code"],
            "unsafe_path",
            "for {bad_path}"
        );
    }

    let (nf_st, _, nf_body) = post_json(
        server.port,
        "/api/explore/clean",
        Some(&token),
        br#"{"paths":["~/.cache/not-explored"],"dry_run":false}"#,
    );
    assert_eq!(nf_st, 400);
    assert_eq!(json_body(&nf_body)["error"]["code"], "not_found");

    assert!(uv_dir.exists());
    assert!(unmanaged.exists());
    assert!(secret.join("note.txt").exists());

    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn session_reports_serving_browser_over_tcp() {
    let _heavy = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = setup_home();
    let mut server = spawn(&[], tmp);
    let token = exchange(&server);

    let (status, _, body) = request_h(
        server.port,
        "GET",
        "/api/session",
        Some(&token),
        &[("Sec-CH-UA", "\"Chromium\";v=\"131\", \"Brave\";v=\"1.83\"")],
        &[],
    );
    assert_eq!(status, 200);
    assert_eq!(json_body(&body)["serving_browser"], "brave");

    let (status, _, body) = get(server.port, "/api/session", Some(&token));
    assert_eq!(status, 200);
    assert_eq!(json_body(&body)["serving_browser"], "unknown");

    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn batches_reject_the_serving_browsers_app_over_tcp() {
    let _heavy = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = setup_home();
    // 形状② (items) を wire レベルで pin する: hints の selectable_items は
    // 閾値を超えた実ファイルから列挙されるので、temp HOME に Brave の
    // キャッシュをシードする (65 MB > 64 MB 閾値, tests/web.rs の typescript
    // 先例と同型)。
    let caches = tmp.path().join("Library/Caches");
    std::fs::create_dir_all(caches.join("BraveSoftware")).expect("brave cache dir");
    std::fs::write(
        caches.join("BraveSoftware/data.bin"),
        vec![0u8; 65 * 1024 * 1024],
    )
    .expect("brave cache debris");
    let mut server = spawn(&[], tmp);
    let token = exchange(&server);
    let brave = [("Sec-CH-UA", "\"Brave\";v=\"1.83\"")];

    // Brave が接続中: Brave+Chrome のバッチは全体が 409。Chrome を先頭に
    // 並べ替えても拒否される (先頭要素だけを見る実装の再発を pin する)
    let payload = r#"{"items":[{"target":"hints","sub":"Google Chrome"},{"target":"hints","sub":"Brave Browser"}]}"#;
    let (status, _, body) = request_h(
        server.port,
        "POST",
        "/api/batches",
        Some(&token),
        &brave,
        payload.as_bytes(),
    );
    assert_eq!(status, 409);
    assert!(String::from_utf8_lossy(&body).contains("serving_browser"));

    // Chrome だけなら成立
    let payload = r#"{"items":[{"target":"hints","sub":"Google Chrome"}]}"#;
    let (status, _, body) = request_h(
        server.port,
        "POST",
        "/api/batches",
        Some(&token),
        &brave,
        payload.as_bytes(),
    );
    assert_eq!(status, 202);
    assert!(json_body(&body)["batch_id"].as_u64().is_some());

    // 形状②: items の ID は display_name 形でも拒否される
    let payload = r#"{"items":[{"target":"hints","items":["Brave Browser"]}]}"#;
    let (status, _, body) = request_h(
        server.port,
        "POST",
        "/api/batches",
        Some(&token),
        &brave,
        payload.as_bytes(),
    );
    assert_eq!(status, 409);
    assert!(String::from_utf8_lossy(&body).contains("serving_browser"));

    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn jobs_accept_a_serving_safaris_bare_hints_job_over_tcp() {
    let _heavy = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = setup_home();
    // PBI 02: Safari は hints の既知エントリに無いファミリーなので、裸
    // {"target":"hints"} のジョブは 409 にならず成立する (誤 409 の修正を
    // wire レベルで pin)。Safari の識別は UA で行う (Safari は Sec-CH-UA
    // を送らない、spec の分類表どおり)。
    let mut server = spawn(&[], tmp);
    let token = exchange(&server);
    let safari = [(
        "User-Agent",
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.4 Safari/605.1.15",
    )];
    let (status, _, body) = request_h(
        server.port,
        "POST",
        "/api/jobs",
        Some(&token),
        &safari,
        br#"{"target":"hints","dry_run":true}"#,
    );
    assert_eq!(status, 202, "{}", String::from_utf8_lossy(&body));
    assert!(json_body(&body)["job_id"].as_u64().is_some());

    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn web_startup_emits_deprecation_warning_on_stderr() {
    // PBI 2026-12-05-15 Task 1 (red): `sasurahime web` must print the
    // deprecation notice to stderr at startup while the Web UI keeps
    // working. STDERR-only: stdout carries no warning so --json/pipes stay
    // intact. Fails until Task 2 wires the eprintln! in run_web_flow.
    let _heavy = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = setup_home();
    let bin = assert_cmd::cargo::cargo_bin("sasurahime");
    let mut child = Command::new(bin)
        .arg("web")
        .arg("--no-open")
        .arg("--port")
        .arg("0")
        .env("HOME", tmp.path())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn server");

    // Collect every stderr line up to the server URL: the notice, once
    // wired, is printed before the URL line (both go to stderr, in order).
    let stderr = child.stderr.take().expect("stderr");
    let mut reader = BufReader::new(stderr);
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut startup_lines = Vec::new();
    let (port, code) = loop {
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("timed out waiting for server URL");
        }
        let mut line = String::new();
        reader.read_line(&mut line).expect("stderr line");
        let line = line.trim().to_string();
        if let Some(rest) = line.strip_prefix("http://127.0.0.1:") {
            if let Some((port_part, code_part)) = rest.split_once("/#exchange=") {
                let port: u16 = port_part.parse().expect("port");
                assert_ne!(port, 0, "ephemeral port must resolve");
                break (port, code_part.to_string());
            }
        }
        startup_lines.push(line);
    };

    // One-shot stdout capture: a stray println! would flush through the
    // line-buffered pipe at once, so a single blocking read is enough.
    let stdout = child.stdout.take().expect("stdout");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut pipe = stdout;
        let mut buf = [0u8; 8192];
        let n = std::io::Read::read(&mut pipe, &mut buf).unwrap_or(0);
        let _ = tx.send(buf[..n].to_vec());
    });
    // The rest of stderr is noise for this test; drain it like the other
    // web E2E tests so a chatty server can never block on a full pipe.
    let rest = reader.into_inner();
    std::thread::spawn(move || drain_stderr(rest));

    let mut server = Server {
        child,
        port,
        code,
        _tmp: tmp,
    };
    // The Web UI must stay fully functional while warning.
    let _token = exchange(&server);

    // No warning bytes may arrive on stdout within a grace window; absence
    // (timeout) means the server stayed silent there.
    let stdout_bytes: Option<Vec<u8>> = rx.recv_timeout(Duration::from_secs(3)).ok();
    // Kill before asserting so a red run never orphans a bound server.
    let _ = server.child.kill();
    let _ = server.child.wait();

    let startup = startup_lines.join("\n");
    let lowered = startup.to_lowercase();
    assert!(
        lowered.contains("deprecat"),
        "startup stderr must carry the deprecation notice, got:\n{startup}"
    );
    assert!(
        lowered.contains("tauri"),
        "the notice must point at the Tauri GUI migration, got:\n{startup}"
    );
    assert!(
        startup.contains("将来"),
        "the notice must carry the Japanese removal notice, got:\n{startup}"
    );
    if let Some(bytes) = stdout_bytes {
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            !text.to_lowercase().contains("deprecat"),
            "the deprecation notice must go to stderr, never stdout, got stdout:\n{text}"
        );
    }
}
