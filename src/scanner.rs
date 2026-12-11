use crate::cleaner::{Cleaner, Risk, ScanResult, ScanStatus};
use crate::format::format_bytes;
use comfy_table::presets::{ASCII_FULL, UTF8_FULL};
use comfy_table::Table;
use rayon::prelude::*;

/// The one hints-overlap note: the CLI scan table and the Web snapshot print
/// the same sentence, so the text lives here and drifts nowhere.
pub const HINTS_OVERLAP_NOTE: &str = "Known app hints (shown above) overlap the app-support / library-caches rows and are excluded from the total; log dirs below the 100 MB log threshold are counted only in the hints row.";

/// The one manifest-overlap note: a stale, manifest-paired `node_modules`
/// tree with a matching `.gitignore` is claimed by both the
/// project-artifacts row (manifest + recency) and the retention row
/// (gitignore confirmation) and counted in both totals. Cleaning either
/// row first makes the other a no-op — the second clean finds nothing to
/// delete and reports no failure. Same single-source rule as above.
pub const NODE_MODULES_OVERLAP_NOTE: &str = "Some large directories (e.g. manifest-paired node_modules with a matching .gitignore) may be counted in both the project-artifacts and retention rows; cleaning either row first makes the other a no-op.";

/// The one measured-bytes decision: a row's bytes are measurable exactly when
/// its status is `Pruneable`. Every byte-count consumer (the size sort, the
/// table's counted column, the JSON `size_bytes`/`estimable` pair and both
/// total engines) reads this function instead of re-matching the status, so a
/// new status variant is one function turn and the CLI and JSON totals cannot
/// quietly split. The JSON entry binds this one call per row, so the
/// `size_bytes`/`estimable` pair derives from the same measurement.
fn measured_bytes(r: &ScanResult) -> Option<u64> {
    match r.status {
        ScanStatus::Pruneable(b) => Some(b),
        _ => None,
    }
}

/// Larger targets first; targets without a size (clean / not found) keep their
/// registration order at the end.
fn sort_by_size(results: &mut [ScanResult]) {
    results.sort_by(|a, b| match (measured_bytes(a), measured_bytes(b)) {
        (Some(x), Some(y)) => y.cmp(&x),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
}

/// Human-readable status label, shared by the table and the JSON output.
pub(crate) fn status_label(status: &ScanStatus) -> &'static str {
    match status {
        ScanStatus::Pruneable(_) => "pruneable",
        ScanStatus::Clean => "clean",
        ScanStatus::NotFound => "not found",
        ScanStatus::Unavailable => "unavailable",
        ScanStatus::Unknown => "unknown",
    }
}

/// (size column, status column, bytes counted toward the total).
/// `Unavailable` and `Unknown` rows display their own status and are excluded
/// from the total; the counted decision itself lives in [`measured_bytes`].
fn status_columns(r: &ScanResult) -> (String, &'static str, Option<u64>) {
    let counted = measured_bytes(r);
    let size = match r.status {
        ScanStatus::Pruneable(b) => format_bytes(b),
        _ => "-".to_string(),
    };
    (size, status_label(&r.status), counted)
}

/// Rows whose bytes are summed into "Total reclaimable". The hints row
/// overlaps the app-support / library-caches rows (the same dirs are counted
/// in both), so it is displayed but never summed into the total -- the
/// name-level sibling of the Unavailable / Unknown `counted=None` precedent,
/// which stays status-level. The name is hardcoded on purpose (PBI-83: 1
/// cleaner = 1 name) and pinned by the scanner tests: a rename goes red.
fn counts_toward_total(r: &ScanResult) -> bool {
    r.name != "hints"
}

/// Which row overlaps the hints row. Carried inside
/// [`HintsOverlap::OverlappingSibling`] so the TUI's selection sum dispatches
/// on the type instead of re-matching the name there: a third overlapping
/// sibling is a new variant, and the consumers' exhaustive matches turn a
/// forgotten arm into a compile error. The counted-side truth itself (which
/// dirs the sibling counts) stays in the sibling cleaners
/// ([`crate::cleaners::app_support::counts_owned`] /
/// [`crate::cleaners::library_caches::counts_owned`]), not here.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Sibling {
    /// The app-support row: it counts the Application Support dirs the
    /// hints row also counts.
    AppSupport,
    /// The library-caches row: it counts the ~/Library/Caches dirs the
    /// hints row also counts.
    LibraryCaches,
}

/// The name-level overlap between the hints row and its siblings: the one
/// name-string dispatch for "who overlaps the hints row, and which sibling
/// it is" (the hints row and the app-support / library-caches rows — "the
/// same dirs are counted in both", see [`counts_toward_total`]). The
/// sibling identity rides in the [`HintsOverlap::OverlappingSibling`]
/// variant, so the TUI's selection sum consumes the type instead of
/// re-stating the names there; the counted-side truth lives in the sibling
/// cleaners, and the scanner's [`counts_toward_total`] keeps its own pinned
/// name join.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum HintsOverlap {
    /// This is the hints row: its selection counts the same dirs as the
    /// app-support / library-caches rows.
    HintsRow,
    /// This is an overlapping sibling row: it counts the dirs the hints row
    /// also counts, and carries which sibling it is.
    OverlappingSibling(Sibling),
}

