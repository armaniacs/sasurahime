use crate::cleaner::{
    CleanOptions, CleanResult, Cleaner, ConfirmationRequirement, OwnedPaths, Risk, ScanResult,
    ScanStatus, SelectableItem, SkipCause, SkippedEntry,
};
use crate::command::CommandRunner;
use crate::format::format_bytes;
use crate::interactive::is_yes_answer;
use crate::progress::ProgressReporter;
use std::path::{Path, PathBuf};

use super::detector::collect_hints;
use super::{base_path, HintEntry, ProcessHint, PromptReader};
use crate::cleaner::{running_state, RunningState};

/// One production source of truth for the quit poll cadence: every caller
/// passes this explicitly, so the 1s × 10 wait has a single owner.
pub(crate) const QUIT_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);
const QUIT_TIMEOUT_SECS: usize = 10;

/// Quit the app via osascript and wait until its process is gone.
///
/// `poll_interval` is a parameter, not an env var: an env override is
/// process-global and would race parallel tests, while the parameter keeps
/// the wait local to each call. Production passes [`QUIT_POLL_INTERVAL`]
/// (1s × 10, unchanged); tests inject 1ms so the poll loop never real-sleeps.
pub(crate) fn quit_app_and_wait(
    entry: &HintEntry,
    runner: &dyn CommandRunner,
    poll_interval: std::time::Duration,
) -> anyhow::Result<()> {
    let quit_app = match entry.quit_app {
        Some(a) => a,
        None => anyhow::bail!("{} cannot be auto-quit", entry.display_name),
    };

    eprintln!("  Quitting {}...", entry.display_name);
    let output = runner.run("osascript", &["-e", &quit_app_script(quit_app)])?;
    if !output.status.success() {
        // PBI 53: a failed osascript is the real reason the app will not
        // quit; bail with it instead of waiting for the 10s poll to time out.
        anyhow::bail!(
            "osascript failed to quit {} (exit {})",
            entry.display_name,
            output.status.code().unwrap_or(-1)
        );
    }

    let process_names: [&str; 1] = [entry.process_name.unwrap_or(quit_app)];
    for _ in 0..QUIT_TIMEOUT_SECS {
        std::thread::sleep(poll_interval);
        match running_state(&process_names, runner) {
            // PBI 2026-12-06-05: the 3-valued probe fails closed — an
            // Unknown is never "it quit", so the deletion below is skipped.
            RunningState::Stopped => break,
            RunningState::Running => {}
            RunningState::Unknown => anyhow::bail!(
                "{} may still be running but pgrep failed (Unknown) — skipping cache deletion",
                entry.display_name
            ),
        }
    }
    match running_state(&process_names, runner) {
        RunningState::Stopped => Ok(()),
        RunningState::Running => anyhow::bail!(
            "{} did not quit within {}s — skipping cache deletion",
            entry.display_name,
            (poll_interval * QUIT_TIMEOUT_SECS as u32).as_secs()
        ),
        RunningState::Unknown => anyhow::bail!(
            "{} may still be running but pgrep failed (Unknown) — skipping cache deletion",
            entry.display_name
        ),
    }
}

/// Builds the `quit app "..."` AppleScript for an entry's app name.
///
/// `quit_app` comes from the vetted KNOWN_ENTRIES table (see `hint::apps` —
/// add a new entry via PR, never via config). Every current value is
/// quote- and backslash-free, but nothing in the type forbids such a
/// character in a future entry; escaping the AppleScript string delimiters
/// here means a future value can never close the `quit app "..."` literal
/// early and interpolate arbitrary AppleScript.
fn quit_app_script(quit_app: &str) -> String {
    let escaped = quit_app.replace('\\', "\\\\").replace('"', "\\\"");
    format!("quit app \"{escaped}\"")
}

/// Relaunch the app if the entry configures `relaunch_app`.
pub(crate) fn relaunch_app(entry: &HintEntry, runner: &dyn CommandRunner) -> anyhow::Result<()> {
    if let Some(app) = entry.relaunch_app {
        eprintln!("  Restarting {}...", entry.display_name);
        let output = runner.run("open", &["-a", app])?;
        // PBI 53: a failed relaunch must not print "[OK]".
        if output.status.success() {
            eprintln!("  [OK]");
        } else {
            log::warn!(
                "failed to relaunch {} (exit {})",
                app,
                output.status.code().unwrap_or(-1)
            );
        }
    } else {
        eprintln!(
            "  ({} will not be restarted — relaunch manually if needed)",
            entry.display_name
        );
    }
    Ok(())
}

/// The fail-closed running guard's skip for a hint that is running but
/// configures no `quit_app` (PBI 2026-12-06-05 KNOWN_ENTRIES audit): such a
/// row can never be auto-quit, so its caches are never deleted under a live
/// app. The interactive offer already excludes these rows; this guard covers
/// the `--sub` / selected-items paths that resolve statically. Shared by the
/// real run ([`auto_clean_hint`]) and the dry-run plan, so the plan never
/// promises what the run skips.
fn running_without_quit_skip(hint: &ProcessHint, home: &Path) -> Option<SkippedEntry> {
    if hint.running && hint.entry.quit_app.is_none() {
        Some(SkippedEntry {
            path: base_path(home, hint.entry.base_dir),
            reason: SkipCause::Reason(format!(
                "{} is running and cannot be auto-quit — skipping",
                hint.entry.display_name
            )),
        })
    } else {
        None
    }
}

