//! Large Manual targets (PBI 2026-12-06-08): four heavyweight user-data
//! targets that share one numbered-UX engine but keep per-target judgment
//! in the [`TARGETS`] table rows.
//!
//! | target | root (under HOME) | allowlist | probe |
//! |---|---|---|
//! | `aerials` | `Library/Application Support/com.apple.idleassetsd` | `videos/` only | none |
//! | `claude-vm` | `.claude` | `vm_bundles/` only | `claude` |
//! | `code-webstorage` | `Library/Application Support/Code` | `WebStorage/` only | `Code` |
//! | `onnx-models` | `.cache/onnx` | `models/` only | none |
//!
//! 裁定 (where each target lives and why it is new, not an extension):
//! - `aerials/videos`: no existing cleaner scans the idleassetsd tree.
//! - `claude-vm`: the `ai-agents` cleaner owns `~/.claude` but its shapes
//!   never match `vm_bundles/` (no double count), and `ai-agents` is
//!   `Moderate` while this PBI demands `Manual` — so a new target, not a
//!   new agent row.
//! - `code-webstorage`: the `app-support` "VSCode caches" row owns
//!   `Code/`, but none of its subpaths is `WebStorage` (no double count),
//!   and the row shape cannot carry the per-item mtime/Pros-Cons numbered
//!   UX this PBI demands — so a new target, not a new subpath.
//! - `onnx-models`: scoped to `.cache/onnx/models/` so it never overlaps
//!   the `huggingface` (`~/.cache/huggingface`) or `library-caches`
//!   (`~/Library/Caches/ort.pyke.io`) model-adjacent coverage.
//! - `~/.lmstudio` full wipe: NOT a fifth target here — the `lmstudio`
//!   cleaner (PBI 2026-12-06-04) already owns the exclusive design (partial
//!   candidates plus the approval-gated full wipe behind
//!   `FULL_WIPE_CONFIRMATION_ID`). A second target over the same root
//!   would double-count it; the exclusivity is pinned by
//!   `tests/large_manual.rs` (`lmstudio_full_wipe_stays_exclusive`).
//!
//! Shared engine (the ONLY common code, per the PBI's scope fence):
//! numbered per-item listing (path/size/mtime/Pros-Cons/partial plan),
//! one-by-one decisions (nothing pre-selected), approval-gated batch
//! execution (`web_confirmations` + `approved_confirmations`), the
//! fail-closed [`RunningState`] liveness guard, and the Tier-2 `df` +
//! `pgrep` re-measurement note. Per-target judgment (allowlist, probe,
//! Pros/Cons wording, the aerials re-download reminder) stays in the row.
//!
//! Testability: the HOME root is constructor-injected (production: the
//! real HOME; tests: a tempdir). `df` and `pgrep` both ride the injected
//! [`CommandRunner`], so the Tier-2 re-measurement is mock-pinned, never a
//! real subprocess in tests.

use crate::cleaner::{
    running_state_for, CleanOptions, CleanResult, Cleaner, ConfirmationRequirement, ProcessName,
    RunningState, ScanResult, ScanStatus, SelectableItem, SkipCause, SkippedEntry,
};
use crate::command::CommandRunner;
use crate::format::{dir_size, format_bytes};
use crate::progress::ProgressReporter;
use anyhow::Result;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

/// The wallpaper re-download trap (the PBI's must-print reminder):
/// deleting `videos/` while an aerial wallpaper is still set makes macOS
/// re-download gigabytes. The reminder prints after every real aerials
/// deletion AND rides the scan advisory, so both the runner and the
/// scanner see it. Pinned by `aerials_reminder_pins_the_redownload_trap`.
pub const AERIALS_REDOWNLOAD_REMINDER: &str = "壁紙を「写真」や単色に変えてください：このままでは macOS が削除した壁紙動画を自動で再ダウンロードします (change the wallpaper or macOS re-downloads the deleted aerials)";

/// One large Manual target: the per-target judgment row. Adding a target
/// is one row here plus one registry row — never a code fork.
#[derive(Debug, Clone, Copy)]
pub struct LargeManualTarget {
    /// Registry name (`clean <name>`, history label).
    pub name: &'static str,
    /// Human-facing display name.
    pub display: &'static str,
    /// HOME-relative root. Candidates resolve from this root.
    pub root_rel: &'static str,
    /// The allowlist: bare directory names under the root. Everything
    /// else (settings, credentials, sibling caches) is protected.
    pub candidates: &'static [&'static str],
    /// Liveness probe: any match — or a failed probe — holds every
    /// candidate (fail-closed, the zed-agents shape). Empty = no probe.
    pub processes: &'static [ProcessName<'static>],
    /// The web-approval id gating the batch (`web_confirmations` offers
    /// it, `clean` honours it only together with a selection).
    pub approval_id: &'static str,
    /// Why deleting helps (re-download cost included, per the PBI).
    pub pros: &'static str,
    /// What is lost / what it costs to get back.
    pub cons: &'static str,
    /// The safe subset the numbered UX proposes (never the whole root).
    pub partial_plan: &'static str,
    /// Post-clean note printed after a real deletion (the aerials trap).
    pub reminder: Option<&'static str>,
}

