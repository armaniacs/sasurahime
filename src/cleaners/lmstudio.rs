//! `lmstudio` cleaner (PBI 2026-12-06-04): LM Studio's regenerable bulk
//! under `~/.lmstudio`.
//!
//! Partial by default: `extensions/`, `models/` and `.internal/` are the
//! only allowlisted candidates (the tool re-downloads or rebuilds them);
//! `conversations/`, `settings.json` and everything else is protected and
//! matches no shape. The full wipe (the whole `~/.lmstudio` root,
//! protected entries included) runs only with the explicit
//! [`FULL_WIPE_CONFIRMATION_ID`] approval — the Web UI
//! [`Cleaner::web_confirmations`] offers it only when the selection covers
//! every current candidate, and the interactive path asks once with a
//! default-no confirm. A bare approval without the full selection is a
//! partial clean (fail-closed against approval-only escalation).
//!
//! Running-process guard (the quit-vs-skip split the PBI pins): unlike
//! app-support — which quits a running app and relaunches it — this
//! cleaner never quits anything. [`RunningState::Running`] and
//! [`RunningState::Unknown`] (pgrep missing / spawn failure) are both
//! fail-closed skips (the `zed-agents` shape): the deletion never happens
//! under a live or unconfirmable LM Studio. The probe names follow the
//! vetted hint entry (`hint/apps.rs`: process name `LM Studio`); only the
//! probe is shared — the quit half stays the hints cleaner's own.
//!
//! Fail-closed gate (the `app_support::resolve_allowed` precedent): the
//! only way to obtain a deletable path is [`resolve_allowed`], which
//! admits the bare allowlist names verbatim and refuses symlinks at every
//! component, non-directory leaves and paths outside the root. Selection
//! ids are the same bare names and are re-resolved here — never trusted
//! as paths (B10).

use crate::cleaner::{
    running_state_for, CleanOptions, CleanResult, Cleaner, ConfirmationRequirement, ProcessName,
    RunningState, ScanResult, ScanStatus, SelectableItem, SkipCause, SkippedEntry,
};
use crate::command::CommandRunner;
use crate::format::{dir_size, format_bytes};
use crate::progress::ProgressReporter;
use crate::prompt::PromptPort;
use anyhow::Result;
use std::fs;
use std::path::{Component, Path, PathBuf};

const NAME: &str = "lmstudio";

/// The web-confirmation id that unlocks the full wipe. Offered only when
/// the selection covers every current candidate; honoured only together
/// with that full selection.
pub const FULL_WIPE_CONFIRMATION_ID: &str = "lmstudio_full_wipe";

/// The allowlist: the only names under `~/.lmstudio` that may become
/// deletion candidates. Everything else — `conversations/`,
/// `settings.json`, and whatever LM Studio adds tomorrow — is protected.
pub const CANDIDATES: &[&str] = &["extensions", "models", ".internal"];

/// The processes proving LM Studio live: the app binary's exact name
/// (the vetted hint entry's process name) plus the full-command-line
/// substring for launcher-wrapped starts. ANY match — or a failed probe —
/// holds the target.
pub const LMSTUDIO_PROCESSES: &[ProcessName<'static>] = &[
    ProcessName::Exact("LM Studio"),
    ProcessName::LineContains("LM Studio"),
];

// ── the fail-closed gate ──

/// Why a path was refused by the fail-closed gate.
#[derive(Debug, PartialEq, Eq)]
pub enum GuardError {
    NotAllowed,
    NotFound,
    Symlink,
    NotDirectory,
    Unreadable,
    OutsideBase,
}

impl std::fmt::Display for GuardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            GuardError::NotAllowed => "path is not in the lmstudio allowlist",
            GuardError::NotFound => "path does not exist",
            GuardError::Symlink => "path contains a symbolic link",
            GuardError::NotDirectory => "path is not a directory",
            GuardError::Unreadable => "path is not readable",
            GuardError::OutsideBase => "path resolves outside ~/.lmstudio",
        };
        f.write_str(s)
    }
}

