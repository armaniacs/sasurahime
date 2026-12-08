//! Batch reporting: the single skip-line renderer, the single-target
//! report engine and the display-family helpers they share.
use std::io::Write;
use crate::batch_history::write_history_entry_if_needed;
use crate::batch_run::{BatchFailure, BatchSummary};
use crate::cleaner::CancelClassified;

/// The per-variant advice wordings one unattended flow owns (PBI 74: the
/// wording stays at the call site). `None` renders the bare risk-only shape
/// (`--yes`'s E2E-pinned generic line); `Some` renders
/// "{name} ({risk}): {advice}".
pub struct SkipAdvice {
    pub never_unattended: Option<&'static str>,
    pub needs_opt_in: Option<&'static str>,
    pub needs_explicit_selection: Option<&'static str>,
}

/// The ONE renderer for unattended skip lines (PBI 2026-11-20-03): the
/// single exhaustive match over `SkipReason`. A new variant breaks the
/// build here — one error covering all three unattended paths — instead of
/// silently flowing into `--yes`'s generic risk-only line (round 9 whywhy
/// §2.a), and the per-flow [`SkipAdvice`] table forces the wording decision
/// at every call site. The stream write stays at the caller (PBI 74): this
/// fn returns the line and prints nothing.
pub fn render_skip_line(
    name: &str,
    reason: crate::unattended::SkipReason,
    advice: &SkipAdvice,
) -> String {
    match reason {
        crate::unattended::SkipReason::NeverUnattended(risk) => {
            render_advised_line(name, risk.label(), advice.never_unattended)
        }
        crate::unattended::SkipReason::NeedsOptIn(risk) => {
            render_advised_line(name, risk.label(), advice.needs_opt_in)
        }
        crate::unattended::SkipReason::NeedsExplicitSelection(risk) => {
            render_advised_line(name, risk.label(), advice.needs_explicit_selection)
        }
    }
}

fn render_advised_line(name: &str, risk_label: &str, advice: Option<&str>) -> String {
    match advice {
        Some(advice) => format!("{name} ({risk_label}): {advice}"),
        None => format!("{name} ({risk_label})"),
    }
}

/// Minimal audit trail / restore guidance printed after a clean, so the
/// record exists even without `--verbose`. `None` when nothing was freed.
/// `uses_trash` is the cleaner's own report: a cleaner that deletes outside
/// the Trash (tmutil, rustup, ...) must not claim its bytes can be restored.
pub fn post_clean_note(bytes_freed: u64, uses_trash: bool, trash_mode: bool) -> Option<String> {
    if bytes_freed == 0 {
        return None;
    }
    if trash_mode {
        if uses_trash {
            Some("Restore from Finder (Trash) or run `open ~/.Trash`.".to_string())
        } else {
            None
        }
    } else {
        Some("Permanently deleted: no Trash copy was kept.".to_string())
    }
}

/// The per-entry skip detail rendering, `{path}: {reason}` — the one shape
/// both engines speak (stage 3): the batch loop stores it named beside the
/// cleaner, the single engine renders it nameless. Extracted so the two
/// conversion sites cannot drift. Both sites leave [`SkipCause::Planned`]
/// entries out: the report's skip block words them as errors, and a dry run's
/// own `[dry-run]` / `would skip` lines already name them.
///
/// [`SkipCause::Planned`]: crate::cleaner::SkipCause::Planned
pub(crate) fn skipped_detail(s: &crate::cleaner::SkippedEntry) -> String {
    format!("{}: {}", s.path.display(), s.reason)
}

/// The note line's one gate (family 3 owner, stage 3): the note rides the
/// status line's reporter gate on both engines — `show_spinner` — AND the
/// batch caller's `with_notes` (the single engine always wants notes, so
/// [`report_single_target`] passes `true`). `--deep-suppress` (a quiet
/// reporter) hides; default and `--suppress` show. A dry run hides too:
/// nothing was deleted, so "Permanently deleted" / "Restore from Finder"
/// would be a lie — the dry-run bytes are a plan, and the cleaners' own
/// `[dry-run]` lines are the only output the plan earns.
pub(crate) fn gated_post_clean_note(
    dry_run: bool,
    bytes_freed: u64,
    uses_trash: bool,
    trash_mode: bool,
    show_spinner: bool,
    with_notes: bool,
) -> Option<String> {
    if !dry_run && show_spinner && with_notes {
        post_clean_note(bytes_freed, uses_trash, trash_mode)
    } else {
        None
    }
}