/// Quit the app (only when the hint is running and configures a quit_app),
/// delete the hint's cache directories, optionally relaunch the running app.
/// Returns the cleaned result (so the caller can ride the shared history
/// guard) or Err if quit timed out. `mode` is the run's resolved deletion
/// mode, passed down from `main` through `offer_auto_clean`.
///
/// This is the ONE hint deletion loop: the quit/relaunch steps are gated on
/// the hint's running flag, so a non-running hint is cleaned directly with
/// neither step (the former clean_hint_dirs twin is gone — one loop, no
/// drift). The per-entry deletions ride the same delete ledger every
/// cleaner uses (PBI 70 contract): a fatal error is a prose skip and the
/// loop continues, skipped entries are recorded, freed only sums successes,
/// and the seam's trash truth is OR-in. A dry run never reaches the ledger
/// — the offer returns before the loop.
pub fn auto_clean_hint(
    hint: &ProcessHint,
    home: &Path,
    runner: &dyn CommandRunner,
    mode: crate::trash::TrashMode,
    poll_interval: std::time::Duration,
) -> anyhow::Result<crate::cleaner::CleanResult> {
    let entry = hint.entry;
    // PBI 2026-12-06-05: a running hint without quit_app never reaches the
    // deletion loop (fail-closed skip, not a quit attempt it cannot honor).
    if let Some(skip) = running_without_quit_skip(hint, home) {
        return Ok(CleanResult {
            name: "hints",
            bytes_freed: 0,
            uses_trash: false,
            removal: crate::cleaner::Removal::Nothing,
            skipped: vec![skip],
        });
    }
    // The quit branch fires only for a running hint that configures
    // quit_app: an entry without quit_app cannot be auto-quit (PBI 53 pins
    // the bail inside quit_app_and_wait), and the offer flow never selects
    // a running hint without one.
    if hint.running && entry.quit_app.is_some() {
        quit_app_and_wait(entry, runner, poll_interval)?;
    }

    let base = base_path(home, entry.base_dir);
    eprintln!("  Clearing cache...");
    // Only candidates the symlink scope check admits join the ledger: the
    // seam is not asked to delete a path that is not there or that crosses a
    // symlink below the base, and each item carries the size
    // `format::dir_size` reports for it — the same metric `collect_hints`
    // measured, so the freed sum equals what the tip displayed instead of
    // repeating the aggregate per suffix on multi-suffix entries.
    let items: Vec<(std::path::PathBuf, u64)> = entry
        .path_suffixes
        .iter()
        .map(|suffix| base.join(suffix))
        .filter(|path| {
            // PBI 89: the per-component symlink scope check replaces the
            // bare `path.exists()` gate (exists() follows symlinks, so it
            // detected nothing): a candidate whose path crosses a symlink
            // below the trusted base — or that cannot be inspected — never
            // joins the ledger, and a missing path is dropped exactly like
            // the old exists() gate did. The size metric and the ledger
            // contract are unchanged.
            matches!(
                crate::safety::symlink_scope(&base, path),
                crate::safety::SymlinkScope::Clean
            )
        })
        .map(|path| {
            let size = crate::format::dir_size(&path);
            (path, size)
        })
        .collect();
    let result = crate::trash::delete_entries(
        "hints",
        runner,
        &crate::progress::DeepSuppressReporter,
        mode,
        &items,
    );
    let skip_reasons: Vec<String> = result
        .skipped
        .iter()
        .map(|s| s.reason.to_string())
        .collect();
    eprintln!("{}", completion_line(&skip_reasons));

    // Only a running app is relaunched: the non-running path never had a
    // quit or relaunch step.
    if hint.running {
        // The deletion already happened, so a relaunch that cannot start must
        // not discard its result.
        if let Err(e) = relaunch_app(entry, runner) {
            eprintln!("  failed to relaunch {}: {e}", entry.display_name);
        }
    }
    Ok(result)
}

/// The non-skip judgment of a KNOWN_ENTRIES row: one owner of the
/// `--sub`-selectable predicate, shared by the display-name lookup
/// ([`find_known_entry`]) and the owned-path annotation
/// ([`KnownAppHintsCleaner::sub_owned_paths`]) so they can never drift.
fn sub_selectable(e: &HintEntry) -> bool {
    !e.skip
}

/// The `--sub` resolution: exact display-name match over the
/// [`sub_selectable`] KNOWN_ENTRIES rows. One owner for the lookup, shared
/// by the sub-target validation ([`is_known_hint_name`]) and the static
/// hint construction ([`KnownAppHintsCleaner::static_sub_hint`]) so they
/// can never drift.
fn find_known_entry(name: &str) -> Option<&'static HintEntry> {
    super::apps::KNOWN_ENTRIES
        .iter()
        .find(|e| sub_selectable(e) && e.display_name == name)
}

/// True when `name` is a KNOWN_ENTRIES display name a `--sub` may select.
/// Skip entries are excluded: they are never cleaned (detector.rs), so
/// naming one is an unknown sub-target. One owner for the sub-target
/// validation shared by the `clean hints` CLI arm and the seam.
pub fn is_known_hint_name(name: &str) -> bool {
    find_known_entry(name).is_some()
}

/// The KNOWN_ENTRIES hints cleaner (PBI-83): the whole hint table as ONE
/// registry entry, so hint cleaning rides the same Cleaner-trait flow as
/// every other target. `detect()` is the `collect_hints` aggregate, `clean()`
/// is the quit → ledger → relaunch integration (PBI 80's `auto_clean_hint`)
/// per selected hint, and `sub_targets()` lists the per-app display names
/// the TUI and `--sub` both name. One cleaner, one name ("hints"): the
/// registry pin stays intact, and the per-app quit/relaunch metadata never
/// leaves the compile-time KNOWN_ENTRIES table the `|home, config|` factory
/// signature cannot carry.
pub struct KnownAppHintsCleaner {
    home: PathBuf,
    runner: Box<dyn CommandRunner>,
    /// Sub-target filter: display names from `sub_targets()`. `None` cleans
    /// every hint above its threshold; `Some` cleans only the named entries.
    subs: Option<Vec<String>>,
    /// The quit poll interval rides the struct because the Cleaner-trait
    /// clean() signature cannot carry the parameter: `new` seeds it with
    /// QUIT_POLL_INTERVAL so production is pinned, and tests shorten it to
    /// keep the poll loop off real time.
    poll_interval: std::time::Duration,
}

impl KnownAppHintsCleaner {
    pub fn new(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self {
            home: home.to_path_buf(),
            runner,
            subs: None,
            poll_interval: QUIT_POLL_INTERVAL,
        }
    }