/// The only way to obtain a deletable candidate path. `name` must equal
/// one of [`CANDIDATES`] verbatim — no nesting, no traversal — and no
/// component below the root may be a symlink.
///
/// Mirrors `app_support::resolve_allowed` (verbatim-name allowlist plus
/// the per-component symlink walk with typed refusals); the seam's
/// HOME-anchored check runs behind it for every deletion, so the two
/// inspections are a harmless fail-closed double gate, not drift.
pub fn resolve_allowed(root: &Path, name: &str) -> Result<PathBuf, GuardError> {
    if !CANDIDATES.contains(&name) {
        return Err(GuardError::NotAllowed);
    }
    let rel = Path::new(name);
    if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(GuardError::NotAllowed);
    }
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        cur.push(comp);
        let meta = match fs::symlink_metadata(&cur) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(GuardError::NotFound),
            Err(_) => return Err(GuardError::Unreadable),
        };
        if meta.file_type().is_symlink() {
            return Err(GuardError::Symlink);
        }
        if !meta.is_dir() {
            return Err(GuardError::NotDirectory);
        }
    }
    let canonical_root = root.canonicalize().map_err(|_| GuardError::Unreadable)?;
    let canonical = cur.canonicalize().map_err(|_| GuardError::Unreadable)?;
    if !canonical.starts_with(&canonical_root) {
        return Err(GuardError::OutsideBase);
    }
    Ok(cur)
}

/// Resolves the `~/.lmstudio` root itself for the approved full wipe: the
/// root must be a real (non-symlink) directory resolving inside HOME.
fn resolve_root(home: &Path, root: &Path) -> Result<PathBuf, GuardError> {
    let meta = match fs::symlink_metadata(root) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(GuardError::NotFound),
        Err(_) => return Err(GuardError::Unreadable),
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(GuardError::Symlink);
    }
    let canonical_home = home.canonicalize().map_err(|_| GuardError::Unreadable)?;
    let canonical = root.canonicalize().map_err(|_| GuardError::Unreadable)?;
    if !canonical.starts_with(&canonical_home) {
        return Err(GuardError::OutsideBase);
    }
    Ok(canonical)
}

// ── candidates ──

/// One partial candidate: an allowlisted directory, re-resolved through
/// the gate at scan time (a symlinked leaf silently drops out).
#[derive(Debug, Clone)]
pub struct Candidate {
    /// The opaque selection id: the bare allowlist name (B10 — never a
    /// path), re-resolved by [`resolve_allowed`] at delete time.
    pub id: &'static str,
    /// Display path, never trusted for deletion.
    pub path: PathBuf,
    pub size: u64,
}

fn scan_candidates(root: &Path) -> Vec<Candidate> {
    let mut out = Vec::new();
    for name in CANDIDATES {
        let Ok(path) = resolve_allowed(root, name) else {
            continue;
        };
        let size = dir_size(&path);
        if size == 0 {
            continue;
        }
        out.push(Candidate {
            id: name,
            path,
            size,
        });
    }
    out.sort_by_key(|c| std::cmp::Reverse(c.size));
    out
}

// ── the cleaner ──

pub struct LmstudioCleaner {
    home: PathBuf,
    runner: Box<dyn CommandRunner>,
}

impl LmstudioCleaner {
    pub fn new(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self {
            home: home.to_path_buf(),
            runner,
        }
    }

    fn root(&self) -> PathBuf {
        self.home.join(".lmstudio")
    }

    /// The liveness probe, fresh on every call (measure-at-delete-time).
    /// Gated on the root existing so a non-installed LM Studio costs no
    /// probe.
    fn probe(&self) -> RunningState {
        if !self.root().exists() {
            return RunningState::Stopped;
        }
        running_state_for(LMSTUDIO_PROCESSES, self.runner.as_ref())
    }

    fn hold_reason(state: RunningState) -> String {
        match state {
            RunningState::Running => "LM Studio は実行中です（スキップされます）".to_string(),
            _ => "LM Studio の稼働確認ができませんでした（pgrep失敗：安全のためスキップします）"
                .to_string(),
        }
    }

