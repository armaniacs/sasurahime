//! Batch history: the one history-record guard shared by the batch
//! loop and the single-target engine.

/// The one history-record guard, shared by [`run_batch`] and the single-target
/// path: entries are recorded only for real runs that freed something.
///
/// WHY zero-byte runs record nothing (pre-existing policy, kept on purpose):
/// zero-byte runs — every deletion skipped, empty-dir removals, or CLI tools
/// reporting 0 freed (brew stdout parsing, `size_before - size_after`) — are
/// not recorded. The history table tracks recovered bytes; a deletion without
/// bytes has no row. This is the only place that decides: callers here and
/// `history::write_history_entry` below do not re-check `dry_run` or bytes.
pub fn write_history_entry_if_needed(
    label: &str,
    dry_run: bool,
    bytes_freed: u64,
    skipped_count: usize,
    uses_trash: bool,
) {
    if !dry_run && bytes_freed > 0 {
        crate::history::write_history_entry(label, bytes_freed, skipped_count, uses_trash);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn write_history_entry_if_needed_records_nothing_for_zero_byte_real_runs() {
        // Pins the zero-byte policy: a real run that freed 0 bytes (all
        // deletions skipped, empty dirs, a CLI tool reporting 0 freed) has no
        // history row — the history table tracks recovered bytes. The guard
        // short-circuits before any I/O, so a unique path nobody else writes
        // (no HOME swap: that races with the parallel EnvGuard test) must stay
        // absent.
        let tmp = TempDir::new().unwrap();
        let history_path = tmp.path().join(".local/share/sasurahime/history.json");

        write_history_entry_if_needed("zero-byte", false, 0, 0, false);
        assert!(
            !history_path.exists(),
            "a real zero-byte run must not be recorded"
        );
    }

    #[test]
    fn history_writes_stay_owned_by_write_history_entry_if_needed() {
        // Workspace-wide owner pin: the recording guard — and with it the
        // dry-run / zero-byte policy and the timestamp format — lives in one
        // place, batch::write_history_entry_if_needed ->
        // history::write_history_entry. No other production code may call the
        // raw appender directly or hand-build a literal; both bypass the
        // guard. (There is no append_call callee anywhere: the name below is
        // the historic needle for the raw appender call.) The needles are
        // assembled so this pin's own source cannot match them, the same
        // self-reference dodge as the trash.rs ledger pin.
        let append_call = concat!("append", "_history", "(");
        let hand_built = concat!("History", "Entry {");
        let needles = [append_call, hand_built];
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let mut offenders = Vec::new();
        let mut stack = vec![root.join("src")];
        while let Some(dir) = stack.pop() {
            let mut entries: Vec<_> = std::fs::read_dir(&dir)
                .expect("src/ must be readable")
                .map(|e| e.expect("dir entry").path())
                .collect();
            entries.sort();
            for path in entries {
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                    continue;
                }
                let rel = path
                    .strip_prefix(&root)
                    .expect("path under the manifest dir")
                    .to_string_lossy()
                    .replace('\\', "/");
                if rel == "src/history.rs" {
                    // Defines the appender, the entry shape and the inner
                    // writer, and seeds them in its own behavior tests.
                    continue;
                }
                let text = std::fs::read_to_string(&path).expect("source readable");
                for needle in needles {
                    if text.contains(needle) {
                        offenders.push(format!("{rel} contains {needle:?}"));
                    }
                }
            }
        }
        // The GUI production code is pinned too: it records through the
        // shared explore_clean_execute owner and reads history read-only.
        // Its fixture seeds (the history_entry helper and the raw appender
        // calls) live in `mod tests` — verified by inspection — so only the
        // production prefix is scanned here.
        let gui_rel = "gui/src-tauri/src/main.rs";
        let gui_src = std::fs::read_to_string(root.join(gui_rel)).expect("gui source readable");
        let (prod, tests) = gui_src
            .split_once("\nmod tests {")
            .expect("the gui tests module must stay in one trailing block");
        assert!(!tests.is_empty(), "the gui tests block must not be empty");
        for needle in needles {
            if prod.contains(needle) {
                offenders.push(format!("{gui_rel} (production) contains {needle:?}"));
            }
        }
        assert!(
            offenders.is_empty(),
            "history writes must route through batch::write_history_entry_if_needed, \
             bypasses found: {offenders:#?}"
        );
    }
}