    /// Scopes the clean to the named entries (`clean hints --sub` and the
    /// TUI's sub-target selection). Names are validated by the caller
    /// (`is_known_hint_name`) before they reach here: an unknown name is an
    /// error at the arm/seam, never a silent no-op clean (PBI 63 shape).
    ///
    /// PBI-100: a named entry resolves statically from KNOWN_ENTRIES in
    /// clean() — the explicit selection is the threshold judgment, so no
    /// `collect_hints` re-derivation, threshold re-judgment or top5 truncate
    /// happens for it (top5 stays the display contract of detect() /
    /// sub_targets()).
    pub fn with_sub_names(mut self, subs: Vec<String>) -> Self {
        self.subs = Some(subs);
        self
    }

    /// Test-only seam for the struct-carried poll interval: the trait's
    /// clean() cannot take one, so tests shorten it here instead of
    /// real-sleeping through the quit wait.
    #[cfg(test)]
    pub(crate) fn with_test_poll_interval(mut self, interval: std::time::Duration) -> Self {
        self.poll_interval = interval;
        self
    }

    /// The hints this cleaner would act on: the `collect_hints` aggregate
    /// (above-threshold, skip entries excluded, largest first, top 5).
    fn collect(&self) -> Vec<ProcessHint> {
        collect_hints(&self.home, &*self.runner)
    }

    /// Re-probe liveness fail-closed at clean time for the bare path.
    /// `collect_hints` maps a failed probe to `running: false` for display,
    /// but the deletion must never proceed under `Unknown`: a hint whose
    /// liveness is not proven stopped is treated as running (skip + warn),
    /// mirroring [`Self::static_sub_hint`].
    fn refresh_running(&self, mut hint: ProcessHint) -> ProcessHint {
        if let Some(name) = hint.entry.process_name {
            hint.running =
                !crate::cleaner::running_state(std::slice::from_ref(&name), &*self.runner)
                    .is_proven_stopped();
        }
        hint
    }

    /// The skip for an item selection whose running app has no approved quit.
    fn unconfirmed_skip(&self, hint: &ProcessHint, opts: &CleanOptions) -> Option<SkippedEntry> {
        if opts.selected_items.is_none() || !hint.running || hint.entry.quit_app.is_none() {
            return None;
        }
        let req_id = format!("hints_quit:{}", hint.entry.display_name);
        if opts.approved_confirmations.contains(&req_id) {
            return None;
        }
        Some(SkippedEntry {
            path: base_path(&self.home, hint.entry.base_dir),
            reason: SkipCause::Reason(format!(
                "{} is running: confirmation required",
                hint.entry.display_name
            )),
        })
    }

    /// Resolves one `--sub` / TUI display name to its hint (PBI-100): the
    /// explicit selection is the threshold judgment, so the entry is looked
    /// up statically in KNOWN_ENTRIES — the same predicate
    /// [`is_known_hint_name`] validates with, shared via
    /// [`find_known_entry`] — and the clean never re-derives
    /// `collect_hints` (no full 22-dir walk, no threshold re-judgment, no
    /// top5 truncate; top5 stays the display contract of detect() /
    /// sub_targets()). A below-threshold or top5-outside named entry is
    /// therefore still cleaned instead of silently dropping out of a
    /// re-derived selection.
    ///
    /// `running` alone is fetched fresh with ONE pgrep right before the
    /// deletion (PBI 93's measure-at-delete-time philosophy): the quit
    /// decision is "is it running now", never the offer-time flag. An
    /// entry without a process_name skips the pgrep entirely and is never
    /// running.
    fn static_sub_hint(&self, name: &str) -> Option<ProcessHint> {
        let entry = find_known_entry(name)?;
        let base = base_path(&self.home, entry.base_dir);
        // Display-only measure of the selected entry's own paths (the size
        // the dry-run plan line shows): this is not the collect_hints walk
        // — no other entry is touched, no threshold predicate, no top5
        // truncate. The deletion seam re-measures at delete time and the
        // freed sum stays the seam's.
        let size_bytes: u64 = entry
            .path_suffixes
            .iter()
            .map(|s| crate::format::dir_size(&base.join(s)))
            .sum();
        let running = entry.process_name.is_some_and(|n| {
            // Fail-closed at clean time: only a proven `Stopped` reports
            // false (deliberately not the shared legacy `is_running` bool,
            // whose fail-open display mapping lives in `collect_hints`).
            !running_state(std::slice::from_ref(&n), &*self.runner).is_proven_stopped()
        });
        Some(ProcessHint {
            entry,
            size_bytes,
            running,
        })
    }
}