    /// The deletion plan for resolved candidates: `(items, skip reasons)`.
    /// The full wipe rides the root itself (one seam item covering every
    /// entry, protected ones included); the partial path re-resolves every
    /// id through the gate (fail-closed against forged ids).
    fn plan(&self, ids: Option<&[String]>, full_wipe: bool) -> (Vec<(PathBuf, u64)>, Vec<String>) {
        let root = self.root();
        if full_wipe {
            match resolve_root(&self.home, &root) {
                Ok(path) => return (vec![(path.clone(), dir_size(&path))], vec![]),
                Err(e) => {
                    return (
                        vec![],
                        vec![format!("full wipe refused: {e} (nothing was deleted)")],
                    );
                }
            }
        }
        let cands = scan_candidates(&root);
        let selected: Vec<&Candidate> = match ids {
            Some(ids) => cands
                .iter()
                .filter(|c| ids.iter().any(|id| id == c.id))
                .collect(),
            None => cands.iter().collect(),
        };
        let mut items = Vec::new();
        let mut skips = Vec::new();
        for c in selected {
            match resolve_allowed(&root, c.id) {
                Ok(path) => items.push((path.clone(), dir_size(&path))),
                Err(e) => skips.push(format!("{}: {e} (skipped)", c.id)),
            }
        }
        (items, skips)
    }

    /// The interactive path: one multi-select over the partial candidates
    /// (all pre-selected — the partial plan is the default), plus a
    /// default-no confirm for the full wipe when everything is picked. The
    /// shared `multi_select_or_skip` ritual owns the non-TTY remedy and
    /// the empty-selection skip, so the clean never hangs on a hidden
    /// prompt.
    fn clean_with_mode(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        mode: crate::trash::TrashMode,
    ) -> Result<CleanResult> {
        let (items, skips) = self.plan(None, false);
        if dry_run {
            if items.is_empty() && skips.is_empty() {
                println!("[{NAME}] nothing to clean");
                return Ok(CleanResult::empty(NAME));
            }
            for (path, _) in &items {
                println!("  would remove: {} (partial)", path.display());
            }
            for reason in &skips {
                println!("  would skip: {reason}");
            }
            let mut result =
                crate::trash::planned_result(NAME, &items, mode == crate::trash::TrashMode::Trash);
            result.skipped = skips
                .into_iter()
                .map(|reason| SkippedEntry {
                    path: self.root(),
                    reason: SkipCause::Planned(reason),
                })
                .collect();
            return Ok(result);
        }
        if items.is_empty() {
            println!("[{NAME}] nothing to clean");
            let mut result = CleanResult::empty(NAME);
            result.skipped = skips
                .into_iter()
                .map(|reason| SkippedEntry {
                    path: self.root(),
                    reason: SkipCause::Planned(reason),
                })
                .collect();
            return Ok(result);
        }
        let labels: Vec<String> = items
            .iter()
            .map(|(path, size)| {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                format!(
                    "{name:<14} {:>10}  部分削除の候補(既定で選択)",
                    format_bytes(*size)
                )
            })
            .collect();
        let defaults = vec![true; items.len()];
        let Some(picked) =
            crate::prompt::multi_select_or_skip(NAME, reporter, None, &labels, &defaults)?
        else {
            return Ok(CleanResult::empty(NAME));
        };
        if picked.is_empty() {
            return Ok(CleanResult::empty(NAME));
        }
        let picked_items: Vec<(PathBuf, u64)> =
            picked.into_iter().map(|i| items[i].clone()).collect();
        // Everything picked: offer the full wipe (protected entries
        // included) behind one default-no confirm — the explicit approval
        // the BDD demands for 丸消し. Anything less stays partial.
        let full_wipe = picked_items.len() == items.len()
            && crate::prompt::TtyPrompt
                .confirm(
                    reporter,
                    "conversations と settings.json も含めて ~/.lmstudio 全体を削除しますか？ (丸消し)",
                )
                .unwrap_or(false);
        let (final_items, plan_skips) = if full_wipe {
            self.plan(None, true)
        } else {
            (picked_items, skips)
        };
        let mut result =
            crate::trash::delete_entries(NAME, self.runner.as_ref(), reporter, mode, &final_items);
        // The seam reports only its own skips; the plan's re-resolve
        // refusals ride along as reasoned skips.
        result
            .skipped
            .extend(plan_skips.into_iter().map(|reason| SkippedEntry {
                path: self.root(),
                reason: SkipCause::Reason(reason),
            }));
        println!("[{NAME}] total freed: {}", format_bytes(result.bytes_freed));
        Ok(result)
    }
}

