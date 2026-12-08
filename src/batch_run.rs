//! One batch-execution path: run_batch / run_selected_batch plus the
//! shared carry types. Reporting helpers live in [`crate::batch_report`],
//! the history guard in [`crate::batch_history`].
use crate::cleaner::CancelClassified;
use crate::batch_history::write_history_entry_if_needed;
use crate::batch_report::{gated_post_clean_note, skipped_detail};

/// One batch failure carried as a typed error: the cleaner name plus the
/// whole `anyhow::Error` (cause/context chain intact), instead of a
/// flattened `to_string()` that throws the chain away at collection time.
/// Stage 3 (the single/batch unification, PBI 2026-11-21-05) rebuilds the
/// single-target `Err` contract from this — see
/// [`report_single_target`]'s doc.
#[derive(Debug)]
pub struct BatchFailure {
    pub name: String,
    pub error: anyhow::Error,
}

/// Summary of a batch clean run: what the callers print afterwards.
pub struct BatchSummary {
    pub total_freed: u64,
    /// Per-target failures (typed error carry), reported by the caller.
    pub failures: Vec<BatchFailure>,
    /// Targets the user cancelled (cleaner name), reported by the caller as
    /// a neutral `cancelled by user` line — a cancel is a run-level
    /// decision, not an error, so it never lands in `failures`.
    pub cancelled: Vec<String>,
    /// Per-entry skips (cleaner name + "path: reason"), reported by the
    /// caller in the single-target "N file(s) skipped" shape.
    pub skipped: Vec<(String, String)>,
    /// Stage-3 carry: each successful cleaner's `CleanResult`, in loop
    /// order, so the single/batch unification can rebuild the single-target
    /// contract (a "succeeded but exit_code() == 1" result survives the
    /// summary instead of being compressed into `total_freed`). Consumed
    /// by [`report_single_target`]; see `run_batch`'s doc.
    pub results: Vec<crate::cleaner::CleanResult>,
}