/// Names the overlap kind of one cleaner row, or `None` when the row has no
/// overlap with the hints row. Keyed on the name (PBI-83: 1 cleaner = 1
/// name) and pinned through the TUI sum tests: a rename goes red. The last
/// name-string dispatch for the overlap: downstream consumers match the
/// carried [`Sibling`] exhaustively, so adding a third overlapping sibling
/// cannot slip through silently.
pub(crate) fn hints_overlap_kind(name: &str) -> Option<HintsOverlap> {
    match name {
        "hints" => Some(HintsOverlap::HintsRow),
        "app-support" => Some(HintsOverlap::OverlappingSibling(Sibling::AppSupport)),
        "library-caches" => Some(HintsOverlap::OverlappingSibling(Sibling::LibraryCaches)),
        _ => None,
    }
}

/// One machine-readable entry of `scan --json`.
#[derive(serde::Serialize)]
pub struct ScanJsonEntry {
    pub name: &'static str,
    /// Measured bytes, or `null` when the size is not measurable.
    pub size_bytes: Option<u64>,
    pub status: &'static str,
    /// Risk classification (Safe / Moderate / Risky / Manual).
    pub risk: &'static str,
    /// Whether a byte estimate is available for this target.
    pub estimable: bool,
    /// Why the target could not be measured. Absent (not `null`) when the
    /// cleaner reported no cause, so reason-less rows serialize exactly as
    /// before and existing golden documents stay byte-identical.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Serializes the scan document: entries plus the total reclaimable bytes.
pub fn scan_json_document(
    results: &[ScanResult],
    total: u64,
    risks: &std::collections::HashMap<&str, Risk>,
    denied: &[&'static str],
) -> String {
    let targets: Vec<ScanJsonEntry> = results
        .iter()
        .map(|r| {
            // One bind per row: the size and the estimable flag derive from
            // the same measurement, so the pair cannot split.
            let bytes = measured_bytes(r);
            ScanJsonEntry {
                name: r.name,
                size_bytes: bytes,
                status: status_label(&r.status),
                risk: risks.get(r.name).map(|risk| risk.label()).unwrap_or("-"),
                estimable: bytes.is_some(),
                reason: r.reason.clone(),
            }
        })
        .collect();
    let doc = serde_json::json!({
        "targets": targets,
        "total_reclaimable_bytes": total,
        "unreadable_protected_paths": denied,
    });
    serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_string())
}

/// `name: reason` lines for rows that carry a detect-failure cause.
/// Pure so the verbose-only display stays testable without capturing stdout.
fn unavailable_details(rows: &[ScanResult]) -> Vec<String> {
    rows.iter()
        .filter_map(|r| r.reason.as_deref().map(|why| format!("{}: {why}", r.name)))
        .collect()
}

/// Runs detect on every available cleaner and returns the results
/// index-aligned with `cleaners` together with the single `is_available` pass:
/// `results[i]` always describes `cleaners[i]`, with unavailable cleaners
/// keeping their `NotFound` placeholder, and `available` lists the indices
/// that were scanned so callers (run_scan / run_scan_json) reuse it for their
/// rows and risks map instead of re-filtering. A panicking detect is isolated
/// per cleaner as `NotFound`. The one detect interface; parallel/progress
/// mechanics move behind it.
pub fn detect_all(cleaners: &[Box<dyn Cleaner>]) -> (Vec<ScanResult>, Vec<usize>) {
    detect_all_with_progress(cleaners, |_, _, _, _| {})
}

/// Runs detect on every available cleaner while invoking `on_progress` after
/// each cleaner finishes with `(cleaner_name, completed_count, total_available, measured_total_bytes)`.
/// Shares the exact single `is_available` pass, `rayon` parallel iteration,
/// `counts_toward_total` exclusion (`hints`), and per-cleaner panic isolation
/// with [`detect_all`].
/// Performs the single `is_available` pass over `cleaners` and returns the
/// indices of available cleaners in registration order.
pub fn available_cleaners(cleaners: &[Box<dyn Cleaner>]) -> Vec<usize> {
    (0..cleaners.len())
        .filter(|&i| cleaners[i].is_available())
        .collect()
}

/// Runs detect on the pre-selected `available` cleaner indices while invoking
/// `on_progress` after each cleaner finishes with
/// `(cleaner_name, completed_count, total_available, measured_total_bytes)`.
pub fn detect_selected_with_progress<F>(
    cleaners: &[Box<dyn Cleaner>],
    available: &[usize],
    on_progress: F,
) -> Vec<ScanResult>
where
    F: Fn(&str, usize, usize, u64) + Sync,
{
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    let total = cleaners.len();
    let mut results: Vec<ScanResult> = (0..total)
        .map(|i| ScanResult::new(cleaners[i].name(), ScanStatus::NotFound))
        .collect();

    if !available.is_empty() {
        let total_available = available.len();
        let completed = AtomicUsize::new(0);
        let measured_total_bytes = AtomicU64::new(0);
        let scanned: Vec<(usize, ScanResult)> =
            crate::progress::with_parallel_scan(total_available, |pb| {
                available
                    .par_iter()
                    .map(|&i| {
                        // WHY: one bad cleaner must not take down scan/--yes/TUI.
                        // detect() runs arbitrary per-cleaner logic; a panic here
                        // used to propagate through the rayon block and abort the
                        // whole preamble, losing every other cleaner's result.
                        // Isolate per cleaner: the panicking one degrades to
                        // NotFound, the rest still report. (Release builds set
                        // panic=abort, where unwinding — and with it this
                        // isolation — cannot apply.)
                        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            cleaners[i].detect()
                        }))
                        .unwrap_or_else(|_| {
                            ScanResult::new(cleaners[i].name(), ScanStatus::NotFound)
                        });
                        let total_bytes = if counts_toward_total(&r) {
                            if let Some(b) = measured_bytes(&r) {
                                measured_total_bytes.fetch_add(b, Ordering::SeqCst) + b
                            } else {
                                measured_total_bytes.load(Ordering::SeqCst)
                            }
                        } else {
                            measured_total_bytes.load(Ordering::SeqCst)
                        };
                        let done = completed.fetch_add(1, Ordering::SeqCst) + 1;
                        on_progress(cleaners[i].name(), done, total_available, total_bytes);
                        pb.inc(1);
                        (i, r)
                    })
                    .collect()
            });
        for (i, r) in scanned {
            results[i] = r;
        }
    }

    results
}