impl Cleaner for LmstudioCleaner {
    fn name(&self) -> &'static str {
        NAME
    }

    /// Manual (never Safe): model and extension data is user-visible, so
    /// the target needs an explicit selection — never an unattended
    /// default. The `--yes`/`auto` runs skip it on the risk alone.
    fn risk(&self) -> crate::cleaner::Risk {
        crate::cleaner::Risk::Manual
    }

    /// False by design: the clean path never quits anything — a running
    /// or unconfirmable LM Studio is skipped, not quit. (The registry-
    /// driven unattended runs still exclude this target on its Manual
    /// risk.)
    fn quits_running_apps(&self) -> bool {
        false
    }

    /// Read-only sum of the partial candidates: 1 byte of candidates is
    /// Pruneable, no `~/.lmstudio` root is NotFound, candidates zero is
    /// Clean. A running LM Studio still scans (the hold applies at clean
    /// time, the zed-agents shape).
    fn detect(&self) -> ScanResult {
        let root = self.root();
        if !root.exists() {
            return ScanResult::new(NAME, ScanStatus::NotFound);
        }
        let total: u64 = scan_candidates(&root).iter().map(|c| c.size).sum();
        let mut r = ScanResult::new(
            NAME,
            if total > 0 {
                ScanStatus::Pruneable(total)
            } else {
                ScanStatus::Clean
            },
        );
        if crate::context::is_verbose() {
            r = r.with_target(root.to_string_lossy().to_string());
        }
        r
    }

    fn supports_item_selection(&self) -> bool {
        true
    }

    /// The partial candidates, all pre-selected (the partial plan is the
    /// default). Protected entries are never items. A held probe fails
    /// closed on the running flag with the hold warning, and unchecks the
    /// item — the clean path would skip it.
    fn selectable_items(&self) -> Result<Vec<SelectableItem>> {
        let root = self.root();
        if !root.exists() {
            return Ok(vec![]);
        }
        let state = self.probe();
        let held = !state.is_proven_stopped();
        Ok(scan_candidates(&root)
            .into_iter()
            .map(|c| SelectableItem {
                id: c.id.to_string(),
                label: c.id.to_string(),
                detail: Some(format!("{NAME}/{}", c.id)),
                size_bytes: Some(c.size),
                default_selected: !held,
                running: held,
                warning: held.then(|| Self::hold_reason(state)),
            })
            .collect())
    }

    /// The full-wipe confirmation, offered only when the selection covers
    /// every current candidate. Partial selections — and the whole-target
    /// path — need no confirmation (the partial plan is the safe
    /// default).
    fn web_confirmations(
        &self,
        selected_items: Option<&[String]>,
        _sub: Option<&str>,
    ) -> Vec<ConfirmationRequirement> {
        let Some(ids) = selected_items else {
            return vec![];
        };
        let cands = scan_candidates(&self.root());
        if cands.is_empty() || cands.iter().any(|c| !ids.iter().any(|id| id == c.id)) {
            return vec![];
        }
        vec![ConfirmationRequirement {
            id: FULL_WIPE_CONFIRMATION_ID.to_string(),
            target: NAME.to_string(),
            title: "LM Studio の完全削除確認".to_string(),
            message: "conversations（会話履歴）と settings.json（設定）を含む ~/.lmstudio 全体を削除します。この操作は元に戻せません。部分削除（会話・設定を残す）のみ行う場合はチェックを外してください。"
                .to_string(),
        }]
    }

    fn clean(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        opts: &CleanOptions,
    ) -> Result<CleanResult> {
        let root = self.root();
        if !root.exists() {
            return Ok(CleanResult::empty(NAME));
        }
        // Fail-closed liveness gate: Running and Unknown skip with a
        // reason before any prompt or deletion.
        let state = self.probe();
        if !state.is_proven_stopped() {
            let reason = Self::hold_reason(state);
            let cands = scan_candidates(&root);
            let held_paths: Vec<PathBuf> = match &opts.selected_items {
                Some(ids) => cands
                    .iter()
                    .filter(|c| ids.iter().any(|id| id == c.id))
                    .map(|c| c.path.clone())
                    .collect(),
                None => cands.iter().map(|c| c.path.clone()).collect(),
            };
            if dry_run {
                let mut result = crate::trash::planned_result(
                    NAME,
                    &[],
                    opts.trash_mode == crate::trash::TrashMode::Trash,
                );
                result.skipped = held_paths
                    .into_iter()
                    .map(|path| SkippedEntry {
                        path,
                        reason: SkipCause::Planned(reason.clone()),
                    })
                    .collect();
                if !result.skipped.is_empty() {
                    eprintln!("[{NAME}] {reason}");
                }
                return Ok(result);
            }
            let mut result = CleanResult::empty(NAME);
            result.skipped = held_paths
                .into_iter()
                .map(|path| SkippedEntry {
                    path,
                    reason: SkipCause::Reason(reason.clone()),
                })
                .collect();
            if !result.skipped.is_empty() {
                eprintln!("[{NAME}] {reason}");
            }
            return Ok(result);
        }
        if let Some(ref ids) = opts.selected_items {
            let full_wipe = opts
                .approved_confirmations
                .iter()
                .any(|id| id == FULL_WIPE_CONFIRMATION_ID);
            // The approval alone never widens the plan: only a full
            // candidate selection plus the approval becomes the full wipe.
            let cands = scan_candidates(&root);
            let covers_all =
                !cands.is_empty() && cands.iter().all(|c| ids.iter().any(|id| id == c.id));
            let (items, skips) = self.plan(Some(ids), full_wipe && covers_all);
            if dry_run {
                let mut result = crate::trash::planned_result(
                    NAME,
                    &items,
                    opts.trash_mode == crate::trash::TrashMode::Trash,
                );
                result.skipped = skips
                    .into_iter()
                    .map(|reason| SkippedEntry {
                        path: root.clone(),
                        reason: SkipCause::Planned(reason),
                    })
                    .collect();
                return Ok(result);
            }
            let mut result = crate::trash::delete_entries(
                NAME,
                self.runner.as_ref(),
                reporter,
                opts.trash_mode,
                &items,
            );
            result
                .skipped
                .extend(skips.into_iter().map(|reason| SkippedEntry {
                    path: root.clone(),
                    reason: SkipCause::Reason(reason),
                }));
            return Ok(result);
        }
        self.clean_with_mode(dry_run, reporter, opts.trash_mode)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cleaner::Cleaner;
    use crate::test_helpers::MockRunner;

    fn lmstudio_home(tmp: &tempfile::TempDir) -> PathBuf {
        let root = tmp.path().join(".lmstudio");
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn put(root: &Path, rel: &str, bytes: usize) -> PathBuf {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, vec![1u8; bytes]).unwrap();
        p
    }

    fn tree(root: &Path) {
        put(root, "extensions/ext-a/package.bin", 1024);
        put(root, "models/qwen/model.gguf", 1024);
        put(root, ".internal/cache.bin", 1024);
        put(root, "conversations/chat-1.json", 1024);
        fs::write(root.join("settings.json"), b"{}").unwrap();
    }

    fn stopped(tmp: &tempfile::TempDir) -> LmstudioCleaner {
        LmstudioCleaner::new(
            tmp.path(),
            Box::new(MockRunner::new().with_exit_code("pgrep", 1 << 8)),
        )
    }

    // ── allowlist: admit exactly the three candidates ──

    #[test]
    fn allowlist_names_are_bare_normal_components() {
        assert_eq!(CANDIDATES, &["extensions", "models", ".internal"]);
        for name in CANDIDATES {
            let comps: Vec<_> = Path::new(name).components().collect();
            assert_eq!(comps.len(), 1, "{name} must be a single component");
            assert!(matches!(comps[0], Component::Normal(_)));
        }
        let mut seen = std::collections::HashSet::new();
        for name in CANDIDATES {
            assert!(seen.insert(name), "duplicated candidate: {name}");
        }
    }

    #[test]
    fn resolve_allows_the_three_candidates() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = lmstudio_home(&tmp);
        tree(&root);
        for name in CANDIDATES {
            assert_eq!(
                resolve_allowed(&root, name),
                Ok(root.join(name)),
                "{name} must resolve"
            );
        }
    }

    #[test]
    fn resolve_rejects_protected_entries_and_traversal() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = lmstudio_home(&tmp);
        tree(&root);
        put(&root, "models.lock", 8);
        for rel in [
            "conversations",
            "conversations/chat-1.json",
            "settings.json",
            "models.lock",
            "extensions2",
            "models-backup",
            ".internal2",
            "extensions/models",
            "../settings.json",
            "models/../settings.json",
            "../../..",
            "/etc",
            "",
            ".",
            "./models",
            "models/",
        ] {
            assert_eq!(
                resolve_allowed(&root, rel),
                Err(GuardError::NotAllowed),
                "rel = {rel:?}"
            );
        }
    }

    #[test]
    fn resolve_rejects_symlinked_candidate_and_file_where_dir_expected() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = lmstudio_home(&tmp);
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("models")).unwrap();
        assert_eq!(resolve_allowed(&root, "models"), Err(GuardError::Symlink));

        let tmp = tempfile::TempDir::new().unwrap();
        let root = lmstudio_home(&tmp);
        fs::write(root.join("extensions"), b"x").unwrap();
        assert_eq!(
            resolve_allowed(&root, "extensions"),
            Err(GuardError::NotDirectory)
        );
    }

    #[test]
    fn resolve_reports_not_found_for_missing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = lmstudio_home(&tmp);
        assert_eq!(resolve_allowed(&root, "models"), Err(GuardError::NotFound));
    }

    // ── probe: Running and Unknown fail closed ──

    #[test]
    fn probe_is_stopped_without_the_root_and_never_probes() {
        let tmp = tempfile::TempDir::new().unwrap();
        let c = LmstudioCleaner::new(tmp.path(), Box::new(MockRunner::new()));
        assert_eq!(c.probe(), RunningState::Stopped);
    }

    #[test]
    fn probe_follows_pgrep_when_installed() {
        let tmp = tempfile::TempDir::new().unwrap();
        lmstudio_home(&tmp);
        let stopped = LmstudioCleaner::new(
            tmp.path(),
            Box::new(MockRunner::new().with_exit_code("pgrep", 1 << 8)),
        );
        assert_eq!(stopped.probe(), RunningState::Stopped);
        let running = LmstudioCleaner::new(
            tmp.path(),
            Box::new(MockRunner::new().with_success("pgrep")),
        );
        assert_eq!(running.probe(), RunningState::Running);
        let unknown = LmstudioCleaner::new(tmp.path(), Box::new(MockRunner::new()));
        assert_eq!(unknown.probe(), RunningState::Unknown);
    }

    // ── scan / detect / items ──

    #[test]
    fn scan_lists_exactly_the_existing_candidates_sorted_by_size() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = lmstudio_home(&tmp);
        put(&root, "extensions/a.bin", 4096);
        put(&root, "models/b.bin", 1024);
        // .internal missing: not a candidate, no error.
        let cands = scan_candidates(&root);
        let ids: Vec<&str> = cands.iter().map(|c| c.id).collect();
        assert_eq!(ids, vec!["extensions", "models"]);
        for c in &cands {
            assert!(c.size > 0);
        }
        assert!(cands[0].size >= cands[1].size);
    }

    #[test]
    fn scan_skips_empty_dirs_and_symlinked_leaves() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = lmstudio_home(&tmp);
        fs::create_dir_all(root.join("extensions")).unwrap();
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        put(&outside, "x.bin", 1024);
        std::os::unix::fs::symlink(outside.join("x.bin"), root.join("models")).unwrap_or(());
        fs::create_dir_all(root.join("models_real")).unwrap();
        // "models" is a symlinked file here: the gate refuses it.
        let cands = scan_candidates(&root);
        assert!(cands.is_empty(), "{cands:?}");
    }

    #[test]
    fn detect_transitions_not_found_clean_pruneable() {
        let tmp = tempfile::TempDir::new().unwrap();
        let c = stopped(&tmp);
        assert!(matches!(c.detect().status, ScanStatus::NotFound));

        lmstudio_home(&tmp);
        let c = stopped(&tmp);
        assert!(matches!(c.detect().status, ScanStatus::Clean));

        tree(&tmp.path().join(".lmstudio"));
        let c = stopped(&tmp);
        assert!(matches!(c.detect().status, ScanStatus::Pruneable(_)));
        assert_eq!(c.name(), "lmstudio");
        assert_eq!(c.risk(), crate::cleaner::Risk::Manual);
        assert!(!c.auto_clean_allowed());
        assert!(!c.quits_running_apps());
    }

    #[test]
    fn selectable_items_default_to_the_partial_plan() {
        let tmp = tempfile::TempDir::new().unwrap();
        tree(&lmstudio_home(&tmp));
        let items = stopped(&tmp).selectable_items().unwrap();
        assert_eq!(items.len(), 3);
        for item in &items {
            assert!(item.default_selected);
            assert!(!item.running);
            assert!(item.warning.is_none());
            assert_eq!(
                item.detail.as_deref(),
                Some(format!("lmstudio/{}", item.id).as_str())
            );
        }
    }

    // ── clean: partial, full wipe, holds ──

    fn permanent_selected(ids: Vec<&str>) -> CleanOptions {
        CleanOptions {
            selected_items: Some(ids.into_iter().map(|s| s.to_string()).collect()),
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        }
    }

    #[test]
    fn selected_clean_deletes_only_the_picked_candidates() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = lmstudio_home(&tmp);
        tree(&root);
        let r = stopped(&tmp)
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &permanent_selected(vec!["models"]),
            )
            .unwrap();
        assert!(r.bytes_freed > 0);
        assert!(!root.join("models").exists());
        assert!(root.join("extensions").exists());
        assert!(root.join("conversations").exists());
        assert!(root.join("settings.json").exists());
        assert!(r.skipped.is_empty());
    }

    #[test]
    fn selected_clean_refuses_forged_ids() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = lmstudio_home(&tmp);
        tree(&root);
        let before = dir_size(&root);
        for forged in [
            "conversations",
            "settings.json",
            "models/../../settings.json",
            "extensions/models",
            "",
            "lmstudio/models",
        ] {
            let r = stopped(&tmp)
                .clean(
                    false,
                    &crate::progress::DeepSuppressReporter,
                    &permanent_selected(vec![forged]),
                )
                .unwrap();
            assert_eq!(r.bytes_freed, 0, "forged id {forged:?} deletes nothing");
            assert!(r.skipped.is_empty(), "a forged id matches nothing at all");
        }
        assert_eq!(dir_size(&root), before, "nothing was deleted");
        assert!(root.join("models").exists());
    }

    #[test]
    fn full_wipe_deletes_the_root_only_with_approval_and_full_selection() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = lmstudio_home(&tmp);
        tree(&root);
        let all = permanent_selected(vec!["extensions", "models", ".internal"]);
        // Dry run without approval: the plan is partial, the protected
        // entries survive, and the plan never names them.
        let r = stopped(&tmp)
            .clean(true, &crate::progress::DeepSuppressReporter, &all)
            .unwrap();
        assert!(r.bytes_freed > 0);
        assert!(root.join("conversations").exists());
        assert!(root.join("settings.json").exists());

        // The approval upgrades the same selection to the full wipe.
        let mut approved = all;
        approved.approved_confirmations = vec![FULL_WIPE_CONFIRMATION_ID.to_string()];
        let r = stopped(&tmp)
            .clean(false, &crate::progress::DeepSuppressReporter, &approved)
            .unwrap();
        assert!(!root.exists(), "the approved full wipe removes the root");
        assert!(r.bytes_freed > 0);
    }

    #[test]
    fn running_or_unknown_clean_skips_with_a_reason() {
        for (runner, needle) in [
            (
                Box::new(MockRunner::new().with_success("pgrep")) as Box<dyn CommandRunner>,
                "実行中",
            ),
            (
                Box::new(MockRunner::new()) as Box<dyn CommandRunner>,
                "確認",
            ),
        ] {
            let tmp = tempfile::TempDir::new().unwrap();
            let root = lmstudio_home(&tmp);
            tree(&root);
            let c = LmstudioCleaner::new(tmp.path(), runner);
            let r = c
                .clean(
                    false,
                    &crate::progress::DeepSuppressReporter,
                    &permanent_selected(vec!["extensions", "models", ".internal"]),
                )
                .unwrap();
            assert_eq!(r.bytes_freed, 0);
            assert!(root.join("extensions").exists());
            assert!(!r.skipped.is_empty());
            assert!(
                r.skipped[0].reason.to_string().contains(needle),
                "got: {}",
                r.skipped[0].reason
            );
            assert_eq!(r.exit_code(), 1);
        }
    }

    #[test]
    fn whole_target_clean_holds_without_items_when_running() {
        // The interactive (no-items) path probes liveness itself: a live
        // or unconfirmable LM Studio holds every candidate, never reaches
        // the multi-select prompt, and deletes nothing.
        for (runner, needle) in [
            (
                Box::new(MockRunner::new().with_success("pgrep")) as Box<dyn CommandRunner>,
                "実行中",
            ),
            (
                Box::new(MockRunner::new()) as Box<dyn CommandRunner>,
                "確認",
            ),
        ] {
            let tmp = tempfile::TempDir::new().unwrap();
            let root = lmstudio_home(&tmp);
            tree(&root);
            let c = LmstudioCleaner::new(tmp.path(), runner);
            let r = c
                .clean(
                    false,
                    &crate::progress::DeepSuppressReporter,
                    &CleanOptions {
                        trash_mode: crate::trash::TrashMode::Permanent,
                        ..Default::default()
                    },
                )
                .unwrap();
            assert_eq!(r.bytes_freed, 0);
            assert!(root.join("extensions").exists());
            assert!(root.join("models").exists());
            assert!(!r.skipped.is_empty());
            assert!(
                r.skipped[0].reason.to_string().contains(needle),
                "got: {}",
                r.skipped[0].reason
            );
            assert_eq!(r.exit_code(), 1);
        }
    }

    #[test]
    fn web_confirmations_gate_the_full_wipe() {
        let tmp = tempfile::TempDir::new().unwrap();
        tree(&lmstudio_home(&tmp));
        let c = stopped(&tmp);
        assert!(c.web_confirmations(None, None).is_empty());
        assert!(c
            .web_confirmations(Some(&["models".to_string()]), None)
            .is_empty());
        let reqs = c.web_confirmations(
            Some(&[
                "extensions".to_string(),
                "models".to_string(),
                ".internal".to_string(),
            ]),
            None,
        );
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].id, FULL_WIPE_CONFIRMATION_ID);
        assert_eq!(reqs[0].target, "lmstudio");
    }

    #[test]
    fn clean_without_the_root_is_empty() {
        let tmp = tempfile::TempDir::new().unwrap();
        let c = stopped(&tmp);
        assert!(c.selectable_items().unwrap().is_empty());
        let r = c
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &permanent_selected(vec!["models"]),
            )
            .unwrap();
        assert_eq!(r.bytes_freed, 0);
        assert_eq!(r.exit_code(), 0);
    }
}