/// The ONE batch execution path: spinner per cleaner, result accumulation,
/// post-clean notes, the single history-write guard, and per-target error
/// collection. Skip policies stay at the call sites — they are genuinely
/// different per entry point.
///
/// Reporter use per branch: the ANIMATED branch binds the cleaner's progress
/// to the shared spinner (`with_spinner_result_progress`); the NON-animated
/// branch passes `reporter` straight to the cleaner. The [OK]/[FAILED]
/// status line is owned by the reporter kind on both paths: the non-animated
/// branch prints it only when `reporter.show_spinner()` (a quiet reporter —
/// deep-suppress — gets none, matching the single-target path), and the
/// animated branch is keyed on the caller's `animated` flag, which is never
/// derived from `show_spinner` (no-tick-while-prompting: a cleaner on this
/// path may still prompt, and a derived steady tick would redraw the line
/// under the prompt).
///
/// Output-line families (stage 3, PBI 2026-11-21-05): the display families
/// have ONE owner — [`report_single_target`] on the single engine, and the
/// collection-shaped delivery below plus the shared family helpers on the
/// batch engine. The engines share the data path (this summary IS the
/// single engine's carry, via [`BatchSummary::from_single_outcome`]); what
/// differs is only the delivery: the batch prints after the loop through
/// `report_batch_failures` / `report_total_freed` (PBI-33 recorded
/// decision, option b), the single engine prints immediately.
///
/// | # | Line family | Owner (stage 3) | Gate |
/// |---|---|---|---|
/// | 1 | status line (`[OK]`/`[FAILED]`) | single: [`report_single_target`]'s token emission (SharedSpinner(false) mechanics in `run_clean_target`); batch: fused with the spinner mechanics — animated → `with_spinner_result_progress` / `show_spinner()` → `with_spinner_result` / quiet → none; the token RULES are one contract ([OK] / cancel-silent / [FAILED]) | `animated` is the caller's flag, never derived from `show_spinner()`; a `CleanCancelled` Err prints no status token on either path; the classification is owned by the `CancelClassified` impl beside `CleanCancelled` (cleaner.rs), not by the emission |
/// | 2 | cancel line | single: [`report_single_target`] (silent `Ok(cancelled)`, no token, no history row); batch: `summary.cancelled` → the caller's neutral `cancelled by user` line (`report_batch_failures`) | `CancelClassified::is_user_cancelled` predicate (the ONE cancel predicate, cleaner.rs) |
/// | 3 | note line (`post_clean_note`) | the one gate [`gated_post_clean_note`], called by [`report_single_target`] (single) and by this loop (batch) | single: `show_spinner()` && !`dry_run`; batch: `with_notes` && `show_spinner()` && !`dry_run` — `--deep-suppress` hides; default and `--suppress` show; a dry run always hides |
/// | 4 | freed line | single: [`report_single_target`] (per-target `freed_message`); batch: the caller's closing `Total freed` line (`report_total_freed`) | single: `show_spinner()` && !`dry_run` — a dry run's result bytes are the plan, never "Freed"; batch: the summary's `total_freed`, which a dry run never aggregates into |
/// | 5 | skip lines | single: [`report_single_target`] (nameless `N file(s) skipped` + `path: reason`); batch: `summary.skipped` → `report_batch_failures` (named shape, cleaner name included) | when `skipped` is non-empty |
/// | 6 | exit code | INTENTIONAL ASYMMETRY, not unified (deep-dig ruling 2): single = CLI error custom (`exit_code() != 0` → exit 1 via `run_and_exit`), batch = report-only (always exit 0) | pinned by the PBI 78 scope fence 2 |
///
/// Stage-3 carry (consumed, no longer a preparation): `failures` keeps
/// each error as an `anyhow::Error` (cause/context chain intact) and
/// `results` keeps each successful [`CleanResult`] in loop order, so
/// [`BatchSummary::from_single_outcome`] + [`report_single_target`] can
/// rebuild the single-target `Err` contract and return the "succeeded but
/// exit_code() == 1" result without loss. The batch callers keep reading
/// `failures` / `skipped` / `cancelled` through `report_batch_failures`.
///
/// Stage-3 trap: do NOT let [`report_single_target`] display or record
/// `results[0].name` — `CleanResult::name` is a pub field whose equality
/// with the batch loop's `c.name()` is NOT pinned by any test (a non-
/// invariant), so the display and history labels must keep coming from the
/// batch's own cleaner name, the same label the branches above already
/// use. The source pin
/// `report_single_target_never_reads_the_result_name` (this file's tests)
/// keeps it that way.
///
/// Round-7 contract, restated by the 2026-11-21 deep-dig ruling (goal over
/// means: the original wording "form enum plus stage 3" named one candidate
/// mechanism; the goal it served — one owner per line family — is what the
/// contract protects, so it now reads "the unified report mechanism plus
/// stage 3"): a change to a line family's semantics (a new family, a gate
/// move, a gate condition change) must land in the ONE owner;
/// a `run_batch` argument-list change takes the unified report mechanism
/// plus stage 3 in the same PR; a new line family shared by both engines
/// takes stage 3 plus the unified mechanism; a one-sided note-gate change
/// bundles it. The one-PR bundling requirement (the full BatchOptions
/// migration plus stage 3 together) was kept and discharged by that PR. The
/// shipped mechanism is [`BatchOptions`] (the argument struct, not a form
/// enum — the three spinner mechanics measured across the engines, single:
/// SharedSpinner(false), batch: animated / non-animated + show_spinner,
/// would fork this dispatch per enum variant without a byte of output
/// change to show for it) plus [`report_single_target`].
pub fn run_batch(
    cleaners: &[&dyn crate::cleaner::Cleaner],
    opts: &crate::cleaner::CleanOptions,
    reporter: &dyn crate::progress::ProgressReporter,
    batch_opts: BatchOptions,
) -> BatchSummary {
    // Named destructure: the `animated` flag keeps its own name at the
    // dispatch (the source pin run_batch_status_line_is_owned_by_the_
    // reporter_kind anchors on it), and a bool swap stays a compile error.
    let BatchOptions {
        dry_run,
        animated,
        with_notes,
    } = batch_opts;
    let trash_mode = opts.trash_mode == crate::trash::TrashMode::Trash;
    let mut summary = BatchSummary {
        total_freed: 0,
        failures: Vec::new(),
        cancelled: Vec::new(),
        skipped: Vec::new(),
        results: Vec::new(),
    };
    for c in cleaners {
        let msg = format!("Cleaning {}...", c.name());
        let result = if animated {
            // No steady tick while a cleaner may still prompt: the animated
            // branch is for flows that already suppressed its prompts.
            crate::progress::with_spinner_result_progress(&msg, animated, |rep| {
                c.clean(dry_run, rep, opts)
            })
        } else if reporter.show_spinner() {
            // Spinner reporter: the plain non-animated spinner draws the
            // one status line, exactly like the single-target path.
            crate::progress::with_spinner_result(&msg, || c.clean(dry_run, reporter, opts))
        } else {
            // Quiet reporter (deep-suppress): no spinner, no status line —
            // the single-target path's show_spinner()==false branch prints
            // none either.
            c.clean(dry_run, reporter, opts)
        };
        match result {
            Ok(r) => {
                // A dry run's bytes are the deletion PLAN,
                // not freed bytes: they must never reach
                // the "Total freed" aggregation, or `auto --dry-run` /
                // `clean all --dry-run` would report the plan as done.
                if !dry_run {
                    summary.total_freed += r.bytes_freed;
                }
                for s in r.skipped.iter().filter(|s| !s.reason.is_planned()) {
                    summary
                        .skipped
                        .push((c.name().to_string(), skipped_detail(s)));
                }
                // Notes follow the status line's gate (PBI 90): the quiet
                // deep-suppress reporter gets no per-target note either, so
                // `clean all --deep-suppress` stays as quiet as the
                // single-target path's show_spinner()==false branch. The
                // gate is the one family helper (stage 3).
                if let Some(note) = gated_post_clean_note(
                    dry_run,
                    r.bytes_freed,
                    r.uses_trash,
                    trash_mode,
                    reporter.show_spinner(),
                    with_notes,
                ) {
                    println!("{note}");
                }
                write_history_entry_if_needed(
                    c.name(),
                    dry_run,
                    r.bytes_freed,
                    r.skipped.len(),
                    r.uses_trash,
                );
                // Stage-3 carry (see the doc): the single-target result is
                // parked in the summary LAST — the skipped/history/note
                // branches above consume `r`'s fields, and pushing before
                // them would move `r` out from under those reads.
                summary.results.push(r);
            }
            Err(e) => {
                // CleanCancelled is a run-level decision, not an error: it
                // gets its own channel so the caller reports a neutral
                // `cancelled by user` line instead of `Error cleaning ...`.
                // The classification is the one CancelClassified predicate
                // (cleaner.rs), not a local downcast; the name comes from
                // the loop variable `c` (CleanResult::cancelled() is
                // intentionally nameless, so CleanResult.name has nothing to
                // give); remaining targets keep running.
                if e.is_user_cancelled() {
                    summary.cancelled.push(c.name().to_string());
                } else {
                    // The error itself rides in the summary (R1: no
                    // `to_string()` flattening here) so the anyhow chain
                    // survives for stage 3's Err reconstruction.
                    summary.failures.push(BatchFailure {
                        name: c.name().to_string(),
                        error: e,
                    });
                }
            }
        }
    }
    summary
}