impl Cleaner for KnownAppHintsCleaner {
    fn name(&self) -> &'static str {
        "hints"
    }

    /// Moderate (never Safe): hint cleaning quits running apps and removes
    /// their caches. It therefore never runs unattended — `--yes` excludes it
    /// as a Moderate scan-driven leftover, and `auto` / `clean all` exclude
    /// it even when `[policy] include_manual` or `--include-manual` is set
    /// (PBI 87, via [`Cleaner::quits_running_apps`]). Only an explicit
    /// selection runs it (`clean hints`, `--sub`, or the TUI); the
    /// interactive offer keeps its
    /// `Quit ... and clear cache? (... will be freed, delete ...) [y/N]`
    /// prompt (PBI-91 adds the deletion paths to it).
    fn risk(&self) -> Risk {
        Risk::Moderate
    }

    /// PBI 87: clean() sends osascript `quit app "..."` to running apps with
    /// a configured `quit_app` and relaunches them with `open -a` — it
    /// interferes with the user's live desktop whether or not the run has a
    /// TTY. Reporting true keeps this cleaner out of the registry-driven
    /// unattended runs (`auto`, `clean all`) even with their opt-ins;
    /// `--yes` is scan-driven and already excludes it as Moderate.
    fn quits_running_apps(&self) -> bool {
        true
    }

    /// No prompt inside the cleaner: the prompt is the entry point's job
    /// (the scan tip's offer). `clean hints` is itself an explicit selection.
    fn interactive_gated(&self) -> bool {
        false
    }

    fn detect(&self) -> ScanResult {
        let hints = self.collect();
        let total: u64 = hints.iter().map(|h| h.size_bytes).sum();
        let mut r = ScanResult::new(
            self.name(),
            if total > 0 {
                ScanStatus::Pruneable(total)
            } else {
                ScanStatus::NotFound
            },
        );
        if crate::context::is_verbose() {
            r = r.with_target(
                "Library/Caches, Library/Application Support, Library/Logs (known app hints)",
            );
        }
        r
    }

    fn sub_targets(&self) -> Vec<(&'static str, u64)> {
        // The xcode precedent: display name + scanned bytes, the list the
        // TUI selection and `clean hints --sub` both name.
        self.collect()
            .into_iter()
            .map(|h| (h.entry.display_name, h.size_bytes))
            .collect()
    }

    /// The owned-path annotation per display name (PBI 101), read in one
    /// pass off the non-skip KNOWN_ENTRIES rows — the input is the vetted
    /// table itself, so [`sub_selectable`] filters it directly and
    /// [`find_known_entry`] is never asked to re-find a row by its own
    /// display name (the predicate stays single-owner, and the per-row
    /// self-join through the display-name lookup is gone with it). No
    /// `collect_hints` walk, no threshold judgment, no top5 truncate: the
    /// annotation is the vetted table's own data, and it covers every
    /// `--sub`-selectable name, not just the top 5 the detector lists
    /// (the TUI joins it onto the sub rows by name and carries it by
    /// value — PBI 59's "the size rides in the mapping", extended to
    /// paths: the sum never re-looks-up a display name string). The
    /// by-name join cannot bind another row's annotation: display names
    /// are unique across every base dir, pinned by
    /// `every_hint_entry_display_names_are_unique` in this module's tests.
    fn sub_owned_paths(&self) -> Vec<(&'static str, OwnedPaths)> {
        super::apps::KNOWN_ENTRIES
            .iter()
            .filter(|e| sub_selectable(e))
            .map(|e| (e.display_name, (e.base_dir, e.path_suffixes)))
            .collect()
    }

    fn supports_item_selection(&self) -> bool {
        true
    }

    fn selectable_items(&self) -> anyhow::Result<Vec<SelectableItem>> {
        Ok(self
            .collect()
            .into_iter()
            .map(|h| SelectableItem {
                id: h.entry.display_name.to_string(),
                label: h.entry.display_name.to_string(),
                detail: Some(hint_paths_display(&self.home, h.entry)),
                size_bytes: Some(h.size_bytes),
                default_selected: false,
                running: h.running,
                warning: if h.running {
                    Some(format!(
                        "{} は実行中です（削除前に終了・完了後に再起動します）",
                        h.entry.display_name
                    ))
                } else {
                    None
                },
            })
            .collect())
    }

    fn web_confirmations(
        &self,
        selected_items: Option<&[String]>,
        sub: Option<&str>,
    ) -> Vec<ConfirmationRequirement> {
        let hints: Vec<ProcessHint> = if let Some(items) = selected_items {
            items
                .iter()
                .filter_map(|name| self.static_sub_hint(name))
                .collect()
        } else if let Some(sub_name) = sub {
            self.static_sub_hint(sub_name).into_iter().collect()
        } else if let Some(ref subs) = self.subs {
            subs.iter()
                .filter_map(|name| self.static_sub_hint(name))
                .collect()
        } else {
            self.collect()
        };
        hints
            .into_iter()
            .filter(|h| h.running && h.entry.quit_app.is_some())
            .map(|h| ConfirmationRequirement {
                id: format!("hints_quit:{}", h.entry.display_name),
                target: "hints".to_string(),
                title: format!("{} の終了確認", h.entry.display_name),
                message: format!(
                    "{} が起動中です。キャッシュを削除するため一時終了し、完了後に再起動します。",
                    h.entry.display_name
                ),
            })
            .collect()
    }

    fn clean(
        &self,
        dry_run: bool,
        _reporter: &dyn ProgressReporter,
        opts: &CleanOptions,
    ) -> anyhow::Result<CleanResult> {
        // PBI-100: subs = Some is an explicit selection — the threshold was
        // already judged when the user picked the name, so the entries
        // resolve statically ([Self::static_sub_hint]) and the clean never
        // re-derives `collect_hints`. The bare `clean hints` (subs = None)
        // keeps the current contract: every hint above its threshold, top 5.
        let selected: Vec<ProcessHint> = match (&self.subs, &opts.selected_items) {
            (Some(subs), _) => subs
                .iter()
                .filter_map(|name| self.static_sub_hint(name))
                .collect(),
            (None, Some(items)) => items
                .iter()
                .filter_map(|name| self.static_sub_hint(name))
                .collect(),
            (None, None) => self
                .collect()
                .into_iter()
                .map(|hint| self.refresh_running(hint))
                .collect(),
        };

        let mut summary = CleanResult::empty(self.name());

        // The top safety contract inside the cleaner too: a dry run never
        // reaches the quit/delete/relaunch seam. Returning here also keeps
        // the `summary.uses_trash |=` loop from ever seeing a dry-run result.
        if dry_run {
            for hint in &selected {
                if let Some(skip) = self.unconfirmed_skip(hint, opts) {
                    eprintln!("[dry-run] would skip: {}", skip.reason);
                    summary.skipped.push(skip.into_planned());
                    continue;
                }
                // The dry-run plan mirrors the real run's fail-closed guard:
                // a running hint without quit_app is skipped, never promised.
                if let Some(skip) = running_without_quit_skip(hint, &self.home) {
                    eprintln!("[dry-run] would skip: {}", skip.reason);
                    summary.skipped.push(skip.into_planned());
                    continue;
                }
                let size_str = format_bytes(hint.size_bytes);
                let paths = hint_paths_display(&self.home, hint.entry);
                if hint.running {
                    // A failed probe reads as running for safety, but the
                    // real run will bail Unknown instead of quitting: say
                    // the skip the dry run predicts, not a clearance.
                    let unknown = hint.entry.process_name.is_some_and(|n| {
                        matches!(
                            running_state(std::slice::from_ref(&n), &*self.runner),
                            RunningState::Unknown
                        )
                    });
                    if unknown {
                        let reason = format!(
                            "{}: liveness Unknown (pgrep failed) — would skip",
                            hint.entry.display_name
                        );
                        eprintln!("[dry-run] would skip: {reason}");
                        summary.skipped.push(SkippedEntry {
                            path: base_path(&self.home, hint.entry.base_dir),
                            reason: SkipCause::Planned(reason),
                        });
                        continue;
                    }
                    eprintln!(
                        "[dry-run] would quit and clear {} ({size_str}, delete {paths})",
                        hint.entry.display_name
                    );
                } else {
                    eprintln!(
                        "[dry-run] would clear {} ({size_str}, delete {paths})",
                        hint.entry.display_name
                    );
                }
                summary.bytes_freed += hint.size_bytes;
            }
            summary.uses_trash =
                summary.bytes_freed > 0 && opts.trash_mode == crate::trash::TrashMode::Trash;
            return Ok(summary);
        }

        for hint in &selected {
            if let Some(skip) = self.unconfirmed_skip(hint, opts) {
                summary.skipped.push(skip);
                continue;
            }
            match auto_clean_hint(
                hint,
                &self.home,
                &*self.runner,
                opts.trash_mode,
                self.poll_interval,
            ) {
                Ok(result) => {
                    summary.bytes_freed += result.bytes_freed;
                    summary.uses_trash |= result.uses_trash;
                    summary.removal = summary.removal.merge(result.removal);
                    summary.skipped.extend(result.skipped);
                }
                // A quit timeout is a prose error, not a ledger skip: the
                // loop continues (the offer's former warn-and-continue
                // policy), frees nothing for this hint, and never marks it
                // skipped — the all-skipped exit-code contract only counts
                // ledger skips.
                Err(e) => eprintln!("  Error: {e}"),
            }
        }
        Ok(summary)
    }
}

