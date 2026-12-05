//! Job and batch execution engines: run_job / run_preview_job / run_batch
//! and the single owner of post-clean completion (`finish_clean_outcome`).

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::jobs::{
    build_skipped_details, classify_error_summary, extract_apfs_sudo_commands, preview_approvals,
    resolve_confirmations,
};
use super::reporters::{run_with_heartbeat, BatchProgressReporter, WebProgressReporter};
use crate::cleaner::{CleanResult, ConfirmationRequirement};
use crate::web::http::WebError;
use crate::web::jobs::{
    format_event, BatchItemResult, DigestCollector, ErrorSummary, JobRegistry, PreviewSummary,
    SkippedDetail,
};
use crate::web::{invoke_clean, AppState, WebCleanParams};

/// Artifacts computed from a successful clean outcome. Single definition of
/// the skipped-details build and of the apfs-snapshot sudo special case,
/// shared by every consumer of a clean outcome.
pub(super) struct CleanOkArtifacts {
    pub(super) freed: u64,
    pub(super) skipped: usize,
    pub(super) skipped_details: Vec<SkippedDetail>,
    pub(super) sudo_commands: Vec<String>,
}

pub(super) fn clean_outcome_artifacts(
    target: &str,
    result: &CleanResult,
    home: &Path,
) -> CleanOkArtifacts {
    CleanOkArtifacts {
        freed: result.bytes_freed,
        skipped: result.skipped.len(),
        skipped_details: build_skipped_details(&result.skipped, home),
        sudo_commands: if target == "apfs-snapshot" {
            extract_apfs_sudo_commands(&result.skipped)
        } else {
            Vec::new()
        },
    }
}

/// What callers still need from a successful outcome once the owner has
/// updated the registry: the freed byte count and the skipped entry count.
struct CleanOkTotals {
    freed: u64,
    skipped: usize,
}

/// How the caller wants the job registry updated once a clean outcome is
/// known. Each variant mirrors one runner's exact finish call and event
/// sequence.
#[derive(Clone, Copy)]
enum CleanOutcomeMode<'a> {
    /// run_job: terminal clean; finish_with_details + one `done` event.
    Final,
    /// run_preview_job: finish_preview_with_details + `preview` and `done`.
    JobPreview {
        confirmations: &'a [ConfirmationRequirement],
    },
    /// run_batch item: set_preview_details + one `preview` event.
    BatchItemPreview {
        confirmations: &'a [ConfirmationRequirement],
    },
}