pub const AERIALS: LargeManualTarget = LargeManualTarget {
    name: "aerials",
    display: "macOS壁紙動画",
    root_rel: "Library/Application Support/com.apple.idleassetsd",
    candidates: &["videos"],
    processes: &[],
    approval_id: "aerials_approve",
    pros: "数GBを即時回収できる。再取得は可能（壁紙の再ダウンロード）。",
    cons: "壁紙設定中は再ダウンロードされる。お気に入りの壁紙動画は失われる。",
    partial_plan: "videos のみ削除（親ディレクトリ・設定ファイルは保護）。",
    reminder: Some(AERIALS_REDOWNLOAD_REMINDER),
};

pub const CLAUDE_VM: LargeManualTarget = LargeManualTarget {
    name: "claude-vm",
    display: "Claude VMバンドル",
    root_rel: ".claude",
    candidates: &["vm_bundles"],
    processes: &[ProcessName::Exact("claude")],
    approval_id: "claude_vm_approve",
    pros: "約10GB級を回収できる。VMイメージは再生成・再取得できる derived data。",
    cons: "再取得に時間と通信量がかかる。実行中のClaudeがあると不整合の恐れ。",
    partial_plan: "vm_bundles のみ削除（settings・credentials・history は保護）。",
    reminder: None,
};

pub const CODE_WEBSTORAGE: LargeManualTarget = LargeManualTarget {
    name: "code-webstorage",
    display: "VS Code WebStorage",
    root_rel: "Library/Application Support/Code",
    candidates: &["WebStorage"],
    processes: &[ProcessName::Exact("Code")],
    approval_id: "code_webstorage_approve",
    pros: "約2.4GB級を回収できる。キャッシュ系で再生成される。",
    cons: "拡張機能の保存状態・ログインセッションが消えることがある。用途保持（クロスブラウザ検証用途の拡張）は安易に消さないこと。",
    partial_plan: "WebStorage のみ削除（settings.json・keybindings・拡張本体は保護）。",
    reminder: None,
};

pub const ONNX_MODELS: LargeManualTarget = LargeManualTarget {
    name: "onnx-models",
    display: "ONNXモデル",
    root_rel: ".cache/onnx",
    candidates: &["models"],
    processes: &[],
    approval_id: "onnx_models_approve",
    pros: "大型モデルファイルを回収できる。再取得は可能（再ダウンロード）。",
    cons: "再取得に数GB級の通信量と時間がかかる。推論は再取得まで動かない。",
    partial_plan: "models のみ削除（設定・トークナイザ等の小物は保護）。",
    reminder: None,
};

/// Every target the engine serves, in registry order.
pub const TARGETS: &[&LargeManualTarget] = &[&AERIALS, &CLAUDE_VM, &CODE_WEBSTORAGE, &ONNX_MODELS];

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
            GuardError::NotAllowed => "path is not in the large-manual allowlist",
            GuardError::NotFound => "path does not exist",
            GuardError::Symlink => "path contains a symbolic link",
            GuardError::NotDirectory => "path is not a directory",
            GuardError::Unreadable => "path is not readable",
            GuardError::OutsideBase => "path resolves outside the target root",
        };
        f.write_str(s)
    }
}

