//! Loopback server: worker pool, SSE streaming and confirm dispatch.

use std::io::Write;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::sync_channel,
    Arc, Mutex,
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::jobs::{BatchView, ExploreStreamState, JobView, ScanStreamState};
use super::{api, AppState};
use crate::web::http::{self, HttpMethod, RawRequest, RawResponse, WebError};

// WHY 4 slots for 4 workers: streams run detached and never hold a worker,
// so the cap bounds concurrent streams, not pool occupancy.
const MAX_SSE_STREAMS: usize = 4;
const SSE_POLL_INTERVAL: Duration = Duration::from_millis(200);

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy)]
enum SseKind {
    Job(u64),
    Scan,
    Explore,
    Batch(u64),
}

fn sse_kind_for(method: &HttpMethod, path: &str) -> Option<SseKind> {
    if !matches!(method, HttpMethod::Get) {
        return None;
    }
    if path == "/api/views/scan/events" {
        return Some(SseKind::Scan);
    }
    if path == "/api/explore/events" {
        return Some(SseKind::Explore);
    }
    if let Some(id) = api::job_id_from(path, "/events") {
        return Some(SseKind::Job(id));
    }
    if let Some(id) = api::batch_id_from(path, "/events") {
        return Some(SseKind::Batch(id));
    }
    None
}

struct SseSlot(Arc<Mutex<usize>>);

impl Drop for SseSlot {
    fn drop(&mut self) {
        if let Ok(mut count) = self.0.lock() {
            *count = count.saturating_sub(1);
        }
    }
}

fn write_response(req: tiny_http::Request, resp: &RawResponse) {
    let mut headers = Vec::new();
    for (k, v) in &resp.headers {
        if k.eq_ignore_ascii_case("content-length") {
            continue;
        }
        if let Ok(h) = tiny_http::Header::from_bytes(k.as_bytes(), v.as_bytes()) {
            headers.push(h);
        }
    }
    let len = resp.body.len();
    let response = tiny_http::Response::new(
        tiny_http::StatusCode(resp.status),
        headers,
        std::io::Cursor::new(resp.body.clone()),
        Some(len),
        None,
    );
    let _ = req.respond(response);
}

fn write_sse_head(writer: &mut dyn Write, initial: &RawResponse) -> std::io::Result<()> {
    let mut head = String::from("HTTP/1.1 200 OK\r\n");
    for (k, v) in &initial.headers {
        if k.eq_ignore_ascii_case("content-length") {
            continue;
        }
        head.push_str(k);
        head.push_str(": ");
        head.push_str(v);
        head.push_str("\r\n");
    }
    head.push_str("Connection: close\r\n\r\n");
    writer.write_all(head.as_bytes())?;
    writer.flush()
}

fn flush_tail_slice(
    writer: &mut dyn Write,
    tail: &[String],
    total_events: u64,
    sent: &mut u64,
) -> std::io::Result<()> {
    if total_events > *sent {
        let pending = (total_events - *sent) as usize;
        let start = tail.len().saturating_sub(pending);
        let chunk = tail[start..].concat();
        writer.write_all(chunk.as_bytes())?;
        writer.flush()?;
        *sent = total_events;
    }
    Ok(())
}

/// Shared read surface for the event tails streamed to job and batch SSE
/// clients. The registry views are owned snapshots taken under the registry
/// lock, so the streamer never holds a lock across a socket write.
trait SseTailEvents {
    fn events_tail(&self) -> &[String];
    fn event_count(&self) -> u64;
    /// Whether the stream may end once everything sent has been flushed.
    fn sse_terminal(&self) -> bool;
}

impl SseTailEvents for JobView {
    fn events_tail(&self) -> &[String] {
        &self.events_tail
    }
    fn event_count(&self) -> u64 {
        self.event_count
    }
    fn sse_terminal(&self) -> bool {
        self.state == "done"
            || self.state == "cancelled"
            || (self.async_preview && self.state == "preview")
    }
}

impl SseTailEvents for BatchView {
    fn events_tail(&self) -> &[String] {
        &self.events_tail
    }
    fn event_count(&self) -> u64 {
        self.event_count
    }
    fn sse_terminal(&self) -> bool {
        self.state == "ready" || self.state == "error"
    }
}

