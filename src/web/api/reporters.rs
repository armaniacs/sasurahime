//! Progress reporter implementations and the scoped heartbeat that
//! keeps SSE consumers fed while a clean runs.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::web::jobs::{safe_display_name, DigestCollector, ProgressDigest};
use crate::web::AppState;

struct HeartbeatSignal {
    stopped: Mutex<bool>,
    cvar: Condvar,
}

impl HeartbeatSignal {
    fn new() -> Self {
        Self {
            stopped: Mutex::new(false),
            cvar: Condvar::new(),
        }
    }
}

struct ScopedHeartbeatGuard<'scope, 'env> {
    signal: &'env HeartbeatSignal,
    handle: Option<std::thread::ScopedJoinHandle<'scope, ()>>,
}

impl Drop for ScopedHeartbeatGuard<'_, '_> {
    fn drop(&mut self) {
        if let Ok(mut stopped) = self.signal.stopped.lock() {
            *stopped = true;
            self.signal.cvar.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn spawn_scoped_heartbeat<'scope, 'env, F>(
    scope: &'scope std::thread::Scope<'scope, 'env>,
    signal: &'env HeartbeatSignal,
    collector: &'env Mutex<DigestCollector>,
    stop: &'env std::sync::atomic::AtomicBool,
    start: Instant,
    on_digest: F,
) -> ScopedHeartbeatGuard<'scope, 'env>
where
    F: Fn(ProgressDigest) + Send + 'scope,
{
    let handle = scope.spawn(move || loop {
        {
            let Ok(guard) = signal.stopped.lock() else {
                break;
            };
            if *guard || stop.load(Ordering::SeqCst) {
                break;
            }
            let (guard, _) = match signal.cvar.wait_timeout(guard, Duration::from_millis(200)) {
                Ok(pair) => pair,
                Err(_) => break,
            };
            if *guard || stop.load(Ordering::SeqCst) {
                break;
            }
        }
        let maybe_digest = collector
            .lock()
            .ok()
            .and_then(|mut c| c.record_heartbeat(start.elapsed()));
        if let Some(digest) = maybe_digest {
            on_digest(digest);
        }
    });
    ScopedHeartbeatGuard {
        signal,
        handle: Some(handle),
    }
}

/// Runs `work` on the calling thread inside a scoped heartbeat: a background
/// thread feeds collector digests to `on_digest` every 200 ms until the work
/// finishes (or a stop is requested), then is joined before returning.
pub(super) fn run_with_heartbeat<T, F, G>(
    state: &AppState,
    collector: &Mutex<DigestCollector>,
    start: Instant,
    on_digest: F,
    work: G,
) -> T
where
    F: Fn(ProgressDigest) + Send,
    G: FnOnce() -> T,
{
    let signal = HeartbeatSignal::new();
    std::thread::scope(|scope| {
        let hb = spawn_scoped_heartbeat(scope, &signal, collector, &state.stop, start, on_digest);
        let out = work();
        drop(hb);
        out
    })
}

pub struct WebProgressReporter<'a> {
    state: &'a AppState,
    job_id: u64,
    collector: &'a Mutex<DigestCollector>,
    start: Instant,
}

impl<'a> WebProgressReporter<'a> {
    pub fn new(
        state: &'a AppState,
        job_id: u64,
        collector: &'a Mutex<DigestCollector>,
        start: Instant,
    ) -> Self {
        Self {
            state,
            job_id,
            collector,
            start,
        }
    }
}

impl crate::progress::ProgressReporter for WebProgressReporter<'_> {
    fn show_spinner(&self) -> bool {
        false
    }

    fn progress_init(&self, label: &str, total: usize) {
        let digest = self
            .collector
            .lock()
            .ok()
            .map(|mut c| c.record_init(label, total, self.start.elapsed()));
        if let Some(d) = digest {
            if let Ok(mut jobs) = self.state.jobs.lock() {
                jobs.push_digest(self.job_id, d);
            }
        }
    }

    fn progress_tick(&self, path: &Path, current: usize, size_bytes: u64) {
        let name = safe_display_name(path);
        let maybe_digest = self
            .collector
            .lock()
            .ok()
            .and_then(|mut c| c.record_tick(&name, current, size_bytes, self.start.elapsed()));
        if let Some(d) = maybe_digest {
            if let Ok(mut jobs) = self.state.jobs.lock() {
                jobs.push_digest(self.job_id, d);
            }
        }
    }

    fn progress_finish(&self) {}
}

pub(super) struct BatchProgressReporter<'a> {
    pub(super) state: &'a AppState,
    pub(super) batch_id: u64,
    pub(super) collector: &'a Mutex<DigestCollector>,
    pub(super) start: Instant,
}