/// Display and behavior switches for one batch run, passed by name so an
/// `animated`/`with_notes` swap is a compile error instead of a
/// silent spinner regression invisible to non-TTY E2E (round 9 whywhy
/// §2.a: positional bools are the attack surface).
///
/// Stage 3 (PBI 2026-11-21-05) discharged the round-7 contract that used to
/// freeze [`run_batch`]'s argument list: the struct is now the ONE options
/// shape for every direct [`run_batch`] call site, alongside
/// [`report_single_target`]. `animated` stays an independent caller flag —
/// never derived from `show_spinner` (no-tick-while-prompting).
#[derive(Debug, Clone, Copy, Default)]
pub struct BatchOptions {
    pub dry_run: bool,
    pub animated: bool,
    pub with_notes: bool,
}

/// The one unattended-batch skeleton (PBI 2026-11-20-03): `select`'s run
/// list is dropped onto [`run_batch`] here, so the three unattended entry
/// points (`auto`, `clean all`, `--yes`) hand over their selection instead
/// of each hand-writing the registry-index mapping and a positional-bool
/// `run_batch` call — those bool meanings live at exactly one call site.
/// Skip rendering is NOT part of the skeleton: the wording and the stream
/// choice stay at the caller (PBI 74), rendered through [`render_skip_line`].
pub fn run_selected_batch(
    cleaners: &[Box<dyn crate::cleaner::Cleaner>],
    selection: &crate::unattended::UnattendedSelection,
    opts: &crate::cleaner::CleanOptions,
    reporter: &dyn crate::progress::ProgressReporter,
    opts_for_batch: BatchOptions,
) -> BatchSummary {
    // The panic contract "selection indices index into this same slice" is
    // doc-only otherwise: this keeps a mis-wired selection a loud debug
    // failure instead of an out-of-bounds panic deep in the loop.
    debug_assert!(
        selection
            .run
            .iter()
            .map(|&(i, _)| i)
            .chain(selection.skipped.iter().map(|&(i, _)| i))
            .all(|i| i < cleaners.len()),
        "selection indices must be select's output over this same cleaners slice"
    );
    let batch_cleaners: Vec<&dyn crate::cleaner::Cleaner> = selection
        .run
        .iter()
        .map(|&(i, _)| cleaners[i].as_ref())
        .collect();
    run_batch(&batch_cleaners, opts, reporter, opts_for_batch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cleaner::{CleanOptions, CleanResult, ScanResult, ScanStatus};
    use crate::progress::ProgressReporter;
    use anyhow::Result;
    use tempfile::TempDir;
    /// Points HOME at a temp dir so a real (non-dry) run's history row never
    /// reaches the developer's history file. Tuple fields drop in order: HOME
    /// is restored while TEST_LOCK is still held.
    fn isolated_home() -> (
        crate::test_helpers::EnvGuard,
        std::sync::MutexGuard<'static, ()>,
        TempDir,
    ) {
        let tmp = TempDir::new().unwrap();
        let lock = crate::context::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let guard = crate::test_helpers::EnvGuard::set("HOME", &tmp.path().to_string_lossy());
        (guard, lock, tmp)
    }
    /// Stub cleaner that always succeeds and frees a fixed byte count.
    struct OkCleaner(&'static str);

    impl crate::cleaner::Cleaner for OkCleaner {
        fn name(&self) -> &'static str {
            self.0
        }
        fn detect(&self) -> ScanResult {
            ScanResult::new(self.0, ScanStatus::Clean)
        }
        fn clean(
            &self,
            _dry_run: bool,
            _rep: &dyn ProgressReporter,
            _opts: &CleanOptions,
        ) -> Result<CleanResult> {
            Ok(CleanResult::freed(self.0, 100, false))
        }
    }

    /// Stub cleaner that always fails.
    struct FailingCleaner(&'static str);

    impl crate::cleaner::Cleaner for FailingCleaner {
        fn name(&self) -> &'static str {
            self.0
        }
        fn detect(&self) -> ScanResult {
            ScanResult::new(self.0, ScanStatus::Clean)
        }
        fn clean(
            &self,
            _dry_run: bool,
            _rep: &dyn ProgressReporter,
            _opts: &CleanOptions,
        ) -> Result<CleanResult> {
            Err(anyhow::anyhow!("boom"))
        }
    }

    /// Stub cleaner that always cancels: the `Err(CleanCancelled)` shape a
    /// user decline returns (the CleanCancelled source itself is not touched
    /// by this PBI — a hand-made Err drives the summary instead).
    struct CancelledCleaner(&'static str);

    impl crate::cleaner::Cleaner for CancelledCleaner {
        fn name(&self) -> &'static str {
            self.0
        }
        fn detect(&self) -> ScanResult {
            ScanResult::new(self.0, ScanStatus::Clean)
        }
        fn clean(
            &self,
            _dry_run: bool,
            _rep: &dyn ProgressReporter,
            _opts: &CleanOptions,
        ) -> Result<CleanResult> {
            Err(anyhow::Error::from(crate::cleaner::CleanCancelled))
        }
    }

    /// Stub cleaner that succeeds with one per-entry skip recorded
    /// (seam-classified skippable failure, PBI-43 shape).
    struct SkippingCleaner(&'static str);

    impl crate::cleaner::Cleaner for SkippingCleaner {
        fn name(&self) -> &'static str {
            self.0
        }
        fn detect(&self) -> ScanResult {
            ScanResult::new(self.0, ScanStatus::Clean)
        }
        fn clean(
            &self,
            _dry_run: bool,
            _rep: &dyn ProgressReporter,
            _opts: &CleanOptions,
        ) -> Result<CleanResult> {
            Ok(CleanResult {
                name: self.0,
                bytes_freed: 0,
                uses_trash: false,
                removal: crate::cleaner::Removal::Unknown,
                skipped: vec![crate::cleaner::SkippedEntry {
                    path: std::path::PathBuf::from("/tmp/locked-cache"),
                    reason: crate::cleaner::SkipCause::Delete(
                        crate::cleaner::DeleteError::TrashRefused("boom".to_string()),
                    ),
                }],
            })
        }
    }

    #[test]
    fn run_batch_carries_skipped_entries() {
        // A per-entry skippable failure must be carried by the summary so
        // every batch entry point can report it in the single-target
        // "N file(s) skipped" shape.
        let boxed: Vec<Box<dyn crate::cleaner::Cleaner>> = vec![
            Box::new(SkippingCleaner("skip-a")),
            Box::new(OkCleaner("ok-a")),
        ];
        let cleaners: Vec<&dyn crate::cleaner::Cleaner> =
            boxed.iter().map(|b| b.as_ref()).collect();
        let summary = run_batch(
            &cleaners,
            &CleanOptions::default(),
            &crate::progress::SuppressReporter,
            BatchOptions {
                dry_run: true, // never deletes and never writes history
                animated: false,
                with_notes: false,
            },
        );
        assert_eq!(
            summary.skipped.len(),
            1,
            "the one skipped entry must be carried by the summary"
        );
        assert_eq!(
            summary.skipped[0].0, "skip-a",
            "the skip must name the cleaner"
        );
        assert!(
            summary.skipped[0].1.contains("locked-cache"),
            "the skip must carry the path, got: {}",
            summary.skipped[0].1
        );
        assert!(
            summary.skipped[0].1.contains("trash failed"),
            "the skip must carry the reason, got: {}",
            summary.skipped[0].1
        );
    }

    #[test]
    fn run_batch_sums_only_successful_cleans_and_collects_failures() {
        let _home = isolated_home();
        let boxed: Vec<Box<dyn crate::cleaner::Cleaner>> = vec![
            Box::new(OkCleaner("ok-a")),
            Box::new(FailingCleaner("bad")),
            Box::new(OkCleaner("ok-b")),
        ];
        let cleaners: Vec<&dyn crate::cleaner::Cleaner> =
            boxed.iter().map(|b| b.as_ref()).collect();
        let summary = run_batch(
            &cleaners,
            &CleanOptions::default(),
            &crate::progress::SuppressReporter,
            BatchOptions {
                dry_run: false,
                animated: false,
                with_notes: false,
            },
        );
        assert_eq!(
            summary.total_freed, 200,
            "only the successful cleans sum into total_freed"
        );
        assert_eq!(summary.failures.len(), 1, "one failure for the one error");
        assert_eq!(summary.failures[0].name, "bad");
        assert!(
            summary.failures[0].error.to_string().contains("boom"),
            "the failure message must carry the error, got: {}",
            summary.failures[0].error
        );
    }

    #[test]
    fn run_batch_collects_cancelled_separately_from_failures() {
        let _home = isolated_home();
        // A mixed batch must keep cancel apart from failure: cancelled
        // target names go to `cancelled`, other errors go to `failures`,
        // and the two never mix (cancel is a run-level decision, not an
        // error — PBI 78).
        let boxed: Vec<Box<dyn crate::cleaner::Cleaner>> = vec![
            Box::new(CancelledCleaner("cancel-a")),
            Box::new(FailingCleaner("bad")),
            Box::new(OkCleaner("ok-a")),
            Box::new(CancelledCleaner("cancel-b")),
        ];
        let cleaners: Vec<&dyn crate::cleaner::Cleaner> =
            boxed.iter().map(|b| b.as_ref()).collect();
        let summary = run_batch(
            &cleaners,
            &CleanOptions::default(),
            &crate::progress::SuppressReporter,
            BatchOptions {
                dry_run: false,
                animated: false,
                with_notes: false,
            },
        );
        assert_eq!(
            summary.cancelled,
            vec!["cancel-a".to_string(), "cancel-b".to_string()],
            "cancelled target names must be collected, in loop order"
        );
        assert_eq!(
            summary.failures.len(),
            1,
            "only the real error is a failure"
        );
        assert_eq!(summary.failures[0].name, "bad");
        assert_eq!(
            summary.total_freed, 100,
            "the successful clean still sums into total_freed"
        );
    }

    #[test]
    fn run_batch_reports_cancelled_not_failed() {
        // A cancelled cleaner must never land in failures: the caller
        // reports `{name}: cancelled by user`, never `Error cleaning ...`.
        let boxed: Vec<Box<dyn crate::cleaner::Cleaner>> =
            vec![Box::new(CancelledCleaner("colima"))];
        let cleaners: Vec<&dyn crate::cleaner::Cleaner> =
            boxed.iter().map(|b| b.as_ref()).collect();
        let summary = run_batch(
            &cleaners,
            &CleanOptions::default(),
            &crate::progress::SuppressReporter,
            BatchOptions {
                dry_run: true,
                animated: false,
                with_notes: false,
            },
        );
        assert_eq!(summary.cancelled, vec!["colima".to_string()]);
        assert!(
            summary.failures.is_empty(),
            "a user cancel is not a failure, got: {:?}",
            summary.failures
        );
        assert_eq!(summary.total_freed, 0);
    }

    #[test]
    fn run_batch_cancel_via_the_status_line_path_continues_remaining_targets() {
        let _home = isolated_home();
        // The contradictory-2-lines path: the non-animated branch × a
        // spinner reporter funnels through with_spinner_result, whose
        // status line is the only status-token printer on this path. A
        // cancelled cleaner must land in `cancelled` with its name (never
        // `failures`) and the targets after it must keep running (PBI 78
        // channel; the status-token absence itself is pinned by the
        // progress.rs source pin
        // with_spinner_helpers_stay_silent_on_a_user_cancel).
        let boxed: Vec<Box<dyn crate::cleaner::Cleaner>> = vec![
            Box::new(CancelledCleaner("colima")),
            Box::new(OkCleaner("after-cancel")),
        ];
        let cleaners: Vec<&dyn crate::cleaner::Cleaner> =
            boxed.iter().map(|b| b.as_ref()).collect();
        let summary = run_batch(
            &cleaners,
            &CleanOptions::default(),
            &crate::progress::SuppressReporter, // show_spinner() == true
            BatchOptions {
                dry_run: false,
                animated: false, // the with_spinner_result branch
                with_notes: false,
            },
        );
        assert_eq!(
            summary.cancelled,
            vec!["colima".to_string()],
            "the cancel must be carried with the cleaner name"
        );
        assert!(
            summary.failures.is_empty(),
            "a user cancel is not a failure, got: {:?}",
            summary.failures
        );
        assert_eq!(
            summary.total_freed, 100,
            "the targets after the cancel must keep running"
        );
    }

    #[test]
    fn run_batch_cancel_via_the_animated_path_continues_remaining_targets() {
        let _home = isolated_home();
        // The animated-path symmetric pin: animated=true takes the animated
        // branch (with_spinner_result_progress) no matter the reporter kind,
        // and the cancel contract must match the non-animated branch exactly
        // — the cancelled target lands in `cancelled` with its name, never
        // in `failures`, and the targets after it keep running (PBI 78
        // channel). indicatif exposes no output-capture seam on this path,
        // so the status-token absence itself is pinned behaviorally at the
        // emit_result_status seam in progress.rs and structurally by the
        // progress.rs source pin
        // (with_spinner_helpers_stay_silent_on_a_user_cancel).
        let boxed: Vec<Box<dyn crate::cleaner::Cleaner>> = vec![
            Box::new(CancelledCleaner("colima")),
            Box::new(OkCleaner("after-cancel")),
        ];
        let cleaners: Vec<&dyn crate::cleaner::Cleaner> =
            boxed.iter().map(|b| b.as_ref()).collect();
        let summary = run_batch(
            &cleaners,
            &CleanOptions::default(),
            &crate::progress::SuppressReporter, // spinner reporter (show_spinner() == true)
            BatchOptions {
                dry_run: false,
                animated: true, // the with_spinner_result_progress branch
                with_notes: false,
            },
        );
        assert_eq!(
            summary.cancelled,
            vec!["colima".to_string()],
            "the animated path must carry the cancel with the cleaner name"
        );
        assert!(
            summary.failures.is_empty(),
            "a user cancel is not a failure on the animated path either, got: {:?}",
            summary.failures
        );
        assert_eq!(
            summary.total_freed, 100,
            "the targets after the cancel must keep running on the animated path"
        );
    }

    #[test]
    fn run_batch_animated_path_accumulates_like_the_plain_path() {
        let _home = isolated_home();
        let boxed: Vec<Box<dyn crate::cleaner::Cleaner>> = vec![
            Box::new(OkCleaner("anim")),
            Box::new(FailingCleaner("bad-anim")),
        ];
        let cleaners: Vec<&dyn crate::cleaner::Cleaner> =
            boxed.iter().map(|b| b.as_ref()).collect();
        let summary = run_batch(
            &cleaners,
            &CleanOptions::default(),
            &crate::progress::SuppressReporter,
            BatchOptions {
                dry_run: false,
                animated: true, // with_spinner_result_progress
                with_notes: false,
            },
        );
        assert_eq!(summary.total_freed, 100);
        assert_eq!(summary.failures.len(), 1);
        assert_eq!(summary.failures[0].name, "bad-anim");
    }

    #[test]
    fn run_batch_status_line_is_owned_by_the_reporter_kind() {
        // The non-animated branch prints its [OK]/[FAILED] status line only
        // when reporter.show_spinner(): a quiet reporter (deep-suppress)
        // gets none, matching the single-target path's show_spinner()==
        // false branch (PBI 78). The animated branch must stay first and
        // stay keyed on the caller's animated flag — animated is never
        // derived from show_spinner (no-tick-while-prompting: a cleaner on
        // the non-animated path may still prompt, so a derived steady tick
        // would redraw the line under the prompt). indicatif exposes no
        // output-capture seam here, so this pins the source (the same style
        // as the progress.rs steady-tick pins).
        let src = include_str!("batch_run.rs");
        let start = src
            .find("let result = if animated {")
            .expect("run_batch's branch dispatch must be present");
        let end = src[start..]
            .find("match result {")
            .map(|i| start + i)
            .unwrap_or(src.len());
        let body = &src[start..end];
        assert!(
            body.starts_with("let result = if animated {"),
            "the animated branch must stay first and keyed on the caller's animated flag"
        );
        assert!(
            body.contains("} else if reporter.show_spinner() {"),
            "the non-animated branch must gate the status line on reporter.show_spinner() (deep-suppress gets no [OK] line)"
        );
        assert!(
            !body.contains("animated = "),
            "animated must never be derived from another flag (no-tick-while-prompting)"
        );
    }

    #[test]
    fn run_batch_writes_history_only_when_not_dry_run() {
        // HOME pointed at a tempdir makes write_history_entry observable:
        // the history file lands under $HOME/.local/share/sasurahime. The
        // swap is serialized under TEST_LOCK because the HOME variable is
        // process-global: a concurrent history probe (the zero-byte test
        // below) writes under the swapped HOME, so a racing swap sends its
        // rows into the wrong directory.
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let _lock = crate::context::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        // Declared after the lock so the guard restores HOME while the lock
        // is still held, then the lock is released.
        let _guard = crate::test_helpers::EnvGuard::set("HOME", &home.to_string_lossy());
        let history_path = home.join(".local/share/sasurahime/history.json");

        let boxed: Vec<Box<dyn crate::cleaner::Cleaner>> = vec![Box::new(OkCleaner("hist-a"))];
        let cleaners: Vec<&dyn crate::cleaner::Cleaner> =
            boxed.iter().map(|b| b.as_ref()).collect();

        // Dry run: nothing deleted, nothing recorded.
        let _ = run_batch(
            &cleaners,
            &CleanOptions::default(),
            &crate::progress::SuppressReporter,
            BatchOptions {
                dry_run: true,
                animated: false,
                with_notes: false,
            },
        );
        assert!(!history_path.exists(), "dry run must not write history");

        // Real run: one history entry for the one successful cleaner.
        let _ = run_batch(
            &cleaners,
            &CleanOptions::default(),
            &crate::progress::SuppressReporter,
            BatchOptions {
                dry_run: false,
                animated: false,
                with_notes: false,
            },
        );
        let entries = crate::history::load_history(&history_path);
        assert_eq!(entries.len(), 1, "one entry for the one success");
        assert_eq!(entries[0].cleaner, "hist-a");
        assert_eq!(entries[0].freed_bytes, 100);
        assert!(!entries[0].moved_to_trash);
    }

    #[test]
    fn run_selected_batch_runs_only_the_selections_run_list() {
        let _home = isolated_home();
        // The skeleton maps select's registry indices onto run_batch's
        // slice in registry order — a mis-mapped index would clean the
        // wrong target or run a skipped one.
        let boxed: Vec<Box<dyn crate::cleaner::Cleaner>> = vec![
            Box::new(OkCleaner("sel-a")),
            Box::new(FailingCleaner("sel-b")),
            Box::new(OkCleaner("sel-c")),
        ];
        let selection = crate::unattended::UnattendedSelection {
            run: vec![(0, 0), (2, 0)],
            skipped: vec![(
                1,
                crate::unattended::SkipReason::NeedsOptIn(crate::cleaner::Risk::Moderate),
            )],
        };
        let summary = run_selected_batch(
            &boxed,
            &selection,
            &CleanOptions::default(),
            &crate::progress::SuppressReporter,
            BatchOptions {
                dry_run: false,
                animated: false,
                with_notes: false,
            },
        );
        assert_eq!(
            summary.total_freed, 200,
            "only the run list's targets run, in registry order"
        );
        assert!(
            summary.failures.is_empty(),
            "the skipped index must never run, got: {:?}",
            summary.failures
        );
    }

    #[test]
    fn run_batch_never_aggregates_dry_run_plan_bytes_into_total_freed() {
        let _home = isolated_home();
        // A dry run's CleanResult carries the plan's
        // bytes, and `auto --dry-run` / `clean all --dry-run` close with a
        // "Total freed" line — the plan must not be aggregated into it as if
        // it had been freed.
        let boxed: Vec<Box<dyn crate::cleaner::Cleaner>> = vec![Box::new(OkCleaner("plan-a"))];
        let cleaners: Vec<&dyn crate::cleaner::Cleaner> =
            boxed.iter().map(|b| b.as_ref()).collect();

        let dry = run_batch(
            &cleaners,
            &CleanOptions::default(),
            &crate::progress::SuppressReporter,
            BatchOptions {
                dry_run: true,
                animated: false,
                with_notes: false,
            },
        );
        assert_eq!(
            dry.total_freed, 0,
            "the plan bytes must not land in Total freed"
        );

        let real = run_batch(
            &cleaners,
            &CleanOptions::default(),
            &crate::progress::SuppressReporter,
            BatchOptions {
                dry_run: false,
                animated: false,
                with_notes: false,
            },
        );
        assert_eq!(real.total_freed, 100, "a real run aggregates as before");
    }
}