/// Shared read surface for the scan and explore progress streams. Chunk
/// rendering stays inside the trait so the pending events are read under the
/// caller's lock and the guard never escapes.
trait ProgressStream {
    fn active(&self) -> bool;
    fn total_events(&self) -> u64;
    fn run_start_seq(&self) -> u64;
    fn events_len(&self) -> usize;
    /// Renders the events after `sent` as one chunk; `None` renders nothing
    /// (used by the initial cursor read, which only needs the fields).
    fn pending_chunk(&self, sent: Option<u64>) -> Option<String>;
}

impl ProgressStream for ScanStreamState {
    fn active(&self) -> bool {
        self.active
    }
    fn total_events(&self) -> u64 {
        self.total_events
    }
    fn run_start_seq(&self) -> u64 {
        self.run_start_seq
    }
    fn events_len(&self) -> usize {
        self.events.len()
    }
    fn pending_chunk(&self, sent: Option<u64>) -> Option<String> {
        let sent = sent?;
        if self.total_events <= sent {
            return None;
        }
        let pending = (self.total_events - sent) as usize;
        let start = self.events.len().saturating_sub(pending);
        let mut buf = String::new();
        for ev in self.events.iter().skip(start) {
            buf.push_str(ev);
        }
        Some(buf)
    }
}

impl ProgressStream for ExploreStreamState {
    fn active(&self) -> bool {
        self.active
    }
    fn total_events(&self) -> u64 {
        self.total_events
    }
    fn run_start_seq(&self) -> u64 {
        self.run_start_seq
    }
    fn events_len(&self) -> usize {
        self.events.len()
    }
    fn pending_chunk(&self, sent: Option<u64>) -> Option<String> {
        let sent = sent?;
        if self.total_events <= sent {
            return None;
        }
        let pending = (self.total_events - sent) as usize;
        let start = self.events.len().saturating_sub(pending);
        let mut buf = String::new();
        for ev in self.events.iter().skip(start) {
            buf.push_str(ev);
        }
        Some(buf)
    }
}

/// One locked read of a progress stream, with the pending chunk already
/// rendered under the lock.
struct ProgressTick {
    active: bool,
    total_events: u64,
    run_start_seq: u64,
    events_len: usize,
    chunk: Option<String>,
}

/// Unified SSE loop for the job and batch registries: same lock -> snapshot ->
/// flush -> terminal -> sleep shape both registries used to hand-roll.
fn stream_registry_events<V: SseTailEvents>(
    writer: &mut dyn Write,
    stop: &AtomicBool,
    id: u64,
    get_view: impl Fn(u64) -> Option<V>,
) {
    // WHY stream from index 0 instead of the snapshot body: the body was
    // rendered before this thread started, so events pushed in between were
    // either duplicated or skipped depending on thread timing. Replaying
    // from the log with an event-count cursor covers both sides of the race.
    let mut sent: u64 = 0;
    loop {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let Some(view) = get_view(id) else {
            return;
        };
        if flush_tail_slice(writer, view.events_tail(), view.event_count(), &mut sent).is_err() {
            return;
        }
        if view.sse_terminal() && sent >= view.event_count() {
            return;
        }
        std::thread::sleep(SSE_POLL_INTERVAL);
    }
}

/// Unified SSE loop for the scan and explore progress streams. `read_stale`
/// exists for the scan stream's snapshot-staleness gate; explore passes a
/// constant `false`, which collapses its cursor branches onto the same code
/// path without a snapshot lock.
fn stream_progress_events(
    writer: &mut dyn Write,
    stop: &AtomicBool,
    read_tick: impl Fn(Option<u64>) -> Option<ProgressTick>,
    read_stale: impl Fn() -> bool,
) {
    let Some(first) = read_tick(None) else {
        return;
    };
    let (first_active, first_run_start, first_total, first_len) = (
        first.active,
        first.run_start_seq,
        first.total_events,
        first.events_len,
    );
    let mut sent = if first_active {
        first_run_start
    } else {
        let stale = read_stale();
        let Some(sp) = read_tick(None) else {
            return;
        };
        if sp.active || sp.total_events != first_total {
            sp.run_start_seq
                .max(sp.total_events.saturating_sub(sp.events_len as u64))
        } else if !stale && first_total > 0 {
            first_run_start.max(first_total.saturating_sub(first_len as u64))
        } else if stale {
            first_total
        } else {
            let done = api::format_event("done", "{}");
            let _ = writer.write_all(done.as_bytes());
            let _ = writer.flush();
            return;
        }
    };
    loop {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let Some(tick) = read_tick(Some(sent)) else {
            return;
        };
        let stale = read_stale();
        if let Some(chunk) = tick.chunk {
            if writer.write_all(chunk.as_bytes()).is_err() {
                return;
            }
            if writer.flush().is_err() {
                return;
            }
            sent = tick.total_events;
        }
        if !tick.active && !stale && sent >= tick.total_events {
            return;
        }
        std::thread::sleep(SSE_POLL_INTERVAL);
    }
}