/// Runs detect on every available cleaner while invoking `on_progress` after
/// each cleaner finishes with `(cleaner_name, completed_count, total_available, measured_total_bytes)`.
/// Shares the exact single `is_available` pass, `rayon` parallel iteration,
/// `counts_toward_total` exclusion (`hints`), and per-cleaner panic isolation
/// with [`detect_all`].
pub fn detect_all_with_progress<F>(
    cleaners: &[Box<dyn Cleaner>],
    on_progress: F,
) -> (Vec<ScanResult>, Vec<usize>)
where
    F: Fn(&str, usize, usize, u64) + Sync,
{
    // The one `is_available` pass per call: detect_all owns it and returns the
    // indices, so no caller ever re-filters.
    let available = available_cleaners(cleaners);
    let results = detect_selected_with_progress(cleaners, &available, on_progress);
    (results, available)
}

/// Shared preamble of `run_scan` and `run_scan_json`: the risks map and the
/// denied-paths probe. `available` comes from [`detect_all`]'s single
/// `is_available` pass — one pass per call feeds both the scan and this map.
fn scan_preamble(
    cleaners: &[Box<dyn Cleaner>],
    available: &[usize],
    home: &std::path::Path,
) -> (
    std::collections::HashMap<&'static str, Risk>,
    Vec<&'static str>,
) {
    // Same classification as `--yes` and the TUI, shown per row.
    let risks: std::collections::HashMap<&'static str, Risk> = available
        .iter()
        .map(|&i| (cleaners[i].name(), cleaners[i].risk()))
        .collect();
    // Same probe as `doctor`: protected paths blocked by missing FDA.
    let denied = crate::doctor::denied_paths(home);
    (risks, denied)
}

