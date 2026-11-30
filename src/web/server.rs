//! Loopback server: worker pool, SSE streaming and confirm dispatch.

use std::io::Write;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::sync_channel,
    Arc, Mutex,
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::{api, AppState};
use crate::web::http::{self, HttpMethod, RawRequest, RawResponse, WebError};

// WHY 4 slots for 4 workers: streams run detached and never hold a worker,
// so the cap bounds concurrent streams, not pool occupancy.
const MAX_SSE_STREAMS: usize = 4;

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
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

fn stream_events(
    req: tiny_http::Request,
    state: &AppState,
    initial: &RawResponse,
    raw_path: &str,
    _slot: SseSlot,
    stop: &AtomicBool,
) {
    let id = match api::job_id_from(raw_path, "/events") {
        Some(id) => id,
        None => return,
    };
    let mut writer = req.into_writer();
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
    if writer.write_all(head.as_bytes()).is_err() {
        return;
    }
    // WHY stream from index 0 instead of the snapshot body: the body was
    // rendered before this thread started, so events pushed in between were
    // either duplicated or skipped depending on thread timing. Replaying
    // from the log with an event-count cursor covers both sides of the race.
    let mut sent: u64 = 0;
    loop {
        std::thread::sleep(Duration::from_millis(500));
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let view = match state.jobs.lock() {
            Ok(jobs) => jobs.get(id),
            Err(_) => return,
        };
        let Some(view) = view else {
            return;
        };
        if view.event_count > sent {
            let pending = (view.event_count - sent) as usize;
            let start = view.events_tail.len().saturating_sub(pending);
            let chunk = view.events_tail[start..].concat();
            if writer.write_all(chunk.as_bytes()).is_err() {
                return;
            }
            if writer.flush().is_err() {
                return;
            }
            sent = view.event_count;
        }
        if view.state == "done" || view.state == "cancelled" {
            return;
        }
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
    let wants_events = matches!(method, HttpMethod::Get)
        && path.starts_with("/api/jobs/")
        && path.ends_with("/events");
    let mut slot: Option<SseSlot> = None;
    if wants_events {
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
    match slot {
        Some(guard) if resp.status == 200 => {
            let worker_state = Arc::clone(state);
            let worker_stop = Arc::clone(stop);
            std::thread::spawn(move || {
                stream_events(req, &worker_state, &resp, &route_path, guard, &worker_stop);
            });
        }
        _ => {
            write_response(req, &resp);
            // WHY spawn here: confirm only marks the job Running; the
            // server owns AppState for the process lifetime, so the
            // worker thread borrows it with no address round-trip.
            if is_post && resp.status == 202 {
                if let Some(id) = api::job_id_from(&route_path, "/confirm") {
                    let worker_state = Arc::clone(state);
                    std::thread::spawn(move || api::run_job(&worker_state, id));
                }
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
    let stop = Arc::new(AtomicBool::new(false));
    {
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
                std::thread::sleep(Duration::from_secs(1));
                if scan_stop.load(Ordering::SeqCst) {
                    break;
                }
            }
            first = false;
            let stale = scan_state.snapshot.lock().map(|s| s.stale).unwrap_or(false);
            if stale && !scan_refresh.swap(true, Ordering::SeqCst) {
                let fresh = api::refresh_snapshot(&scan_state.deps, now_secs());
                if let Ok(mut guard) = scan_state.snapshot.lock() {
                    *guard = fresh;
                }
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
}