/// The only way to obtain a deletable candidate path: `name` must equal
/// one of the target's allowlist names verbatim — no nesting, no
/// traversal — and no component below the root may be a symlink.
///
/// Mirrors `lmstudio::resolve_allowed` (verbatim-name allowlist plus the
/// per-component symlink walk with typed refusals); the seam's
/// HOME-anchored check runs behind it for every deletion, so the two
/// inspections are a harmless fail-closed double gate, not drift.
pub fn resolve_allowed(
    target: &LargeManualTarget,
    root: &Path,
    name: &str,
) -> Result<PathBuf, GuardError> {
    if !target.candidates.contains(&name) {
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

// ── candidates: size + mtime ──

/// One numbered-listing candidate: an allowlisted directory, re-resolved
/// through the gate at scan time (a symlinked leaf silently drops out).
#[derive(Debug, Clone)]
pub struct Candidate {
    /// The opaque selection id: the bare allowlist name (B10 — never a
    /// path), re-resolved by [`resolve_allowed`] at delete time.
    pub id: &'static str,
    /// Display path, never trusted for deletion.
    pub path: PathBuf,
    pub size: u64,
    /// Newest mtime in the subtree (the scan-time "最終更新").
    pub newest_mtime: Option<SystemTime>,
}

/// The newest mtime within `path` (recursive, symlinks never followed:
/// `symlink_metadata` only). Content-decisive: a directory contributes
/// its own mtime only when the subtree below it holds no file at all.
fn newest_mtime(path: &Path) -> Option<SystemTime> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_dir() {
        return meta.modified().ok();
    }
    let mut newest: Option<SystemTime> = None;
    if let Ok(entries) = fs::read_dir(path) {
        for e in entries.flatten() {
            if let Some(t) = newest_mtime(&e.path()) {
                newest = Some(newest.map_or(t, |n: SystemTime| n.max(t)));
            }
        }
    }
    newest.or_else(|| meta.modified().ok())
}

/// Whole days between `mtime` and `now` (the scan-time "最終更新N日前"
/// wording). A future mtime reads 0 days, never a wrap.
fn days_old(mtime: SystemTime, now: SystemTime) -> u64 {
    now.duration_since(mtime)
        .map(|d| d.as_secs() / 86400)
        .unwrap_or(0)
}

/// Short per-candidate line for the numbered listing and the advisory:
/// `videos  4.7 GB  最終更新12日前`.
fn candidate_line(c: &Candidate, now: SystemTime) -> String {
    let age = c
        .newest_mtime
        .map(|t| format!("最終更新{}日前", days_old(t, now)))
        .unwrap_or_else(|| "最終更新不明".to_string());
    format!("{}  {}  {}", c.id, format_bytes(c.size), age)
}

fn scan_candidates(target: &LargeManualTarget, root: &Path) -> Vec<Candidate> {
    let mut out = Vec::new();
    for name in target.candidates {
        let Ok(path) = resolve_allowed(target, root, name) else {
            continue;
        };
        let size = dir_size(&path);
        if size == 0 {
            continue;
        }
        out.push(Candidate {
            id: name,
            newest_mtime: newest_mtime(&path),
            path,
            size,
        });
    }
    out.sort_by_key(|c| std::cmp::Reverse(c.size));
    out
}

// ── Tier-2 df + pgrep re-measurement ──

/// Parses `df -k <dir>` stdout: the Available (1024-blocks) field of the
/// second line. Anything unparseable is None (fail-closed: the delta
/// becomes unattributable, never a fabricated zero-free reading).
pub fn parse_df_available_kb(output: &str) -> Option<u64> {
    let mut lines = output.lines();
    lines.next()?;
    lines.next()?.split_whitespace().nth(3)?.parse().ok()
}

/// One `df -k` reading through the injected runner (the mock-pinned leg
/// of the Tier-2 re-measurement). A failing/empty probe is None.
fn df_available_kb(runner: &dyn CommandRunner, dir: &Path) -> Option<u64> {
    let out = runner.run("df", &["-k", &dir.to_string_lossy()]).ok()?;
    if !out.status.success() {
        return None;
    }
    parse_df_available_kb(&String::from_utf8_lossy(&out.stdout))
}

/// The physical recovery between two `df -k` readings (KiB). A missing
/// reading makes the delta unattributable, so it is 0 (the
/// varfolders-clone contract, kept local per that PBI's scope fence).
fn df_delta_kb(before: Option<u64>, after: Option<u64>) -> u64 {
    match (before, after) {
        (Some(b), Some(a)) => a.saturating_sub(b),
        _ => 0,
    }
}

/// The Tier-2 pre-execution note: the PBI's "別プロセス容量変動" warning
/// (field data: 35G→7.4G under a racing process) plus the re-measured
/// baseline. Pure so the wording is pin-testable without a subprocess.
pub fn tier2_note(probe_word: &str, df_kb: Option<u64>) -> String {
    let df = df_kb
        .map(format_bytes)
        .unwrap_or_else(|| "df再測定不可".to_string());
    format!(
        "Tier2実行直前再測定: pgrep={probe_word} / df空き={df}。別プロセスの活動で容量が変動することがあります（実績: 35G→7.4G）。削除後に再測定します。"
    )
}

fn probe_word(state: RunningState) -> &'static str {
    match state {
        RunningState::Running => "running",
        RunningState::Stopped => "stopped",
        RunningState::Unknown => "unknown（確認失敗）",
    }
}

/// The Tier-2 completion line printed after a real deletion: the df
/// before/after pair with the physical delta beside the logical freed
/// bytes. Pure so the shape is pin-testable.
pub fn tier2_done_line(before_kb: Option<u64>, after_kb: Option<u64>) -> String {
    match (before_kb, after_kb) {
        (Some(b), Some(a)) => format!(
            "Tier2再測定: df空き {} → {}（物理差分 {}）",
            format_bytes(b * 1024),
            format_bytes(a * 1024),
            format_bytes(df_delta_kb(Some(b), Some(a)) * 1024)
        ),
        _ => "Tier2再測定: df再測定不可（ベースライン更新なし）".to_string(),
    }
}

// ── the cleaner ──

pub struct LargeManualCleaner {
    home: PathBuf,
    runner: Box<dyn CommandRunner>,
    target: &'static LargeManualTarget,
}

impl LargeManualCleaner {
    pub fn aerials(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self {
            home: home.to_path_buf(),
            runner,
            target: &AERIALS,
        }
    }

    pub fn claude_vm(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self {
            home: home.to_path_buf(),
            runner,
            target: &CLAUDE_VM,
        }
    }

    pub fn code_webstorage(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self {
            home: home.to_path_buf(),
            runner,
            target: &CODE_WEBSTORAGE,
        }
    }

    pub fn onnx_models(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self {
            home: home.to_path_buf(),
            runner,
            target: &ONNX_MODELS,
        }
    }

    fn root(&self) -> PathBuf {
        self.home.join(self.target.root_rel)
    }