/// Single owner of everything that happens after a web clean outcome is
/// known: skipped details, the apfs-snapshot sudo special case, the job
/// registry transition, the emitted events and the error classification.
/// run_job, run_preview_job and run_batch all route through here so future
/// post-processing additions only need one edit.
///
/// `jobs` is the already-locked registry; `None` means the lock could not be
/// taken. Registry-backed steps are then skipped exactly like the original
/// per-site `if let Ok(mut jobs)` guards: run_job / run_preview_job stay
/// fully silent on failure, while run_batch still logs and classifies the
/// error and only skips the cancel of the submitted job.
fn finish_clean_outcome(
    jobs: Option<&mut JobRegistry>,
    job_id: u64,
    target: &str,
    outcome: &Result<CleanResult, anyhow::Error>,
    home: &Path,
    log_subject: &str,
    mode: CleanOutcomeMode<'_>,
) -> Result<CleanOkTotals, ErrorSummary> {
    let result = match outcome {
        Ok(result) => result,
        Err(e) => {
            let summary = classify_error_summary(e);
            let msg = summary.message.clone();
            match mode {
                CleanOutcomeMode::BatchItemPreview { .. } => {
                    eprintln!("[web] {log_subject} failed: {e:#}");
                    if let Some(jobs) = jobs {
                        let _ = jobs.cancel(job_id);
                    }
                }
                CleanOutcomeMode::Final => {
                    if let Some(jobs) = jobs {
                        eprintln!("[web] {log_subject} failed: {e:#}");
                        jobs.push_event(
                            job_id,
                            format_event("error", &format!("clean failed: {msg}")),
                        );
                        jobs.finish_with_details(
                            job_id,
                            0,
                            0,
                            false,
                            crate::cleaner::Removal::Unknown,
                            Vec::new(),
                            Some(summary.clone()),
                            Vec::new(),
                        );
                    }
                }
                CleanOutcomeMode::JobPreview { .. } => {
                    if let Some(jobs) = jobs {
                        eprintln!("[web] {log_subject} failed: {e:#}");
                        if jobs.fail_preview_with_summary(job_id, summary.clone()) {
                            jobs.push_event(
                                job_id,
                                format_event("error", &format!("preview failed: {msg}")),
                            );
                        }
                    }
                }
            }
            return Err(summary);
        }
    };
    let artifacts = clean_outcome_artifacts(target, result, home);
    if let Some(jobs) = jobs {
        match mode {
            CleanOutcomeMode::Final => {
                jobs.finish_with_details(
                    job_id,
                    artifacts.freed,
                    artifacts.skipped,
                    result.uses_trash,
                    result.removal,
                    artifacts.skipped_details,
                    None,
                    artifacts.sudo_commands,
                );
                jobs.push_event(
                    job_id,
                    format_event(
                        "done",
                        &format!(
                            "freed_bytes {} skipped {}",
                            artifacts.freed, artifacts.skipped
                        ),
                    ),
                );
            }
            CleanOutcomeMode::JobPreview { confirmations } => {
                if jobs.finish_preview_with_details(
                    job_id,
                    artifacts.freed,
                    artifacts.skipped,
                    confirmations.to_vec(),
                    artifacts.skipped_details,
                    artifacts.sudo_commands,
                ) {
                    jobs.push_event(
                        job_id,
                        format_event(
                            "preview",
                            &serde_json::json!({
                                "job_id": job_id,
                                "freed_bytes": artifacts.freed,
                                "skipped": artifacts.skipped,
                                "confirmations_required": confirmations,
                            })
                            .to_string(),
                        ),
                    );
                    jobs.push_event(
                        job_id,
                        format_event(
                            "done",
                            &serde_json::json!({
                                "job_id": job_id,
                                "state": "preview",
                                "freed_bytes": artifacts.freed,
                                "skipped": artifacts.skipped,
                            })
                            .to_string(),
                        ),
                    );
                }
            }
            CleanOutcomeMode::BatchItemPreview { confirmations } => {
                jobs.set_preview_details(
                    job_id,
                    artifacts.freed,
                    artifacts.skipped,
                    confirmations.to_vec(),
                    artifacts.skipped_details,
                    artifacts.sudo_commands,
                );
                jobs.push_event(
                    job_id,
                    format_event(
                        "preview",
                        &format!(
                            "freed_bytes {} skipped {}",
                            artifacts.freed, artifacts.skipped
                        ),
                    ),
                );
            }
        }
    }
    Ok(CleanOkTotals {
        freed: artifacts.freed,
        skipped: artifacts.skipped,
    })
}

pub fn run_preview_job(state: &AppState, id: u64) {
    let (target, mut params) = match state.jobs.lock() {
        Ok(jobs) => match jobs.clean_params(id) {
            Some(pair) => pair,
            None => return,
        },
        Err(_) => return,
    };
    let confirmations = resolve_confirmations(
        &target,
        params.sub.as_deref(),
        params.selected_items.as_deref(),
        params.apfs_thin,
        &state.deps,
    );
    params.approved_confirmations = preview_approvals(&confirmations);
    let start = Instant::now();
    let collector = Mutex::new(DigestCollector::new("preview", &target));
    if let Ok(mut c) = collector.lock() {
        let _ = c.record_init(&target, 1, Duration::ZERO);
    }
    let outcome = run_with_heartbeat(
        state,
        &collector,
        start,
        |digest| {
            if let Ok(mut jobs) = state.jobs.lock() {
                jobs.push_digest(id, digest);
            }
        },
        || {
            let reporter = WebProgressReporter::new(state, id, &collector, start);
            invoke_clean(&state.deps, &target, &params, true, &reporter)
        },
    );
    let _ = finish_clean_outcome(
        state.jobs.lock().ok().as_deref_mut(),
        id,
        &target,
        &outcome,
        &state.deps.home,
        &format!("job {id} preview"),
        CleanOutcomeMode::JobPreview {
            confirmations: &confirmations,
        },
    );
}