fn stream_events(
    req: tiny_http::Request,
    state: &AppState,
    initial: &RawResponse,
    kind: SseKind,
    _slot: SseSlot,
    stop: &AtomicBool,
) {
    let mut writer = req.into_writer();
    if write_sse_head(&mut writer, initial).is_err() {
        return;
    }
    match kind {
        SseKind::Job(id) => {
            stream_registry_events(&mut writer, stop, id, |id| {
                let Ok(jobs) = state.jobs.lock() else {
                    return None;
                };
                jobs.get(id)
            });
        }
        SseKind::Batch(id) => {
            stream_registry_events(&mut writer, stop, id, |id| {
                let Ok(batches) = state.batches.lock() else {
                    return None;
                };
                batches.get(id)
            });
        }
        SseKind::Scan => {
            stream_progress_events(
                &mut writer,
                stop,
                |sent| {
                    let Ok(sp) = state.scan_progress.lock() else {
                        return None;
                    };
                    Some(ProgressTick {
                        active: sp.active(),
                        total_events: sp.total_events(),
                        run_start_seq: sp.run_start_seq(),
                        events_len: sp.events_len(),
                        chunk: sp.pending_chunk(sent),
                    })
                },
                || state.snapshot.lock().map(|s| s.stale).unwrap_or(false),
            );
        }
        SseKind::Explore => {
            stream_progress_events(
                &mut writer,
                stop,
                |sent| {
                    let Ok(ex) = state.explore.lock() else {
                        return None;
                    };
                    Some(ProgressTick {
                        active: ex.active(),
                        total_events: ex.total_events(),
                        run_start_seq: ex.run_start_seq(),
                        events_len: ex.events_len(),
                        chunk: ex.pending_chunk(sent),
                    })
                },
                || false,
            );
        }
    }
}

fn spawn_async_post_worker(state: &Arc<AppState>, route_path: &str, body: &[u8]) {
    if let Some(id) = api::job_id_from(route_path, "/confirm") {
        let worker_state = Arc::clone(state);
        std::thread::spawn(move || api::run_job(&worker_state, id));
        return;
    }
    if route_path == "/api/jobs/preview" {
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) {
            if let Some(id) = v.get("job_id").and_then(|x| x.as_u64()) {
                let worker_state = Arc::clone(state);
                std::thread::spawn(move || api::run_preview_job(&worker_state, id));
            }
        }
        return;
    }
    if route_path == "/api/batches" {
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) {
            if let Some(id) = v.get("batch_id").and_then(|x| x.as_u64()) {
                let worker_state = Arc::clone(state);
                std::thread::spawn(move || api::run_batch(&worker_state, id));
            }
        }
        return;
    }
    if route_path == "/api/explore/scan" {
        let worker_state = Arc::clone(state);
        std::thread::spawn(move || api::run_explore_scan(&worker_state));
    }
}