pub fn run_scan(cleaners: &[Box<dyn Cleaner>], home: &std::path::Path) {
    let (results, available) = detect_all(cleaners);
    let (risks, denied) = scan_preamble(cleaners, &available, home);
    // Display rows: available cleaners only, sorted by size — derived from
    // the one `available` pass, never a second availability filter.
    let mut rows: Vec<ScanResult> = available.iter().map(|&i| results[i].clone()).collect();
    sort_by_size(&mut rows);

    let mut table = Table::new();
    if crate::format::use_unicode() {
        table.load_style(UTF8_FULL);
    } else {
        table.load_style(ASCII_FULL);
    }
    table.set_header(vec!["Category", "Size", "Status", "Risk", "Target"]);

    let mut total: u64 = 0;
    let mut unavailable: usize = 0;

    for r in &rows {
        let (size, status, counted) = status_columns(r);
        if let Some(b) = counted {
            if counts_toward_total(r) {
                total += b;
            }
        }
        if matches!(r.status, ScanStatus::Unavailable) {
            unavailable += 1;
        }
        let risk = risks.get(r.name).map(|risk| risk.label()).unwrap_or("-");
        let target = r.primary_target.as_deref().unwrap_or("-");
        table.add_row(vec![r.name, &size, status, risk, target]);
    }

    println!("{table}");

    if total > 0 {
        println!("\nTotal reclaimable: {}", format_bytes(total));
    }

    // One note line when the hints row was displayed as Pruneable: its size
    // overlaps the app-support / library-caches rows and the 100 MB log
    // threshold keeps small log dirs out of the library-logs row.
    let hints_row_shown = rows
        .iter()
        .any(|r| r.name == "hints" && matches!(r.status, ScanStatus::Pruneable(_)));
    if hints_row_shown {
        println!("\n{HINTS_OVERLAP_NOTE}");
    }

    // One note line when both rows that can claim the same manifest-paired
    // node_modules are Pruneable: the bytes may be counted twice in the
    // total above. Cleaning either row first makes the other a no-op.
    let overlap_pair_shown = ["project-artifacts", "retention"].iter().all(|want| {
        rows.iter()
            .any(|r| r.name == *want && matches!(r.status, ScanStatus::Pruneable(_)))
    });
    if overlap_pair_shown {
        println!("\n{NODE_MODULES_OVERLAP_NOTE}");
    }

    if unavailable > 0 {
        println!(
            "\n{unavailable} target(s) unavailable (could not be measured); excluded from the total."
        );
        // Verbose-only: per-row causes. The default table stays byte-stable
        // for scripts that parse it; details ride --verbose like the Target
        // column's primary_target.
        if crate::context::is_verbose() {
            for line in unavailable_details(&rows) {
                println!("  - {line}");
            }
        }
    }

    if !denied.is_empty() {
        println!(
            "\n{} path(s) unreadable due to missing Full Disk Access; excluded from the total.",
            denied.len()
        );
        for rel in &denied {
            println!("  - ~/{rel}");
        }
        println!("Run `sasurahime doctor` for details.");
    }

    let notes: Vec<String> = available
        .iter()
        .filter_map(|&i| cleaners[i].advisory())
        .collect();
    if !notes.is_empty() {
        println!("\nNotes:");
        for note in notes {
            println!("{note}");
        }
    }
}

/// Assembles the machine-readable scan document for `cleaners`/`home` and
/// returns it as a string, with no print side effect. This is the exact
/// document [`run_scan_json`] prints: the same detect pass, the same
/// available-only rows sorted by size, the same hints-excluded total, the
/// same risks map and denied-paths probe. The GUI seam (PBI
/// 2026-12-04-02) takes the document from here; `scan --json` and the web
/// snapshot keep their own print/serve paths over the identical bytes.
pub fn build_scan_json_document(cleaners: &[Box<dyn Cleaner>], home: &std::path::Path) -> String {
    let (results, available) = detect_all(cleaners);
    let (risks, denied) = scan_preamble(cleaners, &available, home);
    // Same row selection as the table: available cleaners only, sorted by
    // size, from the one `available` pass.
    let mut rows: Vec<ScanResult> = available.iter().map(|&i| results[i].clone()).collect();
    sort_by_size(&mut rows);
    let total: u64 = rows
        .iter()
        .filter(|r| counts_toward_total(r))
        .filter_map(measured_bytes)
        .sum();
    scan_json_document(&rows, total, &risks, &denied)
}

/// Same document as [`build_scan_json_document`], but reports per-cleaner
/// completion through `on_progress` as detect finishes (cleaner name,
/// completed count, total available, measured bytes so far). The callback is
/// observation-only: for the same inputs the returned bytes are identical to
/// the no-callback builder (pinned by
/// `build_scan_json_document_with_progress_matches_plain_document`).
/// GUI scan uses this to narrate long runs; `scan --json` keeps the plain
/// builder so its output contract never depends on progress plumbing.
pub fn build_scan_json_document_with_progress<F>(
    cleaners: &[Box<dyn Cleaner>],
    home: &std::path::Path,
    on_progress: F,
) -> String
where
    F: Fn(&str, usize, usize, u64) + Sync,
{
    // Same single-`available` pass as `detect_all`: classify once, detect
    // the available set with the caller's callback, then assemble exactly
    // like the plain builder below.
    let available = available_cleaners(cleaners);
    let results = detect_selected_with_progress(cleaners, &available, on_progress);
    let (risks, denied) = scan_preamble(cleaners, &available, home);
    // Same row selection as the table: available cleaners only, sorted by
    // size, from the one `available` pass.
    let mut rows: Vec<ScanResult> = available.iter().map(|&i| results[i].clone()).collect();
    sort_by_size(&mut rows);
    let total: u64 = rows
        .iter()
        .filter(|r| counts_toward_total(r))
        .filter_map(measured_bytes)
        .sum();
    scan_json_document(&rows, total, &risks, &denied)
}