pub fn run_batch(state: &AppState, id: u64) {
    let items = match state.batches.lock() {
        Ok(batches) => match batches.items(id) {
            Some(items) => items,
            None => return,
        },
        Err(_) => return,
    };
    let total = items.len();
    let start = Instant::now();
    let first_target = items.first().map(|i| i.target.as_str()).unwrap_or("batch");
    let collector = Mutex::new(DigestCollector::new("preview", first_target));
    if let Ok(mut c) = collector.lock() {
        let _ = c.record_init(first_target, total, Duration::ZERO);
    }
    let mut cumulative_bytes: u64 = 0;
    let mut any_ok = false;

    run_with_heartbeat(
        state,
        &collector,
        start,
        |digest| {
            if let Ok(mut batches) = state.batches.lock() {
                batches.push_digest(id, digest);
            }
        },
        || {
            let reporter = BatchProgressReporter {
                state,
                batch_id: id,
                collector: &collector,
                start,
            };
            for (idx, item) in items.iter().enumerate() {
                if state.stop.load(Ordering::SeqCst) {
                    break;
                }
                let start_digest = collector.lock().ok().map(|mut c| {
                    c.set_target(&item.target, total);
                    c.set_progress(idx, total, cumulative_bytes);
                    c.force_digest(start.elapsed())
                });
                if let Some(d) = start_digest {
                    if let Ok(mut batches) = state.batches.lock() {
                        batches.push_digest(id, d);
                    }
                }
                let confirmations = resolve_confirmations(
                    &item.target,
                    item.sub.as_deref(),
                    item.items.as_deref(),
                    item.thin,
                    &state.deps,
                );
                let job_res = state.jobs.lock().ok().map(|mut jobs| {
                    jobs.submit_with_options(
                        &item.target,
                        item.sub.as_deref(),
                        item.items.clone(),
                        item.thin,
                        confirmations.clone(),
                    )
                });
                let item_result = match job_res {
                    Some(Ok(job_id)) => {
                        let params = WebCleanParams {
                            sub: item.sub.clone(),
                            selected_items: item.items.clone(),
                            approved_confirmations: preview_approvals(&confirmations),
                            apfs_thin: item.thin,
                        };
                        let outcome =
                            invoke_clean(&state.deps, &item.target, &params, true, &reporter);
                        match finish_clean_outcome(
                            state.jobs.lock().ok().as_deref_mut(),
                            job_id,
                            &item.target,
                            &outcome,
                            &state.deps.home,
                            &format!("batch {id} item {} preview", item.target),
                            CleanOutcomeMode::BatchItemPreview {
                                confirmations: &confirmations,
                            },
                        ) {
                            Ok(totals) => {
                                cumulative_bytes = cumulative_bytes.saturating_add(totals.freed);
                                any_ok = true;
                                BatchItemResult {
                                    target: item.target.clone(),
                                    sub: item.sub.clone(),
                                    job_id: Some(job_id),
                                    preview: Some(PreviewSummary {
                                        freed_bytes: totals.freed,
                                        skipped: totals.skipped,
                                        confirmations_required: confirmations,
                                    }),
                                    error: None,
                                    error_summary: None,
                                }
                            }
                            Err(summary) => BatchItemResult {
                                target: item.target.clone(),
                                sub: item.sub.clone(),
                                job_id: None,
                                preview: None,
                                error: Some(summary.message.clone()),
                                error_summary: Some(summary),
                            },
                        }
                    }
                    Some(Err(WebError::Conflict { code })) => BatchItemResult {
                        target: item.target.clone(),
                        sub: item.sub.clone(),
                        job_id: None,
                        preview: None,
                        error: Some(code.to_string()),
                        error_summary: None,
                    },
                    _ => BatchItemResult {
                        target: item.target.clone(),
                        sub: item.sub.clone(),
                        job_id: None,
                        preview: None,
                        error: Some("internal".to_string()),
                        error_summary: None,
                    },
                };
                if let Ok(mut batches) = state.batches.lock() {
                    batches.record_item(id, item_result);
                }
                let done_digest = collector.lock().ok().and_then(|mut c| {
                    c.record_snapshot_tick(
                        &item.target,
                        idx + 1,
                        total,
                        cumulative_bytes,
                        start.elapsed(),
                    )
                });
                if let Some(d) = done_digest {
                    if let Ok(mut batches) = state.batches.lock() {
                        batches.push_digest(id, d);
                    }
                }
            }
        },
    );

    if let Ok(mut batches) = state.batches.lock() {
        batches.finish(id, !any_ok && !items.is_empty());
    }
}