/// Message shown after a clean. `uses_trash` is the cleaner's own report: a
/// cleaner that deletes outside the Trash (tmutil, rustup, ...) must not
/// claim its bytes can be restored.
///
/// # freed 意味論の契約(PBI 97)
///
/// "Freed" の意味は対象によって異なる。来歴の検証はこの表で 1 hop に落ちる:
///
/// | 種 | 意味 | anchor |
/// |---|---|---|
/// | (a) ledger 総和 | caller 提供の per-item size(計測は待ち窓の後、対話 select 経路)の和、成功分だけ | src/trash.rs:298-300 + :338 |
/// | (b) 差分 | 外部ツール実行前後の dir_size 差 | src/cleaners/generic.rs:640 / src/cleaners/uv.rs:158 |
/// | (c) 実行前全量 | CLI 実行成功時に実行前のディレクトリ全量を freed として報告 | src/cli_fallback.rs:165 + :182 |
/// | (d) 検証済み上限 | plugin の claimed freed を削除後の残り実測サイズで上限切り | src/cleaners/plugin.rs:431-438 |
/// | 解釈 | Trash 軸の分離表示(Logical/Physical) | src/batch_report.rs(本 doc) |
pub fn freed_message(bytes_freed: u64, uses_trash: bool, trash_mode: bool) -> String {
    if trash_mode && uses_trash && bytes_freed > 0 {
        // Two axes: the logical size is gone from the caches, but the bytes
        // still sit in the Trash until it is emptied.
        format!(
            "Logical freed: {} / Physical freed: 0 B (in Trash)",
            crate::format::format_bytes(bytes_freed)
        )
    } else {
        format!("Freed: {}", crate::format::format_bytes(bytes_freed))
    }
}

/// The gates one single-target report consults (the family table's Gate
/// column, restricted to what a report can see). Named fields on purpose
/// (round 9 whywhy §2.a): a bool swap is a compile error instead of a
/// silent gate regression invisible to non-TTY E2E.
#[derive(Debug, Clone, Copy)]
pub struct SingleTargetReport {
    /// The reporter-kind gate (`reporter.show_spinner()`): owns the status
    /// token, the freed line and the note line on the single engine. A
    /// quiet reporter (deep-suppress) suppresses all three — the same
    /// quietness the batch's non-animated branch grants.
    pub show_spinner: bool,
    /// Passed through to the one history guard (dry runs record nothing)
    /// and to the freed-line / note-line gates: a dry run prints neither,
    /// because the result's bytes are the deletion plan, not a deletion.
    /// The `[OK]` status token is not dry-run-gated.
    pub dry_run: bool,
    /// The run's resolved TrashMode as `trash_mode == TrashMode::Trash`:
    /// picks the note wording (restore guidance vs permanent audit) and the
    /// freed-message axis (Logical/Physical vs a single Freed line).
    pub trash_mode: bool,
}

impl BatchSummary {
    /// The single engine's outcome expressed as the same carry the batch
    /// loop produces (stage 3's data-path unification): one entry, in the
    /// loop's vocabulary, with the caller's label — the batch loop's
    /// `c.name()` counterpart — naming every collection. The labels here
    /// are the caller's, never `CleanResult::name` (a non-invariant; see
    /// `run_batch`'s doc): [`report_single_target`] consumes the carry.
    pub fn from_single_outcome(
        label: &str,
        outcome: anyhow::Result<crate::cleaner::CleanResult>,
    ) -> BatchSummary {
        match outcome {
            Ok(r) => BatchSummary {
                total_freed: r.bytes_freed,
                failures: Vec::new(),
                cancelled: Vec::new(),
                skipped: r
                    .skipped
                    .iter()
                    .filter(|s| !s.reason.is_planned())
                    .map(|s| (label.to_string(), skipped_detail(s)))
                    .collect(),
                results: vec![r],
            },
            Err(e) if e.is_user_cancelled() => BatchSummary {
                total_freed: 0,
                failures: Vec::new(),
                cancelled: vec![label.to_string()],
                skipped: Vec::new(),
                results: Vec::new(),
            },
            Err(e) => BatchSummary {
                total_freed: 0,
                failures: vec![BatchFailure {
                    name: label.to_string(),
                    error: e,
                }],
                cancelled: Vec::new(),
                skipped: Vec::new(),
                results: Vec::new(),
            },
        }
    }
}