/// Machine-readable scan: prints one JSON document, no table, no hints and no
/// prompt. Used by `scan --json` for scripts and CI. The total excludes the
/// hints row (it overlaps the app-support / library-caches rows); the hints
/// entry keeps `size_bytes` and `estimable` so consumers sum it themselves.
/// A thin printer over [`build_scan_json_document`].
pub fn run_scan_json(cleaners: &[Box<dyn Cleaner>], home: &std::path::Path) {
    println!("{}", build_scan_json_document(cleaners, home));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(name: &'static str, status: ScanStatus) -> ScanResult {
        ScanResult::new(name, status)
    }

    fn names(v: &[ScanResult]) -> Vec<&'static str> {
        v.iter().map(|r| r.name).collect()
    }

    #[test]
    fn sort_by_size_puts_the_largest_first_and_sizeless_last() {
        let mut v = vec![
            r("small", ScanStatus::Pruneable(10)),
            r("gone", ScanStatus::NotFound),
            r("large", ScanStatus::Pruneable(1000)),
            r("clean", ScanStatus::Clean),
            r("zero", ScanStatus::Pruneable(0)),
        ];
        sort_by_size(&mut v);
        assert_eq!(names(&v), vec!["large", "small", "zero", "gone", "clean"]);
    }

    #[test]
    fn sort_by_size_keeps_registration_order_for_equal_sizes() {
        let mut v = vec![
            r("first", ScanStatus::NotFound),
            r("second", ScanStatus::Clean),
            r("third", ScanStatus::NotFound),
        ];
        sort_by_size(&mut v);
        assert_eq!(names(&v), vec!["first", "second", "third"]);
    }

    #[test]
    fn sort_by_size_treats_unavailable_as_sizeless() {
        let mut v = vec![
            r("failed", ScanStatus::Unavailable),
            r("small", ScanStatus::Pruneable(10)),
            r("clean", ScanStatus::Clean),
        ];
        sort_by_size(&mut v);
        assert_eq!(names(&v), vec!["small", "failed", "clean"]);
    }

    #[test]
    fn status_columns_unavailable_is_excluded_from_total() {
        let (size, status, counted) = status_columns(&r("failed", ScanStatus::Unavailable));
        assert_eq!(status, "unavailable");
        assert_eq!(size, "-");
        assert_eq!(counted, None, "unavailable must not count toward the total");
    }

    #[test]
    fn status_columns_unknown_is_excluded_from_total() {
        let (size, status, counted) = status_columns(&r("docker", ScanStatus::Unknown));
        assert_eq!(status, "unknown");
        assert_eq!(size, "-");
        assert_eq!(counted, None, "unknown must not count toward the total");
    }

    #[test]
    fn scan_json_entries_shape_and_estimable_flag() {
        let results = vec![
            r("uv", ScanStatus::Pruneable(1234)),
            r("docker", ScanStatus::Unknown),
            r("gone", ScanStatus::NotFound),
            r("failed", ScanStatus::Unavailable),
        ];
        let mut risks = std::collections::HashMap::new();
        risks.insert("uv", Risk::Safe);
        risks.insert("docker", Risk::Moderate);
        let doc = scan_json_document(&results, 1234, &risks, &[]);
        let parsed: serde_json::Value = serde_json::from_str(&doc).expect("valid JSON");
        let entries = parsed["targets"].as_array().unwrap();
        assert_eq!(entries.len(), 4);
        let uv = &entries[0];
        assert_eq!(uv["name"], "uv");
        assert_eq!(uv["size_bytes"], 1234);
        assert_eq!(uv["status"], "pruneable");
        assert_eq!(uv["risk"], "Safe");
        assert_eq!(uv["estimable"], true);
        let docker = &entries[1];
        assert!(docker["size_bytes"].is_null());
        assert_eq!(docker["status"], "unknown");
        assert_eq!(docker["risk"], "Moderate");
        assert_eq!(docker["estimable"], false);
        assert_eq!(entries[2]["status"], "not found");
        assert_eq!(entries[3]["status"], "unavailable");
    }

    #[test]
    fn measured_bytes_is_none_for_every_non_pruneable_status() {
        // The JSON size_bytes/estimable pair derives from this one decision:
        // a non-Pruneable row must measure None so the JSON row carries
        // size_bytes == null and estimable == false — the pair cannot split
        // (the schema check in tests/scan.rs pins the same contract on the
        // document level).
        assert_eq!(measured_bytes(&r("gone", ScanStatus::NotFound)), None);
        assert_eq!(measured_bytes(&r("done", ScanStatus::Clean)), None);
        assert_eq!(measured_bytes(&r("failed", ScanStatus::Unavailable)), None);
        assert_eq!(measured_bytes(&r("docker", ScanStatus::Unknown)), None);
        assert_eq!(measured_bytes(&r("uv", ScanStatus::Pruneable(7))), Some(7));
    }

    #[test]
    fn scan_json_document_is_valid_and_counts_total() {
        let results = vec![
            r("uv", ScanStatus::Pruneable(100)),
            r("docker", ScanStatus::Unknown),
        ];
        let total: u64 = results
            .iter()
            .filter_map(|r| match r.status {
                ScanStatus::Pruneable(b) => Some(b),
                _ => None,
            })
            .sum();
        let mut risks = std::collections::HashMap::new();
        risks.insert("uv", Risk::Safe);
        risks.insert("docker", Risk::Moderate);
        let doc = scan_json_document(&results, total, &risks, &[]);
        let parsed: serde_json::Value = serde_json::from_str(&doc).expect("valid JSON");
        assert_eq!(parsed["total_reclaimable_bytes"], 100);
        assert_eq!(parsed["targets"].as_array().unwrap().len(), 2);
        assert_eq!(parsed["targets"][1]["status"], "unknown");
        assert_eq!(parsed["targets"][0]["risk"], "Safe");
        assert_eq!(parsed["targets"][1]["risk"], "Moderate");
    }

    #[test]
    fn scan_json_reason_key_appears_only_when_set() {
        let with_reason = ScanResult::new("mise", ScanStatus::Unavailable)
            .with_reason("mise command failed or timed out");
        let without = ScanResult::new("uv", ScanStatus::Pruneable(10));
        let mut risks = std::collections::HashMap::new();
        risks.insert("mise", Risk::Moderate);
        risks.insert("uv", Risk::Safe);
        let doc = scan_json_document(&[with_reason, without], 10, &risks, &[]);
        // Byte check on the raw document: exactly one reason key (the mise
        // row), so reason-less rows — and existing golden documents — stay
        // byte-identical.
        assert_eq!(
            doc.matches("\"reason\"").count(),
            1,
            "only the reason-carrying row may gain a key:\n{doc}"
        );
        let parsed: serde_json::Value = serde_json::from_str(&doc).expect("valid JSON");
        let targets = parsed["targets"].as_array().unwrap();
        assert_eq!(
            targets[0]["reason"], "mise command failed or timed out",
            "reason rides the row that carries it"
        );
        assert!(
            targets[1].get("reason").is_none(),
            "reason-less rows serialize exactly as before"
        );
    }

    #[test]
    fn unavailable_details_lists_only_reason_carrying_rows() {
        let rows = vec![
            ScanResult::new("mise", ScanStatus::Unavailable)
                .with_reason("mise command failed or timed out"),
            ScanResult::new("uv", ScanStatus::Pruneable(10)),
            ScanResult::new("docker", ScanStatus::Unknown),
        ];
        assert_eq!(
            unavailable_details(&rows),
            vec!["mise: mise command failed or timed out"]
        );
        assert!(unavailable_details(&[]).is_empty());
    }

    #[test]
    fn build_scan_json_document_is_exactly_what_run_scan_json_prints() {
        // The GUI seam contract (PBI 2026-12-04-02): the document-building
        // function returns, with no print side effect, the same bytes
        // `run_scan_json` prints for the same input. The expected side is
        // assembled here from the pipeline primitives run_scan_json
        // documents (detect pass -> available-only rows -> size sort ->
        // hints-excluded total -> preamble risks/denied), so a drift in the
        // builder's composition goes red.
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaners: Vec<Box<dyn Cleaner>> = vec![
            Box::new(StubCleaner {
                name: "uv",
                status: ScanStatus::Pruneable(1234),
                available: true,
            }),
            Box::new(StubCleaner {
                name: "hints",
                status: ScanStatus::Pruneable(9999),
                available: true,
            }),
            Box::new(StubCleaner {
                name: "docker",
                status: ScanStatus::Unknown,
                available: true,
            }),
            Box::new(StubCleaner {
                name: "hidden",
                status: ScanStatus::Pruneable(500),
                available: false,
            }),
        ];
        let built = build_scan_json_document(&cleaners, tmp.path());

        let (results, available) = detect_all(&cleaners);
        let (risks, denied) = scan_preamble(&cleaners, &available, tmp.path());
        let mut rows: Vec<ScanResult> = available.iter().map(|&i| results[i].clone()).collect();
        sort_by_size(&mut rows);
        let total: u64 = rows
            .iter()
            .filter(|r| counts_toward_total(r))
            .filter_map(measured_bytes)
            .sum();
        let expected = scan_json_document(&rows, total, &risks, &denied);
        assert_eq!(built, expected);

        // The print side of the equality cannot surface as behavior
        // (println! writes to the process stdout, which an in-process test
        // cannot capture), so it is pinned on the definition: run_scan_json
        // must stay the thin printer over the builder, never re-assembling
        // the document itself.
        let src = include_str!("scanner.rs");
        let def_start = src
            .find("pub fn run_scan_json(")
            .expect("run_scan_json must stay the printer over the scan document");
        let body_end = src[def_start..]
            .find("\n}")
            .map(|i| def_start + i)
            .unwrap_or(src.len());
        let body = &src[def_start..body_end];
        let builder_call = ["build_scan_json_document", "(cleaners, home)"].concat();
        assert!(
            body.contains("println!") && body.contains(&builder_call),
            "run_scan_json must print exactly build_scan_json_document(cleaners, home)"
        );
        assert!(
            !body.contains("detect_all") && !body.contains("scan_preamble"),
            "run_scan_json must not re-assemble the document outside the builder"
        );
    }

    #[test]
    fn build_scan_json_document_with_progress_matches_plain_document() {
        // The with-progress variant must emit byte-identical JSON: the
        // callback is observation-only and must never change document content.
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaners: Vec<Box<dyn Cleaner>> = vec![
            Box::new(StubCleaner {
                name: "uv",
                status: ScanStatus::Pruneable(1234),
                available: true,
            }),
            Box::new(StubCleaner {
                name: "docker",
                status: ScanStatus::Unknown,
                available: true,
            }),
            Box::new(StubCleaner {
                name: "hidden",
                status: ScanStatus::Pruneable(500),
                available: false,
            }),
        ];
        let plain = build_scan_json_document(&cleaners, tmp.path());
        let with_cb =
            build_scan_json_document_with_progress(&cleaners, tmp.path(), |_, _, _, _| {});
        assert_eq!(with_cb, plain);
    }

    #[test]
    fn scan_progress_callback_reports_each_available_cleaner_once() {
        // rayon runs detect in parallel, so arrival order is nondeterministic:
        // assert set membership and monotonic counts, never order.
        use std::sync::Mutex;
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaners: Vec<Box<dyn Cleaner>> = vec![
            Box::new(StubCleaner {
                name: "uv",
                status: ScanStatus::Pruneable(1234),
                available: true,
            }),
            Box::new(StubCleaner {
                name: "docker",
                status: ScanStatus::Unknown,
                available: true,
            }),
            Box::new(StubCleaner {
                name: "mise",
                status: ScanStatus::Clean,
                available: true,
            }),
            Box::new(StubCleaner {
                name: "hidden",
                status: ScanStatus::Pruneable(500),
                available: false,
            }),
        ];
        let seen = Mutex::new(Vec::new());
        build_scan_json_document_with_progress(&cleaners, tmp.path(), |name, done, total, _| {
            seen.lock().unwrap().push((name.to_string(), done, total));
        });
        let mut seen = seen.into_inner().unwrap();
        seen.sort();
        let names: Vec<&str> = seen.iter().map(|(n, _, _)| n.as_str()).collect();
        assert_eq!(names, vec!["docker", "mise", "uv"]);
        let mut dones: Vec<usize> = seen.iter().map(|(_, d, _)| *d).collect();
        dones.sort_unstable();
        assert_eq!(dones, vec![1, 2, 3]);
        assert!(seen.iter().all(|(_, _, t)| *t == 3));
    }

    #[test]
    fn status_columns_pruneable_counts_toward_total() {
        let (size, status, counted) = status_columns(&r("uv", ScanStatus::Pruneable(1234)));
        assert_eq!(status, "pruneable");
        assert_eq!(counted, Some(1234));
        assert!(!size.is_empty());
    }

    #[test]
    fn the_hints_row_is_displayed_but_never_counted_toward_the_total() {
        // Same "display but don't count" shape as the Unavailable / Unknown
        // counted=None precedent, keyed on the row name instead of the
        // status: the hints row overlaps the app-support / library-caches
        // rows (the same dirs are counted in both), so the total must not
        // sum it. The name is hardcoded on purpose (PBI-83: 1 cleaner = 1
        // name) — a PR that renames the hints row goes red here. The name
        // does not shadow the status-level counting of the other rows.
        assert!(
            !counts_toward_total(&r("hints", ScanStatus::Pruneable(65 * 1024 * 1024))),
            "the hints row must be excluded from the total"
        );
        assert!(
            counts_toward_total(&r("app-support", ScanStatus::Pruneable(1))),
            "the app-support row still counts toward the total"
        );
        assert!(
            counts_toward_total(&r("uv", ScanStatus::NotFound)),
            "the name filter must not shadow the status-level counting"
        );
    }

    /// Tiny stub cleaner for `detect_all`: fixed name, detect status, and
    /// availability. `clean` is a no-op.
    struct StubCleaner {
        name: &'static str,
        status: ScanStatus,
        available: bool,
    }

    impl Cleaner for StubCleaner {
        fn name(&self) -> &'static str {
            self.name
        }
        fn detect(&self) -> ScanResult {
            ScanResult::new(self.name, self.status.clone())
        }
        fn clean(
            &self,
            _dry_run: bool,
            _reporter: &dyn crate::progress::ProgressReporter,
            _opts: &crate::cleaner::CleanOptions,
        ) -> anyhow::Result<crate::cleaner::CleanResult> {
            Ok(crate::cleaner::CleanResult::empty(self.name))
        }
        fn is_available(&self) -> bool {
            self.available
        }
    }

    #[test]
    fn detect_all_preserves_cleaner_order_and_names() {
        // 100 B then 300 B on purpose: not size-descending, so the assertion
        // locks registration order (detect_all must not sort).
        let cleaners: Vec<Box<dyn Cleaner>> = vec![
            Box::new(StubCleaner {
                name: "alpha",
                status: ScanStatus::Pruneable(100),
                available: true,
            }),
            Box::new(StubCleaner {
                name: "beta",
                status: ScanStatus::Pruneable(300),
                available: true,
            }),
            Box::new(StubCleaner {
                name: "gamma",
                status: ScanStatus::NotFound,
                available: false,
            }),
        ];
        let (results, available) = detect_all(&cleaners);
        assert_eq!(names(&results), vec!["alpha", "beta", "gamma"]);
        assert_eq!(results[0].bytes_for_test(), 100);
        assert_eq!(results[1].bytes_for_test(), 300);
        assert!(
            matches!(results[2].status, ScanStatus::NotFound),
            "unavailable cleaner keeps its NotFound placeholder so results stay index-aligned"
        );
        assert_eq!(
            available,
            vec![0usize, 1],
            "the single is_available pass lists exactly the available cleaners"
        );
    }

    /// A cleaner whose detect() panics: the scanner must contain the blast
    /// radius per cleaner, not propagate it to the whole preamble.
    struct PanickingCleaner(&'static str);

    impl Cleaner for PanickingCleaner {
        fn name(&self) -> &'static str {
            self.0
        }
        fn detect(&self) -> ScanResult {
            panic!("detect exploded");
        }
        fn clean(
            &self,
            _dry_run: bool,
            _reporter: &dyn crate::progress::ProgressReporter,
            _opts: &crate::cleaner::CleanOptions,
        ) -> anyhow::Result<crate::cleaner::CleanResult> {
            Ok(crate::cleaner::CleanResult::empty(self.0))
        }
    }

    #[test]
    fn detect_all_isolates_a_panicking_detect() {
        let cleaners: Vec<Box<dyn Cleaner>> = vec![
            Box::new(StubCleaner {
                name: "ok",
                status: ScanStatus::Pruneable(42),
                available: true,
            }),
            Box::new(PanickingCleaner("boom")),
        ];
        let (results, available) = detect_all(&cleaners);
        assert_eq!(names(&results), vec!["ok", "boom"]);
        assert_eq!(results[0].bytes_for_test(), 42);
        assert!(
            matches!(results[1].status, ScanStatus::NotFound),
            "a panicking detect must be isolated as NotFound, got: {:?}",
            results[1].status
        );
        assert_eq!(
            available,
            vec![0usize, 1],
            "the panicking cleaner was available; the single is_available pass must list it"
        );
    }

    /// Counts `is_available` calls so the single-pass unification is
    /// observable through run_scan: one call, one pass.
    struct CountingAvailability {
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Cleaner for CountingAvailability {
        fn name(&self) -> &'static str {
            "counting"
        }
        fn detect(&self) -> ScanResult {
            ScanResult::new("counting", ScanStatus::Pruneable(10))
        }
        fn clean(
            &self,
            _dry_run: bool,
            _reporter: &dyn crate::progress::ProgressReporter,
            _opts: &crate::cleaner::CleanOptions,
        ) -> anyhow::Result<crate::cleaner::CleanResult> {
            Ok(crate::cleaner::CleanResult::empty("counting"))
        }
        fn is_available(&self) -> bool {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            true
        }
    }

    #[test]
    fn run_scan_evaluates_is_available_once_per_call() {
        use std::sync::Arc;
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cleaners: Vec<Box<dyn Cleaner>> = vec![Box::new(CountingAvailability {
            calls: Arc::clone(&calls),
        })];
        run_scan(&cleaners, std::path::Path::new("/"));
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "is_available must be evaluated in exactly one pass per run_scan call"
        );
    }

    #[test]
    fn detect_all_with_progress_reports_available_cleaners_and_measured_bytes() {
        use std::sync::{Arc, Mutex};
        type ProgressEvent = (String, usize, usize, u64);
        let events: Arc<Mutex<Vec<ProgressEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let events_cb = Arc::clone(&events);
        let cleaners: Vec<Box<dyn Cleaner>> = vec![
            Box::new(StubCleaner {
                name: "alpha",
                status: ScanStatus::Pruneable(100),
                available: true,
            }),
            Box::new(StubCleaner {
                name: "hints",
                status: ScanStatus::Pruneable(9999),
                available: true,
            }),
            Box::new(StubCleaner {
                name: "hidden",
                status: ScanStatus::Pruneable(500),
                available: false,
            }),
        ];
        let (_results, available) =
            detect_all_with_progress(&cleaners, |name, done, total, bytes| {
                events_cb
                    .lock()
                    .unwrap()
                    .push((name.to_string(), done, total, bytes));
            });
        assert_eq!(available, vec![0, 1]);
        let recorded = events.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        let mut dones: Vec<usize> = recorded.iter().map(|e| e.1).collect();
        dones.sort();
        assert_eq!(dones, vec![1, 2]);
        assert!(recorded.iter().all(|e| e.2 == 2));
        // hints is excluded from measured_total_bytes via counts_toward_total
        assert_eq!(recorded.iter().map(|e| e.3).max(), Some(100));
    }
}