// WHY detached run: confirm only flips state, so the real clean borrows process-lifetime AppState here.
pub fn run_job(state: &AppState, id: u64) {
    let start = Instant::now();
    let collector = Mutex::new(DigestCollector::new("clean", ""));
    let (target, params) = match state.jobs.lock() {
        Ok(mut jobs) => {
            let (target, params) = match jobs.clean_params(id) {
                Some(pair) => pair,
                None => return,
            };
            jobs.push_event(id, format_event("started", "running"));
            if let Ok(mut c) = collector.lock() {
                let init = c.record_init(&target, 0, Duration::ZERO);
                jobs.push_digest(id, init);
            }
            (target, params)
        }
        Err(_) => return,
    };
    let outcome = run_with_heartbeat(
        state,
        &collector,
        start,
        |digest| {
            if let Ok(mut jobs) = state.jobs.lock() {
                jobs.push_digest(id, digest);
            }
        },
        || {
            let reporter = WebProgressReporter::new(state, id, &collector, start);
            invoke_clean(&state.deps, &target, &params, false, &reporter)
        },
    );
    let _ = finish_clean_outcome(
        state.jobs.lock().ok().as_deref_mut(),
        id,
        &target,
        &outcome,
        &state.deps.home,
        &format!("job {id} clean"),
        CleanOutcomeMode::Final,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cleaner::{SkipCause, SkippedEntry};
    use crate::web::api::handle_api;
    use crate::web::api::test_support::*;
    use std::path::PathBuf;
    use std::sync::Arc;

    #[test]
    fn run_job_error_frame_hides_os_path() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.clean_by_name = Arc::new(|_, _, dry, _| {
            if dry {
                return Ok(crate::cleaner::CleanResult::freed("uv", 1, false));
            }
            anyhow::bail!("clean failed at /tmp/sasurahime-secret-path: permission denied")
        });
        let state = test_state_with_deps(deps);
        let hex = state.token.hex();
        let body = br#"{"target":"uv","dry_run":true}"#.to_vec();
        let resp = handle_api(&post("/api/jobs", body, 8471, &hex), &state, 0);
        assert_eq!(resp.status, 202);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        let id = v["job_id"].as_u64().unwrap();
        let resp = handle_api(
            &post(&format!("/api/jobs/{id}/confirm"), Vec::new(), 8471, &hex),
            &state,
            0,
        );
        assert_eq!(resp.status, 202);
        run_job(&state, id);
        let view = state.jobs.lock().unwrap().get(id).unwrap();
        assert_eq!(view.state, "done");
        assert_eq!(view.freed_bytes, 0);
        for frame in &view.events_tail {
            assert!(!frame.contains("/tmp"), "leaked os path in {frame:?}");
            assert!(
                !frame.contains("permission denied"),
                "leaked os error in {frame:?}"
            );
        }
        assert!(view.events_tail.iter().any(|f| f.contains("clean failed")));
        let resp = handle_api(&get(&format!("/api/jobs/{id}"), 8471, &hex), &state, 0);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        let rendered = serde_json::to_string(&v["job"]).unwrap();
        assert!(!rendered.contains("/tmp"));
    }

    #[test]
    fn run_job_passes_sub_to_the_clean_seam() {
        let tmp = tempfile::TempDir::new().unwrap();
        #[allow(clippy::type_complexity)]
        let captured: Arc<std::sync::Mutex<Vec<(String, Option<String>)>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let cap = captured.clone();
        let mut deps = test_deps_in(&tmp);
        deps.clean_by_name = Arc::new(move |name, sub, _dry, _rep| {
            cap.lock()
                .unwrap()
                .push((name.to_string(), sub.map(|s| s.to_string())));
            // WHY literal: CleanResult::empty requires &'static str; the
            // runtime `name` is still captured above for the assertion.
            Ok(crate::cleaner::CleanResult::empty("hints"))
        });
        let state = test_state_with_deps(deps);
        {
            let mut jobs = state.jobs.lock().unwrap();
            let id = jobs.submit("hints", Some("Microsoft Edge")).unwrap();
            jobs.set_preview(id, 5, 0);
            jobs.confirm(id).unwrap();
        }
        run_job(&state, 0);
        let calls = captured.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "hints");
        assert_eq!(calls[0].1.as_deref(), Some("Microsoft Edge"));
    }

    #[test]
    fn failed_and_zero_byte_jobs_record_no_history() {
        // HOME pointed at a tempdir makes a (buggy) history write observable
        // instead of polluting the developer's real history. The swap is
        // serialized under TEST_LOCK because HOME is process-global, like the
        // batch.rs history probes. Two jobs run: one whose real clean fails,
        // one that frees zero bytes. Neither may reach the recording guard.
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let _lock = crate::context::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let _guard = crate::test_helpers::EnvGuard::set("HOME", &home.to_string_lossy());
        let history_path = home.join(".local/share/sasurahime/history.json");

        // Failed real clean: the preview succeeds, the terminal clean errors.
        let mut deps = test_deps_in(&tmp);
        deps.clean_by_name = Arc::new(|_, _, dry, _| {
            if dry {
                return Ok(crate::cleaner::CleanResult::freed("uv", 1, false));
            }
            anyhow::bail!("clean exploded")
        });
        let state = test_state_with_deps(deps);
        let hex = state.token.hex();
        let resp = handle_api(
            &post(
                "/api/jobs",
                br#"{"target":"uv","dry_run":true}"#.to_vec(),
                8471,
                &hex,
            ),
            &state,
            0,
        );
        assert_eq!(resp.status, 202);
        let id = serde_json::from_slice::<serde_json::Value>(&resp.body).unwrap()["job_id"]
            .as_u64()
            .unwrap();
        let resp = handle_api(
            &post(&format!("/api/jobs/{id}/confirm"), Vec::new(), 8471, &hex),
            &state,
            0,
        );
        assert_eq!(resp.status, 202);
        run_job(&state, id);
        let view = state.jobs.lock().unwrap().get(id).unwrap();
        assert_eq!(view.state, "done");
        assert!(!history_path.exists(), "a failed job must not be recorded");

        // Zero-byte real run: the owner's guard short-circuits before any I/O.
        let mut deps = test_deps_in(&tmp);
        deps.clean_by_name = Arc::new(|_, _, _, _| Ok(crate::cleaner::CleanResult::empty("uv")));
        let state = test_state_with_deps(deps);
        let hex = state.token.hex();
        let resp = handle_api(
            &post(
                "/api/jobs",
                br#"{"target":"uv","dry_run":true}"#.to_vec(),
                8471,
                &hex,
            ),
            &state,
            0,
        );
        assert_eq!(resp.status, 202);
        let id = serde_json::from_slice::<serde_json::Value>(&resp.body).unwrap()["job_id"]
            .as_u64()
            .unwrap();
        let resp = handle_api(
            &post(&format!("/api/jobs/{id}/confirm"), Vec::new(), 8471, &hex),
            &state,
            0,
        );
        assert_eq!(resp.status, 202);
        run_job(&state, id);
        let view = state.jobs.lock().unwrap().get(id).unwrap();
        assert_eq!(view.state, "done");
        assert_eq!(view.freed_bytes, 0);
        assert!(
            !history_path.exists(),
            "a zero-byte real run must not be recorded"
        );
    }

    #[test]
    fn batch_item_preview_failure_keeps_the_stderr_subject_bytes() {
        // The batch preview failure line is greppable output with a
        // byte-parity contract: "[web] batch {id} item {target} preview
        // failed: ...". A past refactor dropped the "preview" segment
        // (restored in 2072fc2); pin the two source fragments so the shape
        // cannot drift again. The needles sit in finish_clean_outcome's
        // error branch and run_batch's subject, so a source pin is the only
        // layer that can hold them: no E2E target fails deterministically,
        // and the eprintln is not capturable in-process.
        let src = include_str!("runners.rs");
        // As in the explore pin above, the needles are assembled from
        // pieces so this test's own source cannot match them.
        let subject = concat!("format!(\"batch {id} item {} prev", "iew\", item.target)");
        let log_line = concat!("\"[web] {log_subject} fail", "ed: {e:#}\"");
        assert!(
            src.contains(subject),
            "the batch preview failure subject must keep the 'preview' segment"
        );
        assert!(
            src.contains(log_line),
            "the failure log line must keep the [web] subject prefix"
        );
    }

    #[test]
    fn run_preview_job_does_not_emit_error_when_cancelled() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.clean_by_name = Arc::new(|_, _, _, _| Err(anyhow::anyhow!("cancelled upstream")));
        let state = test_state_with_deps(deps);
        let id = state
            .jobs
            .lock()
            .unwrap()
            .submit_preview("uv", None)
            .unwrap();
        state.jobs.lock().unwrap().cancel(id).unwrap();

        run_preview_job(&state, id);
        let view = state.jobs.lock().unwrap().get(id).unwrap();
        assert_eq!(view.state, "cancelled");
        assert!(
            !view
                .events_tail
                .iter()
                .any(|e| e.starts_with("event: error")),
            "cancelled job should not get spurious error event: {:?}",
            view.events_tail
        );
    }

    #[test]
    fn run_job_exposes_sudo_commands_and_error_summary_via_jobs_get() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut deps = test_deps_in(&tmp);
        deps.target_list = vec![
            ("apfs-snapshot".to_string(), "APFS".to_string()),
            ("uv".to_string(), "Uv".to_string()),
        ];
        deps.clean_with_options = Some(Arc::new(|target, _, dry, _| {
            if dry {
                return Ok(crate::cleaner::CleanResult::empty("uv"));
            }
            if target == "apfs-snapshot" {
                return Ok(crate::cleaner::CleanResult {
                    name: "apfs-snapshot",
                    bytes_freed: 0,
                    uses_trash: false,
                    removal: crate::cleaner::Removal::Nothing,
                    skipped: vec![SkippedEntry {
                        path: PathBuf::from("2026-05-10-120000"),
                        reason: SkipCause::Reason("must be root".to_string()),
                    }],
                });
            }
            Err(anyhow::Error::new(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "/var/folders/secret/path",
            )))
        }));
        let state = test_state_with_deps(deps);
        let token = state.token.hex();

        let snap_id = state
            .jobs
            .lock()
            .unwrap()
            .submit("apfs-snapshot", None)
            .unwrap();
        state.jobs.lock().unwrap().confirm(snap_id).unwrap();
        run_job(&state, snap_id);
        let snap_resp = handle_api(
            &get(&format!("/api/jobs/{snap_id}"), 8471, &token),
            &state,
            0,
        );
        let sv: serde_json::Value = serde_json::from_slice(&snap_resp.body).unwrap();
        assert_eq!(
            sv["job"]["sudo_commands"][0],
            "sudo tmutil deletelocalsnapshots 2026-05-10-120000"
        );
        assert_eq!(sv["job"]["skipped_details"][0]["path"], "2026-05-10-120000");

        let uv_id = state.jobs.lock().unwrap().submit("uv", None).unwrap();
        state.jobs.lock().unwrap().confirm(uv_id).unwrap();
        run_job(&state, uv_id);
        let uv_resp = handle_api(&get(&format!("/api/jobs/{uv_id}"), 8471, &token), &state, 0);
        let uv: serde_json::Value = serde_json::from_slice(&uv_resp.body).unwrap();
        assert_eq!(uv["job"]["error_summary"]["category"], "permission");
        let serialized = serde_json::to_string(&uv["job"]).unwrap();
        assert!(!serialized.contains("/var/folders"));
    }
}