/// The `~`-abbreviated deletion target paths for a hint entry: the same
/// `base_path` + `path_suffixes` resolution the delete loop runs, joined
/// with ", " for display. One owner for the path text shared by the
/// interactive prompt and both dry-run listings, so the three never drift
/// (PBI-91: the user audits what is deleted where instead of trusting the
/// vetted display name alone).
fn hint_paths_display(home: &Path, entry: &HintEntry) -> String {
    let base = base_path(home, entry.base_dir);
    entry
        .path_suffixes
        .iter()
        .map(|suffix| {
            let path = base.join(suffix);
            match path.strip_prefix(home) {
                Ok(rest) => format!("~/{}", rest.display()),
                Err(_) => path.to_string_lossy().to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The scan-tip offer, reduced to selection collection (PBI-83): ask the
/// user per actionable hint and return the accepted entries. The execution
/// is the caller's job — it rides the CleanByName seam through the
/// [`KnownAppHintsCleaner`], so the deletion, dry_run and the history guard
/// follow the same Cleaner-trait flow contract as every other cleaner.
///
/// A dry run is the top safety contract: it never prompts (a `y` sitting in
/// stdin is never read) and collects nothing — it prints one dry-run line
/// per hint and returns an empty selection (PBI 80).
///
/// For running apps with a configured `quit_app`, and for non-running apps
/// alike, the accepted entries come back as the selection; the quit →
/// delete → relaunch steps live in the cleaner's clean() (one loop, no
/// drift).
///
/// `home` resolves the `~`-abbreviated deletion paths shown in the prompt
/// and in the dry-run lines (PBI-91) — display only, it never reaches a
/// deletion call.
pub fn offer_auto_clean(
    hints: &[ProcessHint],
    dry_run: bool,
    home: &Path,
    prompt: &dyn PromptReader,
) -> Vec<&'static HintEntry> {
    let mut accepted: Vec<&'static HintEntry> = Vec::new();

    let actionable: Vec<_> = hints
        .iter()
        .filter(|h| !h.running || h.entry.quit_app.is_some())
        .collect();

    if actionable.is_empty() {
        return accepted;
    }

    if dry_run {
        for hint in actionable {
            let size_str = format_bytes(hint.size_bytes);
            let paths = hint_paths_display(home, hint.entry);
            if hint.running {
                eprintln!(
                    "[dry-run] would quit and clear {} ({size_str}, delete {paths})",
                    hint.entry.display_name
                );
            } else {
                eprintln!(
                    "[dry-run] would clear {} ({size_str}, delete {paths})",
                    hint.entry.display_name
                );
            }
        }
        return accepted;
    }

    for hint in actionable {
        let size_str = format_bytes(hint.size_bytes);
        let paths = hint_paths_display(home, hint.entry);
        if hint.running {
            eprint!(
                "\nQuit {} and clear cache? ({size_str} will be freed, delete {paths}) [y/N] ",
                hint.entry.display_name
            );
        } else {
            eprint!(
                "\nClear {} cache? ({size_str} will be freed, delete {paths}) [y/N] ",
                hint.entry.display_name
            );
        }
        if let Some(input) = prompt.read_line() {
            if is_yes_answer(&input) {
                accepted.push(hint.entry);
            }
        }
    }
    accepted
}

/// The line printed after a hint's delete loop: `  [OK]` only when every
/// attempted deletion succeeded. Any skipped deletion (the seam returned a
/// skip reason) yields a truthful `  [SKIPPED]` line instead, so a cache
/// that was not cleared never reports OK. Fatal errors propagate as `Err`
/// before this line is reached.
fn completion_line(skip_reasons: &[String]) -> String {
    if skip_reasons.is_empty() {
        "  [OK]".to_string()
    } else {
        format!("  [SKIPPED] {}", skip_reasons.join("; "))
    }
}

/// Print an overview of reclaimable hints to stderr.
pub fn print_hints(hints: &[ProcessHint]) {
    if hints.is_empty() {
        return;
    }
    let sep = if crate::format::use_unicode() {
        "─".repeat(60)
    } else {
        "-".repeat(60)
    };
    eprintln!("{sep}");
    eprintln!(" Tip: The following caches can be freed manually:");
    eprintln!("{sep}");
    for h in hints {
        let running_tag = if h.running {
            "  [running — quit first]"
        } else {
            ""
        };
        eprintln!(
            "  {:<26} {}{}",
            h.entry.display_name,
            format_bytes(h.size_bytes),
            running_tag
        );
        for cmd in h.entry.commands {
            eprintln!("    $ {cmd}");
        }
    }
    eprintln!("{sep}");
}

// ─── tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn completion_line_ok_when_every_delete_succeeded() {
        assert_eq!(completion_line(&[]), "  [OK]");
    }

    #[test]
    fn completion_line_never_reports_ok_after_a_skipped_delete() {
        let line = completion_line(&["trash failed: Finder denied access".to_string()]);
        assert!(
            !line.contains("[OK]"),
            "a skipped delete must not report [OK], got: {line}"
        );
        assert!(
            line.contains("[SKIPPED]"),
            "the skip must be reported truthfully, got: {line}"
        );
    }

    #[test]
    fn completion_line_reports_every_skip_reason() {
        let line = completion_line(&["first".to_string(), "second".to_string()]);
        assert!(
            line.contains("first") && line.contains("second"),
            "got: {line}"
        );
        assert!(!line.contains("[OK]"), "got: {line}");
    }

    #[test]
    fn quit_app_script_never_closes_the_string_early() {
        // A `"` in the app name must not close the `quit app "..."` literal
        // early and turn the rest into executable AppleScript.
        let script = quit_app_script("\" & do shell script \"pwned");
        assert_eq!(script, "quit app \"\\\" & do shell script \\\"pwned\"");
    }

    #[test]
    fn quit_app_script_leaves_known_entries_untouched() {
        // Every current KNOWN_ENTRIES value is quote- and backslash-free;
        // escaping must not mangle those names.
        assert_eq!(
            quit_app_script("Visual Studio Code"),
            "quit app \"Visual Studio Code\""
        );
        assert_eq!(quit_app_script("Slack"), "quit app \"Slack\"");
    }

    #[test]
    fn hint_paths_display_abbreviates_home_and_joins_suffixes() {
        // PBI-91: the path text the prompt and the dry-run lines show is the
        // same base_path + path_suffixes resolution the delete loop runs,
        // `~`-abbreviated; a multi-suffix entry lists every path.
        let home = Path::new("/Users/tester");
        let logs = HintEntry {
            base_dir: crate::hint::BaseDir::Logs,
            path_suffixes: &["DiagnosticReports"],
            display_name: "Diagnostic Reports",
            process_name: None,
            commands: &[],
            threshold_bytes: 1024 * 1024,
            skip: false,
            quit_app: None,
            relaunch_app: None,
        };
        assert_eq!(
            hint_paths_display(home, &logs),
            "~/Library/Logs/DiagnosticReports"
        );

        let multi = HintEntry {
            base_dir: crate::hint::BaseDir::AppSupport,
            path_suffixes: &["Code/Cache", "Code/CachedData"],
            display_name: "VSCode caches",
            process_name: None,
            commands: &[],
            threshold_bytes: 1024 * 1024,
            skip: false,
            quit_app: None,
            relaunch_app: None,
        };
        assert_eq!(
            hint_paths_display(home, &multi),
            "~/Library/Application Support/Code/Cache, ~/Library/Application Support/Code/CachedData"
        );
    }

    #[test]
    fn sub_owned_paths_resolves_the_owned_paths_statically() {
        // PBI 101: the owned-path annotation per display name is read off
        // the non-skip KNOWN_ENTRIES rows with the same sub_selectable
        // predicate find_known_entry filters with — no collect_hints walk,
        // so a tempdir with no debris must still carry every annotation.
        // The annotation rides in the selection mapping (PBI 59), so the
        // TUI sum never re-looks-up a display name string.
        let tmp = tempfile::tempdir().unwrap();
        let c = KnownAppHintsCleaner::new(
            tmp.path(),
            Box::new(crate::test_helpers::MockRunner::new().with_not_found()),
        );
        let owned = c.sub_owned_paths();
        assert!(
            owned.contains(&(
                "Google Chrome",
                (
                    crate::hint::BaseDir::AppSupport,
                    &["Google/Chrome/Default/Cache_Data"]
                )
            )),
            "the Chrome sub must carry its owned path, got: {owned:?}"
        );
        assert!(
            owned.contains(&("Homebrew", (crate::hint::BaseDir::Caches, &["Homebrew"]))),
            "the Homebrew sub must carry its owned path, got: {owned:?}"
        );
        assert!(
            !owned.iter().any(|(name, _)| *name == "GeoServices"),
            "a skip entry must not carry an annotation, got: {owned:?}"
        );
    }

    #[test]
    fn every_hint_entry_display_names_are_unique() {
        // Moved from cleaners/app_support.rs (B5, PBI 99) and widened to
        // every base dir: display_name is the join key of the whole hint
        // table, so the same name twice binds the wrong row wherever it
        // sits. hint_entry resolves a target with a first-match find on the
        // AppSupport rows (a duplicate would silently bind another row's
        // process_name/threshold/quit_app), find_known_entry resolves a
        // `--sub` with a first-match find over the non-skip rows, and the
        // TUI joins sub_owned_paths' annotations onto the sub rows by name
        // (a duplicate would silently substitute another row's annotation).
        // The bidirectional cross-reference tests stop a missing row; this
        // pin stops the same name twice - writing the same display_name on
        // two rows must fail the PR.
        let mut seen = HashSet::new();
        for e in crate::hint::apps::KNOWN_ENTRIES {
            assert!(
                seen.insert(e.display_name),
                "duplicated display_name: {} (first-match would bind the wrong row)",
                e.display_name
            );
        }
    }

    struct HintFlowRunner {
        running_process: &'static str,
        quit_count: std::sync::atomic::AtomicUsize,
        calls: std::sync::Mutex<Vec<(String, Vec<String>)>>,
    }

    impl HintFlowRunner {
        fn new(running_process: &'static str) -> Self {
            Self {
                running_process,
                quit_count: std::sync::atomic::AtomicUsize::new(0),
                calls: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    impl CommandRunner for HintFlowRunner {
        fn run(&self, program: &str, args: &[&str]) -> anyhow::Result<std::process::Output> {
            use std::os::unix::process::ExitStatusExt;
            self.calls.lock().unwrap().push((
                program.to_string(),
                args.iter().map(|s| s.to_string()).collect(),
            ));
            let ok = match program {
                "pgrep" => {
                    let target = args.last().copied().unwrap_or("");
                    target == self.running_process
                        && self.quit_count.load(std::sync::atomic::Ordering::SeqCst) == 0
                }
                "osascript" => {
                    self.quit_count
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    true
                }
                "open" | "chflags" => true,
                _ => false,
            };
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(if ok { 0 } else { 256 }),
                stdout: vec![],
                stderr: vec![],
            })
        }
        fn exists(&self, program: &str) -> bool {
            matches!(program, "pgrep" | "osascript" | "open" | "chflags")
        }
    }

    #[test]
    fn selectable_items_and_web_confirmations_reflect_running_hints() {
        let tmp = tempfile::tempdir().unwrap();
        let lm_dir = tmp.path().join("Library/Logs/LM Studio");
        let diag_dir = tmp.path().join("Library/Logs/DiagnosticReports");
        std::fs::create_dir_all(&lm_dir).unwrap();
        std::fs::create_dir_all(&diag_dir).unwrap();
        std::fs::write(lm_dir.join("log.bin"), vec![0u8; 1_100_000]).unwrap();
        std::fs::write(diag_dir.join("crash.ips"), vec![0u8; 1_100_000]).unwrap();

        let cleaner =
            KnownAppHintsCleaner::new(tmp.path(), Box::new(HintFlowRunner::new("LM Studio")));
        assert!(cleaner.supports_item_selection());
        let items = cleaner.selectable_items().unwrap();
        let lm_item = items.iter().find(|i| i.id == "LM Studio logs").unwrap();
        assert!(lm_item.running);
        assert!(lm_item.warning.is_some());
        assert!(!lm_item.default_selected);
        let diag_item = items.iter().find(|i| i.id == "Diagnostic Reports").unwrap();
        assert!(!diag_item.running);
        assert!(diag_item.warning.is_none());

        let lm_sel = [String::from("LM Studio logs")];
        let diag_sel = [String::from("Diagnostic Reports")];
        let reqs = cleaner.web_confirmations(Some(&lm_sel), None);
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].id, "hints_quit:LM Studio logs");
        assert!(cleaner.web_confirmations(Some(&diag_sel), None).is_empty());
        assert_eq!(
            cleaner
                .web_confirmations(None, Some("LM Studio logs"))
                .len(),
            1
        );
        assert_eq!(cleaner.web_confirmations(None, None).len(), 1);
    }

    /// Test quit poll: 1ms keeps the fixed iteration-count × interval shape
    /// of the quit wait while removing every real sleep from the suite.
    const TEST_POLL_MS: std::time::Duration = std::time::Duration::from_millis(1);

    /// pgrep is down: osascript still runs, every pgrep probe fails.
    struct PgrepDownRunner;

    impl CommandRunner for PgrepDownRunner {
        fn run(&self, program: &str, _args: &[&str]) -> anyhow::Result<std::process::Output> {
            use std::os::unix::process::ExitStatusExt;
            match program {
                "osascript" | "open" => Ok(std::process::Output {
                    status: std::process::ExitStatus::from_raw(0),
                    stdout: vec![],
                    stderr: vec![],
                }),
                _ => anyhow::bail!("failed to spawn `{program}`: No such file or directory"),
            }
        }

        fn exists(&self, _: &str) -> bool {
            false
        }
    }

    static QUITTABLE_ENTRY: HintEntry = HintEntry {
        base_dir: crate::hint::BaseDir::AppSupport,
        path_suffixes: &["Quittable/Cache"],
        display_name: "Quittable",
        process_name: Some("Quittable"),
        commands: &[],
        threshold_bytes: 0,
        skip: false,
        quit_app: Some("Quittable"),
        relaunch_app: None,
    };

    static NOQUIT_RUNNING_ENTRY: HintEntry = HintEntry {
        base_dir: crate::hint::BaseDir::AppSupport,
        path_suffixes: &["NoQuit/Cache"],
        display_name: "NoQuit",
        process_name: Some("NoQuit"),
        commands: &[],
        threshold_bytes: 0,
        skip: false,
        quit_app: None,
        relaunch_app: None,
    };

    #[test]
    fn quit_app_and_wait_names_unknown_when_pgrep_is_down() {
        // PBI 2026-12-06-05 wording pin: a failed probe is neither "quit"
        // nor "still running" — the bail names Unknown so the skip reads
        // truthfully in the run log.
        let err = quit_app_and_wait(&QUITTABLE_ENTRY, &PgrepDownRunner, TEST_POLL_MS).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("Unknown"),
            "the bail must name the Unknown state, got: {msg}"
        );
        assert!(
            msg.contains("skipping"),
            "the bail must say the deletion is skipped, got: {msg}"
        );
        assert!(
            !msg.contains("did not quit within"),
            "an Unknown probe must not pose as a quit timeout, got: {msg}"
        );
    }

    #[test]
    fn auto_clean_never_deletes_when_pgrep_is_down() {
        // Fail-open regression (PBI 2026-12-06-05): pgrep down + a hint the
        // detector mapped to running (Unknown fails closed) must delete
        // nothing — the quit wait bails Unknown and the dir survives.
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let dir = home.join("Library/Application Support/Quittable/Cache");
        std::fs::create_dir_all(&dir).unwrap();
        let hint = ProcessHint {
            entry: &QUITTABLE_ENTRY,
            size_bytes: 1024,
            running: true,
        };

        let result = auto_clean_hint(
            &hint,
            home,
            &PgrepDownRunner,
            crate::trash::TrashMode::Permanent,
            TEST_POLL_MS,
        );
        assert!(
            result.is_err(),
            "the Unknown quit wait must bail, not clean"
        );
        assert!(dir.exists(), "a pgrep outage must never delete the cache");
    }

    #[test]
    fn bare_clean_never_deletes_when_pgrep_is_down() {
        // Fail-closed regression: the bare `clean hints` path collects via
        // the display mapping (probe failure reads as not-running), but the
        // clean must re-probe fail-closed before deleting. With pgrep down,
        // the live Claude cache survives and nothing is freed.
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let dir = home.join("Library/Logs/Claude");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("big.log"), vec![0u8; 2 * 1024 * 1024]).unwrap();

        let cleaner = KnownAppHintsCleaner::new(home, Box::new(PgrepDownRunner))
            .with_test_poll_interval(TEST_POLL_MS);
        let result = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &CleanOptions {
                    trash_mode: crate::trash::TrashMode::Permanent,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(result.bytes_freed, 0, "nothing may be freed: {result:?}");
        assert!(dir.exists(), "a pgrep outage must never delete the cache");
    }

    #[test]
    fn bare_dry_run_predicts_a_skip_when_pgrep_is_down() {
        // The dry run must predict what the real run does: an Unknown
        // hint is a planned skip, never a promised clearance.
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let dir = home.join("Library/Logs/Claude");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("big.log"), vec![0u8; 2 * 1024 * 1024]).unwrap();

        let cleaner = KnownAppHintsCleaner::new(home, Box::new(PgrepDownRunner))
            .with_test_poll_interval(TEST_POLL_MS);
        let dry = cleaner
            .clean(
                true,
                &crate::progress::DeepSuppressReporter,
                &CleanOptions::default(),
            )
            .unwrap();
        assert_eq!(dry.bytes_freed, 0);
        assert_eq!(dry.skipped.len(), 1, "one planned skip: {dry:?}");
        assert!(
            matches!(
                &dry.skipped[0].reason,
                SkipCause::Planned(reason) if reason.contains("Unknown")
            ),
            "the prediction must name Unknown: {:?}",
            dry.skipped[0].reason
        );
        assert!(dir.exists());
    }

    #[test]
    fn running_hint_without_quit_app_is_skipped_never_deleted() {
        // The fail-closed running guard: a running hint whose entry cannot
        // be auto-quit is a skip, not a deletion — and the skip needs no
        // runner call at all (MockRunner bails on any program).
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let dir = home.join("Library/Application Support/NoQuit/Cache");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("data.bin"), vec![0u8; 1024]).unwrap();
        let hint = ProcessHint {
            entry: &NOQUIT_RUNNING_ENTRY,
            size_bytes: 1024,
            running: true,
        };

        let result = auto_clean_hint(
            &hint,
            home,
            &crate::test_helpers::MockRunner::new(),
            crate::trash::TrashMode::Permanent,
            TEST_POLL_MS,
        )
        .expect("the guard is a skip, not an error");
        assert_eq!(result.bytes_freed, 0);
        assert_eq!(result.skipped.len(), 1);
        assert!(
            result.skipped[0]
                .reason
                .to_string()
                .contains("cannot be auto-quit"),
            "the skip must name the reason, got: {}",
            result.skipped[0].reason
        );
        assert_eq!(result.exit_code(), 1);
        assert!(dir.exists(), "the running cache must survive");

        // And a non-running hint with no quit_app still cleans directly.
        let idle = ProcessHint {
            entry: &NOQUIT_RUNNING_ENTRY,
            size_bytes: 1024,
            running: false,
        };
        auto_clean_hint(
            &idle,
            home,
            &crate::test_helpers::MockRunner::new(),
            crate::trash::TrashMode::Permanent,
            TEST_POLL_MS,
        )
        .expect("an idle hint cleans");
        assert!(!dir.exists());
    }

    #[test]
    fn known_entries_audit_no_undefended_running_rows() {
        // PBI 2026-12-06-05 audit: every non-skip KNOWN_ENTRIES row that can
        // observe a running process must configure quit_app — otherwise the
        // clean path would meet a running app it cannot quit, and only the
        // fail-closed guard above would stand between it and deletion.
        // Adding such a row fails here first, forcing the author to give it
        // a quit_app (or a documented defense) in the same PR.
        let undefended: Vec<&str> = super::super::apps::KNOWN_ENTRIES
            .iter()
            .filter(|e| !e.skip && e.process_name.is_some() && e.quit_app.is_none())
            .map(|e| e.display_name)
            .collect();
        assert!(
            undefended.is_empty(),
            "running-capable rows without quit_app need a defense in the same PR: {undefended:?}"
        );
    }

    #[test]
    fn selected_items_clean_dry_run_skip_unapproved_and_delete_approved() {
        let tmp = tempfile::tempdir().unwrap();
        let lm_dir = tmp.path().join("Library/Logs/LM Studio");
        let diag_dir = tmp.path().join("Library/Logs/DiagnosticReports");
        std::fs::create_dir_all(&lm_dir).unwrap();
        std::fs::create_dir_all(&diag_dir).unwrap();
        std::fs::write(lm_dir.join("log.bin"), vec![0u8; 1024]).unwrap();
        std::fs::write(diag_dir.join("crash.ips"), vec![0u8; 512]).unwrap();
        let expected_lm = crate::format::dir_size(&lm_dir);

        let cleaner =
            KnownAppHintsCleaner::new(tmp.path(), Box::new(HintFlowRunner::new("LM Studio")))
                .with_test_poll_interval(std::time::Duration::from_millis(1));

        let dry = cleaner
            .clean(
                true,
                &crate::progress::DeepSuppressReporter,
                &CleanOptions {
                    selected_items: Some(vec!["LM Studio logs".to_string()]),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(dry.bytes_freed, 0);
        assert_eq!(dry.skipped.len(), 1);
        assert!(lm_dir.exists());

        let empty = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &CleanOptions {
                    trash_mode: crate::trash::TrashMode::Permanent,
                    selected_items: Some(vec![]),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(empty.bytes_freed, 0);

        let skipped = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &CleanOptions {
                    trash_mode: crate::trash::TrashMode::Permanent,
                    selected_items: Some(vec!["LM Studio logs".to_string()]),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(skipped.bytes_freed, 0);
        assert_eq!(skipped.skipped.len(), 1);
        assert!(skipped.skipped[0]
            .reason
            .to_string()
            .contains("confirmation required"));
        assert!(lm_dir.exists());

        let approved = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &CleanOptions {
                    trash_mode: crate::trash::TrashMode::Permanent,
                    selected_items: Some(vec!["LM Studio logs".to_string()]),
                    approved_confirmations: vec!["hints_quit:LM Studio logs".to_string()],
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(approved.bytes_freed, expected_lm);
        assert!(!lm_dir.exists());
        assert!(diag_dir.exists());
    }
}