fn handle_connection(
    mut req: tiny_http::Request,
    state: &Arc<AppState>,
    bound_port: u16,
    sse_slots: &Arc<Mutex<usize>>,
    stop: &Arc<AtomicBool>,
) {
    let method = http::parse_method(req.method().as_str());
    let url = req.url().to_string();
    let (path, query) = match url.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (url, String::new()),
    };
    let mut headers = Vec::new();
    for h in req.headers() {
        headers.push((h.field.as_str().to_string(), h.value.as_str().to_string()));
    }
    let mut body = Vec::new();
    {
        let reader = req.as_reader();
        let mut buf = [0u8; 8192];
        loop {
            match std::io::Read::read(reader, &mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    body.extend_from_slice(&buf[..n]);
                    if body.len() > 65537 {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    }
    let head_only = matches!(method, HttpMethod::Head);
    let sse_kind = sse_kind_for(&method, &path);
    let mut slot: Option<SseSlot> = None;
    if sse_kind.is_some() {
        match sse_slots.lock() {
            Ok(mut count) => {
                if *count >= MAX_SSE_STREAMS {
                    write_response(
                        req,
                        &http::error_response(WebError::TooManyStreams, head_only),
                    );
                    return;
                }
                *count += 1;
                slot = Some(SseSlot(Arc::clone(sse_slots)));
            }
            Err(_) => {
                write_response(req, &http::error_response(WebError::Internal, head_only));
                return;
            }
        }
    }
    let is_post = matches!(method, HttpMethod::Post);
    let raw = RawRequest {
        method,
        path,
        query,
        headers,
        body,
        bound_port,
    };
    let route_path = raw.path.clone();
    let resp = super::handle_request_at(raw, state, now_secs());
    match (slot, sse_kind) {
        (Some(guard), Some(kind)) if resp.status == 200 => {
            let worker_state = Arc::clone(state);
            let worker_stop = Arc::clone(stop);
            std::thread::spawn(move || {
                stream_events(req, &worker_state, &resp, kind, guard, &worker_stop);
            });
        }
        _ => {
            write_response(req, &resp);
            // WHY spawn here: confirm / preview / batch / explore only mark state;
            // the server owns AppState for the process lifetime, so the worker
            // thread borrows it with no address round-trip.
            if is_post && resp.status == 202 {
                spawn_async_post_worker(state, &route_path, &resp.body);
            }
        }
    }
}

pub fn serve(state: Arc<AppState>) -> anyhow::Result<()> {
    // The web UI is the confirmation surface (preview -> confirm in the
    // browser): job threads must never read the terminal, or a per-cleaner
    // prompt (colima's Proceed?, a selection picker) would hang the job on
    // the launching terminal. See prompt::set_prompts_disabled.
    crate::prompt::set_prompts_disabled(true);
    serve_inner(state, true, None)
}

fn serve_inner(
    state: Arc<AppState>,
    install_ctrlc: bool,
    port_tx: Option<std::sync::mpsc::Sender<u16>>,
) -> anyhow::Result<()> {
    let stop = Arc::clone(&state.stop);
    if install_ctrlc {
        let stop = Arc::clone(&stop);
        ctrlc::set_handler(move || {
            stop.store(true, Ordering::SeqCst);
        })?;
    }
    let refresh_in_flight = Arc::new(AtomicBool::new(false));
    let scan_state = Arc::clone(&state);
    let scan_stop = Arc::clone(&stop);
    let scan_refresh = Arc::clone(&refresh_in_flight);
    let scan_handle = std::thread::spawn(move || {
        let mut first = true;
        loop {
            if !first {
                std::thread::sleep(Duration::from_millis(200));
                if scan_stop.load(Ordering::SeqCst) {
                    break;
                }
            }
            first = false;
            let stale = scan_state.snapshot.lock().map(|s| s.stale).unwrap_or(false);
            if stale && !scan_refresh.swap(true, Ordering::SeqCst) {
                api::refresh_snapshot_with_progress(&scan_state, now_secs());
                scan_refresh.store(false, Ordering::SeqCst);
            }
            if scan_stop.load(Ordering::SeqCst) {
                break;
            }
        }
    });
    let requested = state.deps.port;
    let server = tiny_http::Server::http(format!("127.0.0.1:{requested}"))
        .map_err(|e| anyhow::anyhow!("bind failed: {e}"))?;
    let bound_port = server
        .server_addr()
        .to_ip()
        .map(|a| a.port())
        .unwrap_or(requested);
    if let Some(tx) = port_tx {
        let _ = tx.send(bound_port);
    }
    let code = match state.exchange.lock() {
        Ok(mut store) => store.mint(now_secs()),
        Err(_) => anyhow::bail!("exchange store poisoned"),
    };
    let url = format!("http://127.0.0.1:{bound_port}/#exchange={code}");
    eprintln!("{url}");
    if state.deps.open_browser {
        // WHY spawn open(1): macOS offers no portable in-process URL
        // launcher for a CLI binary; a missing browser must not fail
        // the server, so the spawn result is ignored.
        let _ = std::process::Command::new("open").arg(&url).spawn();
    }
    let (tx, rx) = sync_channel::<tiny_http::Request>(16);
    let rx = Arc::new(Mutex::new(rx));
    let sse_slots = Arc::new(Mutex::new(0usize));
    let mut workers = Vec::new();
    for _ in 0..4 {
        let rx = Arc::clone(&rx);
        let state = Arc::clone(&state);
        let sse_slots = Arc::clone(&sse_slots);
        let stop = Arc::clone(&stop);
        workers.push(std::thread::spawn(move || loop {
            let req = match rx.lock().map(|guard| guard.recv()) {
                Ok(Ok(req)) => req,
                _ => break,
            };
            handle_connection(req, &state, bound_port, &sse_slots, &stop);
        }));
    }
    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        match server.recv_timeout(Duration::from_millis(200)) {
            Ok(Some(req)) => {
                if tx.send(req).is_err() {
                    break;
                }
            }
            Ok(None) => {}
            Err(_) => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
            }
        }
    }
    drop(tx);
    for worker in workers {
        let _ = worker.join();
    }
    let _ = scan_handle.join();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read};
    use std::net::TcpStream;
    use std::time::Instant;

    type CleanFn = Arc<
        dyn Fn(
                &str,
                Option<&str>,
                bool,
                &dyn crate::progress::ProgressReporter,
            ) -> anyhow::Result<crate::cleaner::CleanResult>
            + Send
            + Sync,
    >;

    fn test_state_with_clean(dir: &tempfile::TempDir, clean_fn: CleanFn) -> Arc<AppState> {
        let deps = crate::web::WebDeps {
            home: dir.path().to_path_buf(),
            config: crate::config::Config::default(),
            trash_mode: crate::trash::TrashMode::Trash,
            frozen: false,
            dev_dir: None,
            port: 0,
            open_browser: false,
            target_count: 1,
            list_cleaners: Arc::new(Vec::new),
            clean_by_name: clean_fn,
            clean_with_options: None,
            target_list: vec![
                ("uv".to_string(), "Uv cache".to_string()),
                ("brew".to_string(), "Brew cache".to_string()),
            ],
            hint_runner: Arc::new(crate::test_helpers::MockRunner::new()),
            explore_runner: Arc::new(crate::test_helpers::MockRunner::new()),
            config_path: dir.path().join("config.toml"),
        };
        let token = crate::web::auth::generate_token();
        Arc::new(AppState {
            deps,
            exchange: Mutex::new(crate::web::auth::ExchangeStore::new(token.clone())),
            snapshot: Mutex::new(crate::web::ScanSnapshot {
                targets_json: "[]".to_string(),
                advisories_json: "[]".to_string(),
                notes_json: "[]".to_string(),
                hints_apps_json: "[]".to_string(),
                total_reclaimable_bytes: 0,
                computed_at_secs: 0,
                stale: false,
            }),
            jobs: Mutex::new(crate::web::jobs::JobRegistry::default()),
            scan_progress: Mutex::new(crate::web::jobs::ScanStreamState::default()),
            explore: Mutex::new(crate::web::jobs::ExploreStreamState::default()),
            batches: Mutex::new(crate::web::jobs::BatchRegistry::default()),
            config_lock: Mutex::new(()),
            token,
            resume_secret: crate::web::auth::generate_resume_secret(),
            stop: Arc::new(AtomicBool::new(false)),
        })
    }

    fn http_post(port: u16, path: &str, token: &str, body: &[u8]) -> (u16, Vec<u8>) {
        let mut stream = TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nX-Sasurahime-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(body).unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).unwrap();
        let sep = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let (h, b) = raw.split_at(sep + 4);
        let status: u16 = String::from_utf8_lossy(h)
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        (status, b.to_vec())
    }

    #[test]
    fn serve_disables_terminal_prompts_at_boot() {
        // The fix's load-bearing line: a web job thread inherits the
        // launching terminal's TTY, so a per-cleaner prompt (colima's
        // Proceed?, a selection picker) would block the job on a dialoguer
        // stdin read the web user cannot see — dialoguer has no timeout, so
        // the job hangs until someone notices the terminal. A behavioral
        // test cannot run the real socket loop here, so this pins the boot
        // call inside serve's body (the same source-pin shape as main.rs's
        // clean_all_arm pin and generic.rs's confirm-ownership pin); the
        // flag's behavior is pinned behaviorally by prompt.rs's
        // prompts_disabled_resolves_every_prompt_path_non_interactive. The
        // body is sliced before this test module, so the needle cannot
        // match the assertion below.
        let src = include_str!("server.rs");
        let start = src.find("pub fn serve(").expect("serve source present");
        let end = src[start..]
            .find("#[cfg(test)]")
            .map(|i| start + i)
            .unwrap_or(src.len());
        let body = &src[start..end];
        assert!(
            body.contains("crate::prompt::set_prompts_disabled(true)"),
            "serve must disable terminal prompts before any job can run: a \
             web job thread must never block on a terminal prompt the web \
             user cannot see"
        );
    }

    #[test]
    fn sse_delivers_heartbeat_digests_within_2s_when_cleaner_blocks() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_with_clean(
            &tmp,
            Arc::new(|_, _, dry, _| {
                if !dry {
                    // Simulate a cleaner blocked in an external tool (no progress_tick calls)
                    std::thread::sleep(Duration::from_millis(2600));
                }
                Ok(crate::cleaner::CleanResult::freed("uv", 123, false))
            }),
        );
        let token = state.token.test_hex();
        let (port_tx, port_rx) = std::sync::mpsc::channel();
        let server_state = Arc::clone(&state);
        let server_handle =
            std::thread::spawn(move || serve_inner(server_state, false, Some(port_tx)).unwrap());
        let port = port_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        let (status, body) = http_post(
            port,
            "/api/jobs",
            &token,
            br#"{"target":"uv","dry_run":true}"#,
        );
        assert_eq!(status, 202);
        let job_id = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["job_id"]
            .as_u64()
            .unwrap();

        let (status, _) = http_post(port, &format!("/api/jobs/{job_id}/confirm"), &token, &[]);
        assert_eq!(status, 202);

        let stream_start = Instant::now();
        let mut stream = TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let req = format!(
            "GET /api/jobs/{job_id}/events HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Sasurahime-Token: {token}\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).unwrap();

        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader.read_line(&mut line).unwrap();
            assert!(n > 0, "unexpected EOF in headers");
            if line == "\r\n" || line == "\n" {
                break;
            }
        }

        let mut digest_times = Vec::new();
        let mut done_time = None;
        loop {
            line.clear();
            let n = reader.read_line(&mut line).unwrap();
            if n == 0 {
                break;
            }
            let trimmed = line.trim();
            if trimmed == "event: digest" {
                digest_times.push(Instant::now());
            } else if trimmed == "event: done" {
                done_time = Some(Instant::now());
            }
        }

        assert!(
            digest_times.len() >= 2,
            "expected >= 2 digest frames during 2.6s block, got {}",
            digest_times.len()
        );
        let done_at = done_time.expect("done event arrived");
        assert!(digest_times[0] <= done_at);
        assert!(
            digest_times[0].duration_since(stream_start) < Duration::from_millis(1900),
            "first digest took too long: {:?}",
            digest_times[0].duration_since(stream_start)
        );
        for w in digest_times.windows(2) {
            let gap = w[1].duration_since(w[0]);
            assert!(
                gap < Duration::from_millis(1900),
                "inter-digest heartbeat gap exceeded 1.9s: {gap:?}"
            );
        }

        state.stop.store(true, Ordering::SeqCst);
        server_handle.join().unwrap();
    }

    #[test]
    fn explore_sse_delivers_digest_within_1500ms_and_stops_on_signal() {
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_with_clean(
            &tmp,
            Arc::new(|_, _, _, _| Ok(crate::cleaner::CleanResult::empty("uv"))),
        );
        let token = state.token.test_hex();
        let (port_tx, port_rx) = std::sync::mpsc::channel();
        let server_state = Arc::clone(&state);
        let server_handle =
            std::thread::spawn(move || serve_inner(server_state, false, Some(port_tx)).unwrap());
        let port = port_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        // Simulate an active explore scan that pushes a digest within 300ms and holds until stop.
        {
            let mut ex = state.explore.lock().unwrap();
            ex.start_run("caches");
        }
        let digest_state = Arc::clone(&state);
        let pusher = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(250));
            let mut collector = crate::web::jobs::DigestCollector::new("explore", "caches");
            let d = collector.record_init("caches", 4, Duration::from_millis(250));
            if let Ok(mut ex) = digest_state.explore.lock() {
                ex.push_digest(d);
            }
        });

        let start = Instant::now();
        let mut stream = TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let req = format!(
            "GET /api/explore/events HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Sasurahime-Token: {token}\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).unwrap();

        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader.read_line(&mut line).unwrap();
            assert!(n > 0, "unexpected EOF in headers");
            if line == "\r\n" || line == "\n" {
                break;
            }
        }

        let elapsed = loop {
            line.clear();
            let n = reader.read_line(&mut line).unwrap();
            assert!(n > 0, "stream ended before digest");
            if line.trim() == "event: digest" {
                break start.elapsed();
            }
        };
        assert!(
            elapsed < Duration::from_millis(1500),
            "explore digest exceeded 1.5s: {elapsed:?}"
        );

        let stop_start = Instant::now();
        state.stop.store(true, Ordering::SeqCst);
        let mut rest = String::new();
        let _ = reader.read_to_string(&mut rest);
        assert!(
            stop_start.elapsed() < Duration::from_secs(1),
            "SSE stream must close within 1s after state.stop"
        );
        pusher.join().unwrap();
        server_handle.join().unwrap();
    }

    #[test]
    fn sse_max_streams_applies_across_job_scan_and_batch_routes() {
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let gate_worker = Arc::clone(&gate);
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_with_clean(
            &tmp,
            Arc::new(move |_, _, dry, _| {
                if !dry {
                    let (lock, cvar) = &*gate_worker;
                    let mut release = lock.lock().unwrap();
                    while !*release {
                        release = cvar.wait(release).unwrap();
                    }
                }
                Ok(crate::cleaner::CleanResult::freed("uv", 10, false))
            }),
        );
        let token = state.token.test_hex();
        let (port_tx, port_rx) = std::sync::mpsc::channel();
        let server_state = Arc::clone(&state);
        let server_handle =
            std::thread::spawn(move || serve_inner(server_state, false, Some(port_tx)).unwrap());
        let port = port_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        let (status, body) = http_post(
            port,
            "/api/jobs",
            &token,
            br#"{"target":"uv","dry_run":true}"#,
        );
        assert_eq!(status, 202);
        let job_id = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["job_id"]
            .as_u64()
            .unwrap();
        let (status, _) = http_post(port, &format!("/api/jobs/{job_id}/confirm"), &token, &[]);
        assert_eq!(status, 202);

        let mut open_streams = Vec::new();
        for _ in 0..MAX_SSE_STREAMS {
            let mut stream = TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let req = format!(
                "GET /api/jobs/{job_id}/events HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Sasurahime-Token: {token}\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(req.as_bytes()).unwrap();
            let mut reader = BufReader::new(stream);
            let mut status_line = String::new();
            reader.read_line(&mut status_line).unwrap();
            assert!(status_line.contains("200 OK"), "{status_line}");
            open_streams.push(reader);
        }

        // 5th SSE stream on /api/views/scan/events or /api/explore/events must get 429 too_many_streams
        for extra_route in ["/api/views/scan/events", "/api/explore/events"] {
            let mut extra = TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
            extra
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let req = format!(
                "GET {extra_route} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Sasurahime-Token: {token}\r\nConnection: close\r\n\r\n"
            );
            extra.write_all(req.as_bytes()).unwrap();
            let mut extra_buf = Vec::new();
            extra.read_to_end(&mut extra_buf).unwrap();
            let text = String::from_utf8_lossy(&extra_buf);
            assert!(
                text.contains("429"),
                "expected 429 on {extra_route}, got: {text}"
            );
            assert!(
                text.contains("too_many_streams"),
                "expected too_many_streams on {extra_route}: {text}"
            );
        }

        // Release blocked cleaner and drop streams
        {
            let (lock, cvar) = &*gate;
            *lock.lock().unwrap() = true;
            cvar.notify_all();
        }
        drop(open_streams);
        state.stop.store(true, Ordering::SeqCst);
        server_handle.join().unwrap();
    }
}