    /// The liveness probe, fresh on every call (measure-at-delete-time).
    /// A target with no processes has nothing to look for: `Stopped`
    /// (the `running_state_for` empty-list contract). `Running` and
    /// `Unknown` both hold every candidate (fail-closed).
    fn probe(&self) -> RunningState {
        running_state_for(self.target.processes, self.runner.as_ref())
    }

    fn hold_reason(&self, state: RunningState) -> String {
        let name = self.target.display;
        match state {
            RunningState::Running => {
                format!("{name} は実行中です（スキップされます）")
            }
            _ => format!(
                "{name} の稼働確認ができませんでした（pgrep失敗：安全のためスキップします）"
            ),
        }
    }

    /// Whether the reminder fires: the aerials row, after a real deletion
    /// freed bytes. Pure so the firing rule is pin-testable without
    /// capturing stdout.
    fn reminder_for(&self, bytes_freed: u64) -> Option<&'static str> {
        if bytes_freed > 0 {
            self.target.reminder
        } else {
            None
        }
    }

    /// The deletion plan for resolved ids: `(items, skip reasons)`.
    /// Every id is re-resolved through the gate (fail-closed against
    /// forged ids, including forged bare names).
    fn plan(&self, ids: &[String]) -> (Vec<(PathBuf, u64)>, Vec<String>) {
        let root = self.root();
        let mut items = Vec::new();
        let mut skips = Vec::new();
        for id in ids {
            match resolve_allowed(self.target, &root, id) {
                Ok(path) => items.push((path.clone(), dir_size(&path))),
                Err(e) => skips.push(format!("{id}: {e} (skipped)")),
            }
        }
        items.sort_by_key(|(_, size)| std::cmp::Reverse(*size));
        (items, skips)
    }

    /// Held (Running/Unknown) candidates become reasoned skips, never
    /// deletions. `dry_run` marks them Planned; the real run marks them
    /// Reason (the lmstudio hold shape).
    fn held_result(&self, state: RunningState, dry_run: bool, paths: Vec<PathBuf>) -> CleanResult {
        let reason = self.hold_reason(state);
        eprintln!("[{}] {reason}", self.target.name);
        if dry_run {
            let mut result =
                crate::trash::planned_result(self.target.name, &[], self.uses_trash_default());
            result.skipped = paths
                .into_iter()
                .map(|path| SkippedEntry {
                    path,
                    reason: SkipCause::Planned(reason.clone()),
                })
                .collect();
            return result;
        }
        let mut result = CleanResult::empty(self.target.name);
        result.skipped = paths
            .into_iter()
            .map(|path| SkippedEntry {
                path,
                reason: SkipCause::Reason(reason.clone()),
            })
            .collect();
        result
    }

    fn uses_trash_default(&self) -> bool {
        true
    }

    /// The interactive path: the numbered one-by-one listing (path, size,
    /// mtime, Pros/Cons, partial plan per item), then one multi-select
    /// with NOTHING pre-selected — the user picks each item explicitly
    /// (single picks and batch number picks are both one multi-select).
    /// The shared `multi_select_or_skip` ritual owns the non-TTY remedy
    /// and the empty-selection skip, so the clean never hangs on a
    /// hidden prompt.
    fn clean_interactive(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        mode: crate::trash::TrashMode,
    ) -> Result<CleanResult> {
        let root = self.root();
        let cands = scan_candidates(self.target, &root);
        if cands.is_empty() {
            println!("[{}] nothing to clean", self.target.name);
            return Ok(CleanResult::empty(self.target.name));
        }
        let now = SystemTime::now();
        println!(
            "[{}] {} — 大型Manual候補（番号で1件ずつ判断。まとめ指定可）:",
            self.target.name, self.target.display
        );
        let mut labels = Vec::new();
        for (i, c) in cands.iter().enumerate() {
            println!("  {}. {}", i + 1, candidate_line(c, now));
            println!("     Pros: {}", self.target.pros);
            println!("     Cons: {}", self.target.cons);
            println!("     部分案: {}", self.target.partial_plan);
            if self.target.name == "aerials" {
                println!("     注意: {AERIALS_REDOWNLOAD_REMINDER}");
            }
            labels.push(format!("{}. {}", i + 1, candidate_line(c, now)));
        }
        if dry_run {
            let items: Vec<(PathBuf, u64)> = cands
                .iter()
                .map(|c| (c.path.clone(), dir_size(&c.path)))
                .collect();
            let state = self.probe();
            let df_before = df_available_kb(self.runner.as_ref(), &root);
            println!(
                "[{}] {}",
                self.target.name,
                tier2_note(probe_word(state), df_before)
            );
            for (path, _) in &items {
                println!("  would remove: {}", path.display());
            }
            return Ok(crate::trash::planned_result(
                self.target.name,
                &items,
                mode == crate::trash::TrashMode::Trash,
            ));
        }
        let defaults = vec![false; labels.len()];
        let Some(picked) = crate::prompt::multi_select_or_skip(
            self.target.name,
            reporter,
            None,
            &labels,
            &defaults,
        )?
        else {
            return Ok(CleanResult::empty(self.target.name));
        };
        if picked.is_empty() {
            return Ok(CleanResult::empty(self.target.name));
        }
        let picked_ids: Vec<String> = picked.iter().map(|i| cands[*i].id.to_string()).collect();
        self.clean_approved(&picked_ids, false, reporter, mode)
    }

    /// The approval-gated batch: only ids the scan itself produced can
    /// match (fail-closed against forged ids), the Tier-2 baseline is
    /// re-measured (fresh pgrep + df), and the reminder fires on a real
    /// aerials deletion.
    fn clean_approved(
        &self,
        ids: &[String],
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        mode: crate::trash::TrashMode,
    ) -> Result<CleanResult> {
        // Tier-2 re-measurement, BEFORE any deletion: the pgrep probe is
        // already fresh (measure-at-delete-time above), the df baseline
        // lands here.
        let state = self.probe();
        let df_before = df_available_kb(self.runner.as_ref(), &self.root());
        println!(
            "[{}] {}",
            self.target.name,
            tier2_note(probe_word(state), df_before)
        );
        if !state.is_proven_stopped() {
            let root = self.root();
            let held: Vec<PathBuf> = scan_candidates(self.target, &root)
                .into_iter()
                .filter(|c| ids.iter().any(|id| id == c.id))
                .map(|c| c.path)
                .collect();
            return Ok(self.held_result(state, dry_run, held));
        }
        let (items, skips) = self.plan(ids);
        if dry_run {
            for (path, _) in &items {
                println!("  would remove: {}", path.display());
            }
            for reason in &skips {
                println!("  would skip: {reason}");
            }
            let mut result = crate::trash::planned_result(
                self.target.name,
                &items,
                mode == crate::trash::TrashMode::Trash,
            );
            result.skipped = skips
                .into_iter()
                .map(|reason| SkippedEntry {
                    path: self.root(),
                    reason: SkipCause::Planned(reason),
                })
                .collect();
            return Ok(result);
        }
        let mut result = crate::trash::delete_entries(
            self.target.name,
            self.runner.as_ref(),
            reporter,
            mode,
            &items,
        );
        result
            .skipped
            .extend(skips.into_iter().map(|reason| SkippedEntry {
                path: self.root(),
                reason: SkipCause::Reason(reason),
            }));
        // Tier-2 completion: re-measure df AFTER the deletion so a racing
        // process's growth shows beside the logical freed bytes.
        let df_after = df_available_kb(self.runner.as_ref(), &self.root());
        println!(
            "[{}] {}",
            self.target.name,
            tier2_done_line(df_before, df_after)
        );
        if let Some(note) = self.reminder_for(result.bytes_freed) {
            println!("[{}] {note}", self.target.name);
        }
        println!(
            "[{}] total freed: {}",
            self.target.name,
            format_bytes(result.bytes_freed)
        );
        Ok(result)
    }
}