/// The ONE single-target report engine (stage 3, PBI 2026-11-21-05): it
/// consumes the same stage-3 carry the batch loop produces — one target's
/// `results` / `failures` / `skipped` / `cancelled` (via
/// [`BatchSummary::from_single_outcome`]) — and rebuilds the single-target
/// contract from it:
///
/// - a user cancel is a silent `Ok(CleanResult::cancelled())`: no status
///   token, no families, no history row (`CleanCancelled`'s token-free
///   contract; the classification is the one `CancelClassified` predicate);
/// - a failure rebuilds the single-target `Err` (the anyhow chain rides
///   intact in [`BatchFailure`]), printing the `[FAILED]` token only when
///   the reporter shows a spinner — a quiet (deep-suppress) reporter
///   suppresses it, and the error still reaches the caller;
/// - a success renders the display families — the `[OK]` token, the freed
///   line, the note line (gated), the nameless skip lines — writes the one
///   history row through the shared guard, and returns the `CleanResult`
///   intact so a "succeeded but `exit_code() == 1`" result survives to
///   `run_and_exit`.
///
/// Stage-3 trap: every label here comes from the `label` parameter — the
/// same label the batch loop takes from `c.name()` — never from
/// `CleanResult::name` (a pub field whose equality with the loop's cleaner
/// name is NOT pinned by any test; see `run_batch`'s doc). The source pin
/// `report_single_target_never_reads_the_result_name` keeps it that way.
///
/// The writers are seams (the `report_batch_failures` precedent): the
/// single flow passes stdout/stderr, the unit pins pass buffers. The
/// stream-to-family assignment matches the historical single-target path
/// byte for byte: tokens and skip lines on stderr, freed and note on
/// stdout.
pub fn report_single_target(
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    label: &str,
    summary: BatchSummary,
    gates: SingleTargetReport,
) -> anyhow::Result<crate::cleaner::CleanResult> {
    let msg = format!("Cleaning {label}...");
    let BatchSummary {
        total_freed: _,
        failures,
        cancelled,
        skipped,
        results,
    } = summary;
    if !cancelled.is_empty() {
        // A cancel is a run-level decision, not an error: the single
        // contract is the nameless silent Ok (no token, no families, no
        // history row) — the cancelled label is already in the carry.
        return Ok(crate::cleaner::CleanResult::cancelled());
    }
    if let Some(f) = failures.into_iter().next() {
        if gates.show_spinner {
            writeln!(stderr, "{msg} [FAILED]")?;
        }
        return Err(f.error);
    }
    let Some(r) = results.into_iter().next() else {
        // Unreachable by construction: from_single_outcome always fills
        // exactly one of the three channels. A loud failure beats a silent
        // no-op report if the wiring ever changes.
        anyhow::bail!("report_single_target: empty carry (no result, failure, or cancel)");
    };
    if gates.show_spinner {
        writeln!(stderr, "{msg} [OK]")?;
        // The freed line is a real-run family: in a dry run the result's
        // bytes are the deletion PLAN, and printing
        // them as "Freed:" would claim a deletion that never happened.
        // The cleaners' own [dry-run] lines own the plan display.
        if !gates.dry_run {
            writeln!(
                stdout,
                "{}",
                freed_message(r.bytes_freed, r.uses_trash, gates.trash_mode)
            )?;
        }
    }
    if let Some(note) = gated_post_clean_note(
        gates.dry_run,
        r.bytes_freed,
        r.uses_trash,
        gates.trash_mode,
        gates.show_spinner,
        true,
    ) {
        writeln!(stdout, "{note}")?;
    }
    if !skipped.is_empty() {
        writeln!(
            stderr,
            "{} file(s) skipped due to errors (permission/lock):",
            skipped.len()
        )?;
        for (_name, detail) in &skipped {
            // The single-target shape is nameless: the selection context
            // already named the target (the batch's named shape lives in
            // report_batch_failures).
            writeln!(stderr, "  - {detail}")?;
        }
    }
    write_history_entry_if_needed(
        label,
        gates.dry_run,
        r.bytes_freed,
        r.skipped.len(),
        r.uses_trash,
    );
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::batch_run::BatchSummary;
    use crate::cleaner::{CleanResult, Risk};
    use crate::unattended::SkipReason;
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

    #[test]
    fn post_clean_note_shows_restore_guidance_for_trash_runs() {
        let note = post_clean_note(2048, true, true).expect("restore note");
        assert!(
            note.contains("Finder") && note.contains("~/.Trash"),
            "restore guidance must mention Finder and ~/.Trash, got: {note}"
        );
        // A cleaner that never moves to Trash prints nothing in trash mode.
        assert_eq!(post_clean_note(2048, false, true), None);
    }

    #[test]
    fn post_clean_note_keeps_a_permanent_audit_trail() {
        let note = post_clean_note(2048, true, false).expect("audit note");
        assert!(
            note.contains("Permanently deleted"),
            "permanent runs must keep a minimal audit trail, got: {note}"
        );
        assert_eq!(
            post_clean_note(2048, false, false).expect("audit note"),
            "Permanently deleted: no Trash copy was kept."
        );
    }

    #[test]
    fn post_clean_note_is_silent_when_nothing_was_freed() {
        assert_eq!(post_clean_note(0, true, true), None);
        assert_eq!(post_clean_note(0, false, false), None);
    }

    #[test]
    fn render_skip_line_pins_the_line_structure_for_every_variant() {
        // The renderer owns the "{name} ({risk}): {advice}" structure and
        // the risk label of each variant; the wording itself is the
        // caller's advice argument (PBI 74). The None-advice mode is
        // --yes's E2E-pinned generic shape.
        let advised = SkipAdvice {
            never_unattended: Some("never runs unattended"),
            needs_opt_in: Some("needs --include-manual"),
            needs_explicit_selection: Some("needs an explicit selection"),
        };
        assert_eq!(
            render_skip_line(
                "hints",
                SkipReason::NeverUnattended(Risk::Moderate),
                &advised
            ),
            "hints (Moderate): never runs unattended"
        );
        assert_eq!(
            render_skip_line("spm", SkipReason::NeedsOptIn(Risk::Moderate), &advised),
            "spm (Moderate): needs --include-manual"
        );
        assert_eq!(
            render_skip_line(
                "docker",
                SkipReason::NeedsExplicitSelection(Risk::Risky),
                &advised
            ),
            "docker (Risky): needs an explicit selection"
        );
        let bare = SkipAdvice {
            never_unattended: None,
            needs_opt_in: None,
            needs_explicit_selection: None,
        };
        assert_eq!(
            render_skip_line(
                "cargo",
                SkipReason::NeedsExplicitSelection(Risk::Moderate),
                &bare
            ),
            "cargo (Moderate)"
        );
    }

    #[test]
    fn the_skip_reason_match_lives_only_in_the_shared_renderer() {
        // Source pin (PBI 2026-11-20-03 BDD2; tests/AGENTS.md last-resort
        // rule): the guarded structure — a new SkipReason variant must
        // surface as ONE build error at the renderer's match instead of
        // silently flowing into --yes's generic risk-only line — has no
        // behavioural surface while the E2E pins only see the three current
        // variants (round 9 whywhy §2.a). The variant literals are
        // assembled so this pin never matches its own source.
        let variant = |name: &str| format!("SkipReason::{name}(");
        let arms = [
            variant("NeverUnattended"),
            variant("NeedsOptIn"),
            variant("NeedsExplicitSelection"),
        ];

        // The renderer owns the one exhaustive match: every arm appears
        // exactly once in batch.rs's production code and no wildcard arm
        // can swallow a new variant.
        let batch_prod = include_str!("batch_report.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        let start = batch_prod
            .find("pub fn render_skip_line(")
            .expect("the shared skip renderer must stay defined");
        let end = batch_prod[start..]
            .find("fn render_advised_line(")
            .expect("the renderer's line helper must stay beside the match");
        let body = &batch_prod[start..start + end];
        assert!(
            body.contains("match reason {"),
            "the renderer must still match on the skip reason"
        );
        for arm in &arms {
            assert_eq!(
                body.matches(arm).count(),
                1,
                "the SkipReason match must stay in the one renderer, got {arm} outside it"
            );
        }
        assert!(
            !body.contains("_ =>"),
            "a wildcard arm would silently swallow a new SkipReason variant"
        );
        let rest = &batch_prod[start + end..];
        for arm in &arms {
            assert!(
                !rest.contains(arm),
                "a second SkipReason match appeared in batch.rs: {arm}"
            );
        }

        // The unattended flows must not hand-write reason rendering: no
        // variant references and no direct risk-label line in main.rs or
        // interactive.rs.
        for (file, src) in [
            ("main.rs", include_str!("main.rs")),
            ("interactive.rs", include_str!("interactive.rs")),
        ] {
            for arm in &arms {
                assert!(
                    !src.contains(arm),
                    "{file} must render skips through the shared renderer, found {arm}"
                );
            }
            assert!(
                !src.contains(".risk().label()"),
                "{file} must not hand-write the generic risk-only line"
            );
        }
    }

    // ── Stage 3: report_single_target's truth table (PBI 2026-11-21-05) ────

    /// A successful CleanResult like the single flow's: bytes freed, trash
    /// reported by the cleaner, no skips.
    fn single_ok_result() -> CleanResult {
        CleanResult::freed("unused-name", 100, true)
    }

    fn spinner_gates() -> SingleTargetReport {
        SingleTargetReport {
            show_spinner: true,
            // A real run: the freed line and note render. The dry-run row
            // has its own helper (the plan bytes must print neither).
            dry_run: false,
            trash_mode: true,
        }
    }

    fn dry_run_gates() -> SingleTargetReport {
        SingleTargetReport {
            dry_run: true,
            ..spinner_gates()
        }
    }

    fn quiet_gates() -> SingleTargetReport {
        SingleTargetReport {
            show_spinner: false,
            ..spinner_gates()
        }
    }

    /// Runs report_single_target over in-memory buffers and returns
    /// (stdout, stderr, outcome).
    fn report(
        label: &str,
        summary: BatchSummary,
        gates: SingleTargetReport,
    ) -> (String, String, anyhow::Result<CleanResult>) {
        let mut out: Vec<u8> = Vec::new();
        let mut err: Vec<u8> = Vec::new();
        let result = report_single_target(&mut out, &mut err, label, summary, gates);
        (
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
            result,
        )
    }

    #[test]
    fn report_single_target_renders_the_ok_families_under_the_spinner_gate() {
        let _home = isolated_home();
        // Truth table, row: success × show_spinner. The [OK] token (stderr)
        // precedes the freed line and the restore note (stdout); the carry's
        // result survives intact so run_and_exit can still consult
        // exit_code().
        let (out, err, result) = report(
            "trash-target",
            BatchSummary::from_single_outcome("trash-target", Ok(single_ok_result())),
            spinner_gates(),
        );
        let r = result.expect("the success must survive");
        assert_eq!(r.bytes_freed, 100);
        assert_eq!(r.exit_code(), 0, "a plain success keeps exit code 0");
        assert_eq!(
            err, "Cleaning trash-target... [OK]\n",
            "the [OK] token is the only stderr line"
        );
        assert!(
            out.contains("Logical freed: 100 B / Physical freed: 0 B (in Trash)"),
            "the trash-mode freed axis renders, got: {out}"
        );
        assert!(
            out.contains("Restore from Finder (Trash) or run `open ~/.Trash`."),
            "the restore note rides the spinner gate, got: {out}"
        );
        assert!(
            out.starts_with("Logical freed") && out.ends_with("`open ~/.Trash`.\n"),
            "freed line first, note second, got: {out}"
        );
    }

    #[test]
    fn report_single_target_suppresses_token_freed_and_note_for_a_quiet_reporter() {
        let _home = isolated_home();
        // Truth table, row: success × quiet reporter (deep-suppress). No
        // token, no freed line, no note — and the skip lines still render
        // (the single engine's skip family is not reporter-gated).
        let mut r = single_ok_result();
        r.skipped = vec![crate::cleaner::SkippedEntry {
            path: std::path::PathBuf::from("/tmp/locked"),
            reason: crate::cleaner::SkipCause::Reason("locked".to_string()),
        }];
        let (out, err, result) = report(
            "quiet-target",
            BatchSummary::from_single_outcome("quiet-target", Ok(r)),
            quiet_gates(),
        );
        let _ = result.expect("the success must survive");
        assert_eq!(
            err, "1 file(s) skipped due to errors (permission/lock):\n  - /tmp/locked: locked\n",
            "skip lines only"
        );
        assert_eq!(out, "", "no freed line, no note under deep-suppress");
        assert!(
            !err.contains("[OK]"),
            "no status token for a quiet reporter"
        );
    }

    #[test]
    fn report_single_target_suppresses_the_freed_line_and_note_in_dry_run() {
        // A dry run's result carries the deletion PLAN's
        // bytes, so the report engine must not print them as "Freed:" nor
        // attach a deletion note ("Permanently deleted" / "Restore from
        // Finder") — the cleaners' own [dry-run] lines own the plan display.
        // The [OK] status token is not a deletion claim and still prints.
        let (out, err, result) = report(
            "plan-target",
            BatchSummary::from_single_outcome(
                "plan-target",
                Ok(CleanResult::freed("unused-name", 512, true)),
            ),
            dry_run_gates(),
        );
        let r = result.expect("the success must survive");
        assert_eq!(r.bytes_freed, 512, "the plan bytes survive to the caller");
        assert_eq!(err, "Cleaning plan-target... [OK]\n", "the token prints");
        assert_eq!(out, "", "no freed line, no note in a dry run, got: {out}");
    }

    #[test]
    fn gated_post_clean_note_stays_a_real_run_family() {
        // The dry_run arm of the family-3 gate, pinned at the helper: a dry
        // run hides even with both reporter gates open; a real run keeps the
        // original truth table.
        assert_eq!(
            gated_post_clean_note(true, 512, true, true, true, true),
            None,
            "a dry run never prints a deletion note"
        );
        assert!(
            gated_post_clean_note(false, 512, true, true, true, true).is_some(),
            "a real run with both gates open shows the note"
        );
        assert_eq!(
            gated_post_clean_note(false, 512, true, true, false, true),
            None,
            "the quiet reporter still hides"
        );
    }

    #[test]
    fn report_single_target_renders_the_nameless_skip_lines() {
        // Truth table, row: all-skipped success × show_spinner. The skip
        // family is the single-target shape: "N file(s) skipped" plus
        // nameless `  - path: reason` lines on stderr — the batch's named
        // shape lives in report_batch_failures. A zero-byte result with
        // skips carries exit_code() == 1: the report engine must return the
        // CleanResult intact so run_and_exit can still consult it.
        let mut r = CleanResult::freed("unused-name", 0, false);
        r.skipped = vec![crate::cleaner::SkippedEntry {
            path: std::path::PathBuf::from("/tmp/locked-cache"),
            reason: crate::cleaner::SkipCause::Delete(crate::cleaner::DeleteError::TrashRefused(
                "denied".to_string(),
            )),
        }];
        let (out, err, result) = report(
            "skip-target",
            BatchSummary::from_single_outcome("skip-target", Ok(r)),
            spinner_gates(),
        );
        let r = result.expect("the success must survive");
        assert_eq!(
            r.exit_code(),
            1,
            "a succeeded-but-all-skipped result carries exit_code() == 1 to run_and_exit"
        );
        assert!(err.contains("[OK]"), "the token still prints, got: {err}");
        assert!(
            err.contains("1 file(s) skipped due to errors (permission/lock):"),
            "got: {err}"
        );
        assert!(
            err.contains("  - /tmp/locked-cache: trash failed: denied"),
            "the nameless detail carries path and reason, got: {err}"
        );
        assert!(
            !err.contains("skip-target:"),
            "the single skip line never names the cleaner, got: {err}"
        );
        assert_eq!(
            out, "Freed: 0 B\n",
            "zero freed with skips: the freed line renders, no note (bytes == 0)"
        );
    }

    #[test]
    fn report_single_target_is_silent_on_a_user_cancel() {
        // Truth table, rows: cancel × {spinner, quiet}. CleanCancelled's
        // token-free contract: no status token, no families, no history —
        // the single-target Ok(cancelled()) shape.
        for gates in [spinner_gates(), quiet_gates()] {
            let (out, err, result) = report(
                "cancel-target",
                BatchSummary::from_single_outcome(
                    "cancel-target",
                    Err(anyhow::Error::from(crate::cleaner::CleanCancelled)),
                ),
                gates,
            );
            let r = result.expect("a cancel is Ok(cancelled)");
            assert_eq!(r.bytes_freed, 0);
            assert!(r.skipped.is_empty());
            assert_eq!(out, "", "no freed line, no note");
            assert_eq!(err, "", "no [FAILED], no [OK] — the token-free contract");
        }
    }

    #[test]
    fn report_single_target_rebuilds_the_err_contract_with_the_failed_token() {
        // Truth table, row: failure × show_spinner. The carry's BatchFailure
        // error is rebuilt as the single-target Err (chain intact), and the
        // [FAILED] token rides the spinner gate.
        let (out, err, result) = report(
            "fail-target",
            BatchSummary::from_single_outcome("fail-target", Err(anyhow::anyhow!("boom"))),
            spinner_gates(),
        );
        let e = result.expect_err("the failure must rebuild the Err");
        assert!(
            e.to_string().contains("boom"),
            "the Err must carry the carried error, got: {e}"
        );
        assert_eq!(err, "Cleaning fail-target... [FAILED]\n");
        assert_eq!(out, "", "no freed line after a failure");
    }

    #[test]
    fn report_single_target_suppresses_the_failed_token_for_a_quiet_reporter() {
        // Truth table, row: failure × quiet reporter (deep-suppress). The
        // [FAILED] token is suppressed — the E2E counterpart lives in
        // tests/plugin.rs
        // (failing_plugin_clean_suppresses_the_failed_token_under_deep_suppress)
        // — but the Err itself still reaches the caller, so the run still
        // fails.
        let (out, err, result) = report(
            "quiet-fail",
            BatchSummary::from_single_outcome("quiet-fail", Err(anyhow::anyhow!("boom"))),
            quiet_gates(),
        );
        let e = result.expect_err("the Err contract survives the quiet gate");
        assert!(e.to_string().contains("boom"));
        assert_eq!(err, "", "no [FAILED] token under deep-suppress");
        assert_eq!(out, "");
    }

    #[test]
    fn report_single_target_writes_history_once_for_a_real_run() {
        // The history contract on the single engine (stage 3): one row per
        // successful target, recorded only for real runs that freed
        // something, labeled with the caller's label — the same 1-guard the
        // batch loop uses. HOME swap serialized under TEST_LOCK, mirroring
        // run_batch_writes_history_only_when_not_dry_run.
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let _lock = crate::context::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let _guard = crate::test_helpers::EnvGuard::set("HOME", &home.to_string_lossy());
        let history_path = home.join(".local/share/sasurahime/history.json");

        // Dry run: nothing recorded.
        let _ = report(
            "single-hist",
            BatchSummary::from_single_outcome("single-hist", Ok(single_ok_result())),
            SingleTargetReport {
                dry_run: true,
                ..spinner_gates()
            },
        );
        assert!(!history_path.exists(), "a dry run records nothing");

        // Real run: exactly one row, labeled by the parameter.
        let _ = report(
            "single-hist",
            BatchSummary::from_single_outcome("single-hist", Ok(single_ok_result())),
            SingleTargetReport {
                dry_run: false,
                ..spinner_gates()
            },
        );
        let entries = crate::history::load_history(&history_path);
        assert_eq!(entries.len(), 1, "one row for the one target");
        assert_eq!(entries[0].cleaner, "single-hist");
        assert_eq!(entries[0].freed_bytes, 100);
        assert!(entries[0].moved_to_trash, "the stub reports uses_trash");
    }

    #[test]
    fn planned_skips_never_reach_the_error_worded_skip_block() {
        let mut r = CleanResult::freed("unused-name", 0, false);
        r.skipped = vec![crate::cleaner::SkippedEntry {
            path: std::path::PathBuf::from("/tmp/busy"),
            reason: crate::cleaner::SkipCause::Planned("busy".to_string()),
        }];
        let carry = BatchSummary::from_single_outcome("plan-skip", Ok(r));
        assert!(carry.skipped.is_empty());
        assert_eq!(carry.results[0].skipped.len(), 1);
        assert_eq!(carry.results[0].exit_code(), 0);
    }

    #[test]
    fn from_single_outcome_maps_the_outcome_onto_the_carry() {
        // The single engine speaks the batch loop's vocabulary: a success
        // fills results (the stage-3 carry) plus the named skips, a cancel
        // fills `cancelled` with the label, a failure fills `failures` with
        // the intact error.
        let label = "carry-target";
        let ok = BatchSummary::from_single_outcome(label, Ok(single_ok_result()));
        assert_eq!(ok.results.len(), 1);
        assert_eq!(ok.total_freed, 100);
        assert!(ok.failures.is_empty() && ok.cancelled.is_empty() && ok.skipped.is_empty());

        let cancelled = BatchSummary::from_single_outcome(
            label,
            Err(anyhow::Error::from(crate::cleaner::CleanCancelled)),
        );
        assert_eq!(cancelled.cancelled, vec![label.to_string()]);
        assert!(
            cancelled.failures.is_empty() && cancelled.results.is_empty(),
            "a cancel never lands in failures"
        );

        let failed = BatchSummary::from_single_outcome(label, Err(anyhow::anyhow!("boom")));
        assert_eq!(failed.failures.len(), 1);
        assert_eq!(failed.failures[0].name, label);
        assert!(
            failed.failures[0].error.to_string().contains("boom"),
            "the chain rides intact"
        );
        assert!(failed.results.is_empty() && failed.cancelled.is_empty());
    }

    #[test]
    fn report_single_target_never_reads_the_result_name() {
        // Stage-3 trap source pin (PBI 2026-11-21-05; tests/AGENTS.md
        // last-resort rule): CleanResult::name is a pub field whose equality
        // with the batch loop's c.name() is NOT a pinned invariant, so the
        // report engine must take every label — the status token, the
        // history row — from its `label` parameter (the same label the
        // batch loop takes from c.name()), never from the carry's
        // results[0].name. A behavior pin cannot see the difference when
        // the two spellings agree, so single_ok_result() deliberately names
        // its result "unused-name": the exact-string token pins above would
        // catch a results[0].name display. This structural guard covers the
        // history row and any future label use, in the progress.rs
        // steady-tick pin style. The literals are assembled so this pin
        // never matches its own source.
        let name_access = concat!(".", "name");
        let token_call = concat!("Cleaning", " {label}...");
        let history_call = concat!("write_history_entry_if_needed", "(");
        let src = include_str!("batch_report.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap();
        let start = prod
            .find("pub fn report_single_target(")
            .expect("the single-target report engine must stay defined");
        let end = prod[start + 1..]
            .find("\npub fn ")
            .map(|i| start + 1 + i)
            .unwrap_or(prod.len());
        let body = &prod[start..end];
        assert!(
            body.contains(token_call),
            "the status token must be rebuilt from the label parameter"
        );
        let hist_start = body
            .find(history_call)
            .expect("the history guard must stay on the single engine's path");
        let args = &body[hist_start + history_call.len()..];
        assert!(
            args.trim_start().starts_with("label"),
            "the history row must be labeled with the label parameter, got: {}",
            &args[..args.len().min(60)]
        );
        assert!(
            !body.contains(name_access),
            "report_single_target must never read CleanResult::name (stage-3 trap), found {name_access}"
        );
    }
}