impl crate::progress::ProgressReporter for BatchProgressReporter<'_> {
    fn show_spinner(&self) -> bool {
        false
    }

    fn progress_init(&self, _label: &str, _total: usize) {}

    fn progress_tick(&self, path: &Path, _current: usize, size_bytes: u64) {
        let name = safe_display_name(path);
        let maybe_digest = self
            .collector
            .lock()
            .ok()
            .and_then(|mut c| c.record_sub_tick(&name, size_bytes, self.start.elapsed()));
        if let Some(d) = maybe_digest {
            if let Ok(mut batches) = self.state.batches.lock() {
                batches.push_digest(self.batch_id, d);
            }
        }
    }

    fn progress_finish(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::api::handle_api;
    use crate::web::api::run_batch;
    use crate::web::api::test_support::*;
    use std::sync::Arc;

    #[test]
    fn web_progress_reporter_hides_full_os_paths_in_digest() {
        use crate::progress::ProgressReporter;
        let tmp = tempfile::TempDir::new().unwrap();
        let state = test_state_in(&tmp);
        let id = state.jobs.lock().unwrap().submit("logs", None).unwrap();
        let collector = Mutex::new(DigestCollector::new("clean", "logs"));
        let rep = WebProgressReporter::new(&state, id, &collector, Instant::now());
        rep.progress_init("/tmp/secret/logs", 2);
        rep.progress_tick(Path::new("/Users/alice/secret/old-1.log"), 1, 1024);
        rep.progress_tick(Path::new("/var/folders/xyz/old-2.log"), 2, 2048);

        let view = state.jobs.lock().unwrap().get(id).unwrap();
        let digest = view.latest_digest.expect("latest_digest");
        assert_eq!(digest.completed, 2);
        assert_eq!(digest.bytes_so_far, 3072);
        assert_eq!(digest.recent_items, vec!["old-1.log", "old-2.log"]);
        let serialized = serde_json::to_string(&digest).unwrap();
        for forbidden in ["/Users/alice", "/var/folders", "/tmp/secret"] {
            assert!(
                !serialized.contains(forbidden),
                "leaked path {forbidden} in {serialized}"
            );
        }
    }

    #[test]
    fn batch_progress_reporter_preserves_completed_and_monotonic_bytes() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.target_list
            .push(("brew".to_string(), "Brew".to_string()));
        deps.clean_by_name = Arc::new(|target, _, _, rep| {
            rep.progress_init(target, 1);
            std::thread::sleep(Duration::from_millis(270));
            rep.progress_tick(Path::new("/tmp/secret/item.cache"), 1, 100);
            let name = if target == "uv" { "uv" } else { "brew" };
            Ok(crate::cleaner::CleanResult::freed(name, 200, false))
        });
        let state = test_state_with_deps(deps);
        let token = state.token.hex();
        let resp = handle_api(
            &post(
                "/api/batches",
                br#"{"items":[{"target":"uv"},{"target":"brew"}]}"#.to_vec(),
                8471,
                &token,
            ),
            &state,
            0,
        );
        assert_eq!(resp.status, 202);
        let id = serde_json::from_slice::<serde_json::Value>(&resp.body).unwrap()["batch_id"]
            .as_u64()
            .unwrap();

        run_batch(&state, id);

        let view = state.batches.lock().unwrap().get(id).unwrap();
        let digests: Vec<ProgressDigest> = view
            .events_tail
            .iter()
            .filter_map(|frame| {
                let data = frame
                    .strip_prefix("event: digest\ndata: ")?
                    .trim_end_matches("\n\n");
                serde_json::from_str::<ProgressDigest>(data).ok()
            })
            .collect();
        assert!(digests.len() >= 3, "expected >= 3 digests, got {digests:?}");
        for w in digests.windows(2) {
            assert!(
                w[1].completed >= w[0].completed,
                "completed regressed from {} to {}: {digests:?}",
                w[0].completed,
                w[1].completed
            );
            assert!(
                w[1].bytes_so_far >= w[0].bytes_so_far,
                "bytes_so_far regressed from {} to {}: {digests:?}",
                w[0].bytes_so_far,
                w[1].bytes_so_far
            );
            assert!(w[1].seq > w[0].seq);
        }
        assert_eq!(digests.last().unwrap().completed, 2);
    }
}