impl Cleaner for LargeManualCleaner {
    fn name(&self) -> &'static str {
        self.target.name
    }

    /// Manual (never Safe): multi-GB user-visible data judged one by one —
    /// `--yes`/`auto` runs skip it on the risk alone.
    fn risk(&self) -> crate::cleaner::Risk {
        crate::cleaner::Risk::Manual
    }

    /// False by design: the clean path never quits anything — a running
    /// or unconfirmable process is skipped, not quit (the zed-agents
    /// quit-vs-skip split). (The registry-driven unattended runs still
    /// exclude this target on its Manual risk.)
    fn quits_running_apps(&self) -> bool {
        false
    }

    /// Read-only sum of the allowlisted candidates: 1 byte of candidates
    /// is Pruneable, no root is NotFound, candidates zero is Clean. A
    /// held probe still scans (the hold applies at clean time).
    fn detect(&self) -> ScanResult {
        let root = self.root();
        if !root.exists() {
            return ScanResult::new(self.target.name, ScanStatus::NotFound);
        }
        let total: u64 = scan_candidates(self.target, &root)
            .iter()
            .map(|c| c.size)
            .sum();
        let status = if total > 0 {
            ScanStatus::Pruneable(total)
        } else {
            ScanStatus::Clean
        };
        let mut r = ScanResult::new(self.target.name, status);
        if crate::context::is_verbose() {
            r = r.with_target(root.to_string_lossy().to_string());
        }
        r
    }

    /// The Pros/Cons + partial-plan + per-item mtime note the PBI demands
    /// on the scan path, plus the Tier-2 re-measurement warning and (for
    /// aerials) the re-download reminder. Read-only: filesystem sizes and
    /// mtimes only, never an external command.
    fn advisory(&self) -> Option<String> {
        let root = self.root();
        if !root.exists() {
            return None;
        }
        let now = SystemTime::now();
        let cands = scan_candidates(self.target, &root);
        let mut lines = vec![
            format!(
                "[大型Manual:{}] Pros: {} / Cons: {}",
                self.target.display, self.target.pros, self.target.cons
            ),
            format!("部分案: {}", self.target.partial_plan),
        ];
        if cands.is_empty() {
            lines.push("候補なし".to_string());
        } else {
            for c in &cands {
                lines.push(format!("候補: {}", candidate_line(c, now)));
            }
        }
        lines.push(
            "Tier2注記: 実行直前に df＋pgrep を再取得します。別プロセスの活動で容量が変動することがあります。"
                .to_string(),
        );
        if let Some(note) = self.target.reminder {
            lines.push(format!("注意: {note}"));
        }
        Some(lines.join("\n"))
    }

    fn clean(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        opts: &CleanOptions,
    ) -> Result<CleanResult> {
        let root = self.root();
        if !root.exists() {
            return Ok(CleanResult::empty(self.target.name));
        }
        if let Some(ref ids) = opts.selected_items {
            // The approval gate: a bare selection without the checked
            // web confirmation is a fail-closed refuse (the non-TTY
            // demand of the test strategy) — never a silent batch.
            if !opts
                .approved_confirmations
                .iter()
                .any(|id| id == self.target.approval_id)
            {
                eprintln!(
                    "[{}] 承認が必要です（{} をチェックしてください）：何も削除しません",
                    self.target.name, self.target.approval_id
                );
                return Ok(CleanResult::empty(self.target.name));
            }
            return self.clean_approved(ids, dry_run, reporter, opts.trash_mode);
        }
        // The CLI path re-checks liveness inside clean_approved; the
        // interactive screen itself needs the hold named BEFORE the TTY
        // gate so a non-interactive run still reports it.
        let state = self.probe();
        if !state.is_proven_stopped() {
            let root = self.root();
            let held: Vec<PathBuf> = scan_candidates(self.target, &root)
                .into_iter()
                .map(|c| c.path)
                .collect();
            return Ok(self.held_result(state, dry_run, held));
        }
        self.clean_interactive(dry_run, reporter, opts.trash_mode)
    }

    fn supports_item_selection(&self) -> bool {
        true
    }

    /// One item per allowlisted candidate, NOTHING pre-selected: every
    /// large item is an explicit one-by-one decision. A held probe fails
    /// closed on the running flag with the hold warning, and unchecks the
    /// item — the clean path would skip it.
    fn selectable_items(&self) -> Result<Vec<SelectableItem>> {
        let root = self.root();
        if !root.exists() {
            return Ok(vec![]);
        }
        let state = self.probe();
        let held = !state.is_proven_stopped();
        let now = SystemTime::now();
        Ok(scan_candidates(self.target, &root)
            .into_iter()
            .map(|c| {
                let detail = format!(
                    "{} | {} | {} | 部分案: {}",
                    c.path.to_string_lossy(),
                    format_bytes(c.size),
                    c.newest_mtime
                        .map(|t| format!("最終更新{}日前", days_old(t, now)))
                        .unwrap_or_else(|| "最終更新不明".to_string()),
                    self.target.partial_plan
                );
                SelectableItem {
                    id: c.id.to_string(),
                    label: format!("{} ({})", self.target.display, c.id),
                    detail: Some(detail),
                    size_bytes: Some(c.size),
                    default_selected: false,
                    running: held,
                    warning: held.then(|| self.hold_reason(state)),
                }
            })
            .collect())
    }

    /// The approval-gated batch confirmation, offered whenever the Web UI
    /// selection is non-empty. The clean path honours it only together
    /// with an actual selection (an approval alone never widens the plan
    /// — the lmstudio full-wipe shape).
    fn web_confirmations(
        &self,
        selected_items: Option<&[String]>,
        _sub: Option<&str>,
    ) -> Vec<ConfirmationRequirement> {
        let Some(ids) = selected_items else {
            return vec![];
        };
        if ids.is_empty() {
            return vec![];
        }
        vec![ConfirmationRequirement {
            id: self.target.approval_id.to_string(),
            target: self.target.name.to_string(),
            title: format!("{} の削除承認", self.target.display),
            message: format!(
                "大型Manualデータ（{}）を削除します。Pros: {} / Cons: {}。部分案: {}{}",
                self.target.display,
                self.target.pros,
                self.target.cons,
                self.target.partial_plan,
                self.target
                    .reminder
                    .map(|r| format!(" 注意: {r}"))
                    .unwrap_or_default(),
            ),
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cleaner::Cleaner;
    use crate::test_helpers::MockRunner;
    use crate::trash::TrashMode;

    const DF_STDOUT: &str = "Filesystem   1024-blocks       Used  Available Capacity iused      ifree %iused  Mounted on\n/dev/disk3s1  488245288  400000000   80000000    84% 1234567 1234567890    1%   /System/Volumes/Data\n";

    fn home_with(target: &LargeManualTarget, tmp: &tempfile::TempDir) -> PathBuf {
        let root = tmp.path().join(target.root_rel);
        for name in target.candidates {
            let p = root.join(name).join("payload.bin");
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, vec![1u8; 4096]).unwrap();
        }
        root
    }

    /// pgrep stopped + df answering: the full Tier-2 re-measurement path.
    fn runner_stopped() -> MockRunner {
        MockRunner::new()
            .with_exit_code("pgrep", 1 << 8)
            .with_stdout("df", DF_STDOUT)
    }

    fn aerials_cleaner(tmp: &tempfile::TempDir, runner: MockRunner) -> LargeManualCleaner {
        LargeManualCleaner::aerials(tmp.path(), Box::new(runner))
    }

    // ── allowlist: admit exactly the row's names ──

    #[test]
    fn allowlist_names_are_bare_normal_components() {
        for t in TARGETS {
            for name in t.candidates {
                let comps: Vec<_> = Path::new(name).components().collect();
                assert_eq!(comps.len(), 1, "{name} must be a single component");
                assert!(matches!(comps[0], Component::Normal(_)));
            }
        }
    }

    #[test]
    fn target_names_are_unique_and_approvals_are_unique() {
        let mut names = std::collections::HashSet::new();
        let mut approvals = std::collections::HashSet::new();
        for t in TARGETS {
            assert!(names.insert(t.name), "duplicated target: {}", t.name);
            assert!(
                approvals.insert(t.approval_id),
                "duplicated approval: {}",
                t.approval_id
            );
        }
    }

    #[test]
    fn resolve_rejects_non_allowlisted_paths() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = home_with(&AERIALS, &tmp);
        fs::write(root.join("settings.plist"), b"x").unwrap();
        for rel in [
            "settings.plist",
            ".",
            "videos/../settings.plist",
            "../idleassetsd",
            "",
        ] {
            assert_eq!(
                resolve_allowed(&AERIALS, &root, rel),
                Err(GuardError::NotAllowed),
                "rel = {rel:?}"
            );
        }
    }

    #[test]
    fn resolve_rejects_symlinked_leaf() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = home_with(&AERIALS, &tmp);
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::remove_dir_all(root.join("videos")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("videos")).unwrap();
        assert_eq!(
            resolve_allowed(&AERIALS, &root, "videos"),
            Err(GuardError::Symlink)
        );
    }

    // ── Tier-2 df parsing ──

    #[test]
    fn parse_df_available_reads_the_fourth_field() {
        assert_eq!(parse_df_available_kb(DF_STDOUT), Some(80_000_000));
    }

    #[test]
    fn parse_df_available_fails_closed() {
        assert_eq!(parse_df_available_kb(""), None);
        assert_eq!(parse_df_available_kb("only a header\n"), None);
        assert_eq!(parse_df_available_kb("h\n/dev/disk 1 2 three\n"), None);
    }

    #[test]
    fn tier2_notes_name_df_pgrep_and_drift() {
        let note = tier2_note("stopped", Some(80_000_000));
        assert!(note.contains("df"), "{note}");
        assert!(note.contains("pgrep"), "{note}");
        assert!(note.contains("35G"), "{note}");
        let missing = tier2_note("unknown（確認失敗）", None);
        assert!(missing.contains("df再測定不可"), "{missing}");
        let done = tier2_done_line(Some(80_000_000), Some(85_000_000));
        assert!(done.contains("物理差分"), "{done}");
    }

    // ── reminder firing rule ──

    #[test]
    fn aerials_reminder_pins_the_redownload_trap() {
        assert!(
            AERIALS_REDOWNLOAD_REMINDER.contains("再ダウンロード"),
            "{AERIALS_REDOWNLOAD_REMINDER}"
        );
        assert!(
            AERIALS_REDOWNLOAD_REMINDER.contains("単色")
                || AERIALS_REDOWNLOAD_REMINDER.contains("写真"),
            "{AERIALS_REDOWNLOAD_REMINDER}"
        );
        let tmp = tempfile::TempDir::new().unwrap();
        let c = aerials_cleaner(&tmp, runner_stopped());
        assert_eq!(c.reminder_for(1024), Some(AERIALS_REDOWNLOAD_REMINDER));
        assert_eq!(c.reminder_for(0), None);
        let vm = LargeManualCleaner::claude_vm(tmp.path(), Box::new(runner_stopped()));
        assert_eq!(vm.reminder_for(1 << 30), None);
    }

    // ── advisory: Pros/Cons/mtime/Tier-2/reminder on the scan path ──

    #[test]
    fn advisory_carries_pros_cons_mtime_and_tier2() {
        let tmp = tempfile::TempDir::new().unwrap();
        home_with(&AERIALS, &tmp);
        let c = aerials_cleaner(&tmp, runner_stopped());
        let note = c.advisory().expect("advisory must exist");
        assert!(note.contains("Pros"), "{note}");
        assert!(note.contains("Cons"), "{note}");
        assert!(note.contains("最終更新"), "{note}");
        assert!(note.contains("Tier2注記"), "{note}");
        assert!(note.contains(AERIALS_REDOWNLOAD_REMINDER), "{note}");
        assert!(note.contains("videos"), "{note}");
    }

    #[test]
    fn advisory_absent_without_root() {
        let tmp = tempfile::TempDir::new().unwrap();
        let c = aerials_cleaner(&tmp, runner_stopped());
        assert!(c.advisory().is_none());
    }

    // ── risk: every target is Manual ──

    #[test]
    fn every_target_is_manual_and_quits_nothing() {
        let tmp = tempfile::TempDir::new().unwrap();
        for t in TARGETS {
            let c = LargeManualCleaner {
                home: tmp.path().to_path_buf(),
                runner: Box::new(runner_stopped()),
                target: t,
            };
            assert_eq!(c.risk(), crate::cleaner::Risk::Manual, "{}", t.name);
            assert!(!c.auto_clean_allowed(), "{}", t.name);
            assert!(!c.quits_running_apps(), "{}", t.name);
            assert!(c.supports_item_selection(), "{}", t.name);
        }
    }

    // ── web_confirmations: approval offered on selection, empty otherwise ──

    #[test]
    fn web_confirmations_gate_the_batch() {
        let tmp = tempfile::TempDir::new().unwrap();
        let c = aerials_cleaner(&tmp, runner_stopped());
        assert!(c.web_confirmations(None, None).is_empty());
        assert!(c.web_confirmations(Some(&[]), None).is_empty());
        let reqs = c.web_confirmations(Some(&["videos".to_string()]), None);
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].id, "aerials_approve");
        assert_eq!(reqs[0].target, "aerials");
        assert!(reqs[0].message.contains(AERIALS_REDOWNLOAD_REMINDER));
    }

    // ── approval gate: bare selection without approval deletes nothing ──

    #[test]
    fn bare_selection_without_approval_is_refused() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = home_with(&AERIALS, &tmp);
        let c = aerials_cleaner(&tmp, runner_stopped());
        let reporter = crate::progress::DeepSuppressReporter;
        let opts = CleanOptions {
            trash_mode: TrashMode::Permanent,
            selected_items: Some(vec!["videos".to_string()]),
            ..Default::default()
        };
        let result = c.clean(false, &reporter, &opts).unwrap();
        assert_eq!(result.bytes_freed, 0);
        assert!(root.join("videos").exists(), "nothing may be deleted");
    }

    #[test]
    fn forged_ids_never_delete() {
        let tmp = tempfile::TempDir::new().unwrap();
        home_with(&AERIALS, &tmp);
        let c = aerials_cleaner(&tmp, runner_stopped());
        let reporter = crate::progress::DeepSuppressReporter;
        let opts = CleanOptions {
            trash_mode: TrashMode::Permanent,
            selected_items: Some(vec!["settings.plist".to_string()]),
            approved_confirmations: vec!["aerials_approve".to_string()],
            ..Default::default()
        };
        let result = c.clean(false, &reporter, &opts).unwrap();
        assert_eq!(result.bytes_freed, 0);
        assert_eq!(result.skipped.len(), 1);
    }

    // ── selectable items: nothing pre-selected, mtime in detail ──

    #[test]
    fn selectable_items_are_never_preselected_and_carry_mtime() {
        let tmp = tempfile::TempDir::new().unwrap();
        home_with(&AERIALS, &tmp);
        let c = aerials_cleaner(&tmp, runner_stopped());
        let items = c.selectable_items().unwrap();
        assert_eq!(items.len(), 1);
        assert!(!items[0].default_selected);
        assert!(!items[0].running);
        let detail = items[0].detail.as_deref().unwrap_or("");
        assert!(detail.contains("最終更新"), "{detail}");
        assert!(detail.contains("部分案"), "{detail}");
    }

    // ── fail-closed probe: Running and Unknown both hold ──

    #[test]
    fn running_and_unknown_probes_hold_code_webstorage() {
        // Live pgrep (exit 0 → Running) and dead pgrep (spawn error →
        // Unknown) both fail closed: the dry run predicts a Planned skip
        // and deletes nothing.
        let runners = [
            MockRunner::new()
                .with_success("pgrep")
                .with_stdout("df", DF_STDOUT),
            MockRunner::new()
                .with_failure("pgrep")
                .with_stdout("df", DF_STDOUT),
        ];
        for runner in runners {
            let tmp = tempfile::TempDir::new().unwrap();
            let root = home_with(&CODE_WEBSTORAGE, &tmp);
            let c = LargeManualCleaner::code_webstorage(tmp.path(), Box::new(runner));
            let reporter = crate::progress::DeepSuppressReporter;
            let opts = CleanOptions {
                trash_mode: TrashMode::Permanent,
                selected_items: Some(vec!["WebStorage".to_string()]),
                approved_confirmations: vec!["code_webstorage_approve".to_string()],
                ..Default::default()
            };
            let result = c.clean(true, &reporter, &opts).unwrap();
            assert_eq!(result.bytes_freed, 0);
            assert_eq!(result.skipped.len(), 1, "held must skip");
            assert!(
                result.skipped[0].reason.is_planned(),
                "a dry-run hold is a Planned skip"
            );
            assert!(root.join("WebStorage").exists());
        }
    }

    // ── onnx scope: only models/, siblings survive ──

    #[test]
    fn onnx_scope_keeps_siblings() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = home_with(&ONNX_MODELS, &tmp);
        fs::write(root.join("config.json"), b"{}").unwrap();
        let c = LargeManualCleaner::onnx_models(tmp.path(), Box::new(runner_stopped()));
        let reporter = crate::progress::DeepSuppressReporter;
        let opts = CleanOptions {
            trash_mode: TrashMode::Permanent,
            selected_items: Some(vec!["models".to_string()]),
            approved_confirmations: vec!["onnx_models_approve".to_string()],
            ..Default::default()
        };
        let result = c.clean(false, &reporter, &opts).unwrap();
        assert!(result.bytes_freed > 0);
        assert!(!root.join("models").exists());
        assert!(root.join("config.json").exists());
    }
}
