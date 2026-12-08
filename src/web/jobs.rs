//! Job registry: Preview -> Running -> Done/Cancelled state machine,
//! ProgressDigest/DigestCollector throttling, ScanStreamState, and BatchRegistry.
//!
//! Owns the running-target set, the 32-job cap and the 32-frame event
//! window consumed by SSE. `confirm` is the only Preview -> Running edge.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::cleaner::{ConfirmationRequirement, Removal};
use crate::web::http::WebError;
use crate::web::WebCleanParams;

const MAX_JOBS: usize = 32;
const MAX_BATCHES: usize = 32;
const MAX_EVENTS: usize = 32;
const MAX_RECENT_ITEMS: usize = 5;
const TICK_THROTTLE_MS: u64 = 250;
const TICK_THROTTLE_ITEMS: usize = 50;
const HEARTBEAT_INTERVAL_MS: u64 = 1000;

pub fn format_event(kind: &str, data: &str) -> String {
    let single: String = data
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect();
    format!("event: {kind}\ndata: {single}\n\n")
}

/// Extracts a safe basename from a filesystem path so full OS paths are never
/// emitted into `ProgressDigest` fields.
pub fn safe_display_name(path: &Path) -> String {
    let raw = path.file_name().and_then(|n| n.to_str()).unwrap_or("item");
    let cleaned: String = raw
        .chars()
        .filter(|c| !matches!(c, '/' | '\\' | '\n' | '\r'))
        .collect();
    if cleaned.is_empty() {
        "item".to_string()
    } else {
        cleaned
    }
}

/// Sanitizes a target/item label so paths cannot leak through `progress_init`.
pub fn sanitize_label(label: &str) -> String {
    if label.contains('/') || label.contains('\\') {
        return safe_display_name(Path::new(label));
    }
    let cleaned: String = label
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "item".to_string()
    } else {
        trimmed.to_string()
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct ProgressDigest {
    pub phase: String,
    pub current_target: String,
    pub completed: usize,
    pub total: usize,
    pub bytes_so_far: u64,
    pub elapsed_secs: u64,
    pub summary: String,
    pub recent_items: Vec<String>,
    pub seq: u64,
}

/// Pure, time-injectable state machine that aggregates high-frequency ticks
/// and idle heartbeats into throttled [`ProgressDigest`] frames.
#[derive(Debug, Clone)]
pub struct DigestCollector {
    phase: String,
    target: String,
    completed: usize,
    total: usize,
    bytes_so_far: u64,
    last_emit_elapsed: Option<Duration>,
    last_emit_completed: usize,
    last_display_name: Option<String>,
    recent_items: VecDeque<String>,
    seq: u64,
}

impl DigestCollector {
    pub fn new(phase: impl Into<String>, target: impl Into<String>) -> Self {
        Self {
            phase: phase.into(),
            target: sanitize_label(&target.into()),
            completed: 0,
            total: 0,
            bytes_so_far: 0,
            last_emit_elapsed: None,
            last_emit_completed: 0,
            last_display_name: None,
            recent_items: VecDeque::with_capacity(MAX_RECENT_ITEMS),
            seq: 0,
        }
    }

    pub fn set_target(&mut self, target: &str, total: usize) {
        self.target = sanitize_label(target);
        self.total = total;
    }

    pub fn set_progress(&mut self, completed: usize, total: usize, bytes_so_far: u64) {
        self.completed = self.completed.max(completed);
        self.total = total;
        self.bytes_so_far = self.bytes_so_far.max(bytes_so_far);
    }

    fn push_recent(&mut self, item: &str) {
        let clean = sanitize_label(item);
        if let Some(pos) = self.recent_items.iter().position(|x| x == &clean) {
            self.recent_items.remove(pos);
        }
        if self.recent_items.len() >= MAX_RECENT_ITEMS {
            self.recent_items.pop_front();
        }
        self.recent_items.push_back(clean);
    }

    fn format_summary(&self, elapsed_secs: u64) -> String {
        let size = crate::format::format_bytes(self.bytes_so_far);
        match self.phase.as_str() {
            "scan" => {
                if self.total == 0 {
                    format!("スキャン中 (経過 {elapsed_secs}秒)")
                } else if self.completed >= self.total {
                    format!("{}/{} 完了・検出済み {size}", self.completed, self.total)
                } else {
                    format!(
                        "{}/{} 完了・検出済み {size}・確認中: {}",
                        self.completed, self.total, self.target
                    )
                }
            }
            "preview" => {
                if self.total > 1 {
                    let active_idx = if self.completed < self.total {
                        self.completed + 1
                    } else {
                        self.total
                    };
                    format!(
                        "[{}/{}] 試算中: {} ({size}・経過 {elapsed_secs}秒)",
                        active_idx, self.total, self.target
                    )
                } else {
                    format!("試算中: {} ({size}・経過 {elapsed_secs}秒)", self.target)
                }
            }
            "clean" => {
                if let Some(ref item) = self.last_display_name {
                    if self.total > 0 {
                        format!(
                            "{item} を処理中 ({}/{}, {size}・経過 {elapsed_secs}秒)",
                            self.completed, self.total
                        )
                    } else {
                        format!("{item} を処理中 ({size}・経過 {elapsed_secs}秒)")
                    }
                } else if self.total > 0 {
                    format!(
                        "{} を掃除中 ({}/{}, 経過 {elapsed_secs}秒)",
                        self.target, self.completed, self.total
                    )
                } else {
                    format!("{} を掃除中 (経過 {elapsed_secs}秒)", self.target)
                }
            }
            _ => {
                if self.total > 0 {
                    format!(
                        "探索中: {} ({}/{}・発見合計 {size}・経過 {elapsed_secs}秒)",
                        self.target, self.completed, self.total
                    )
                } else {
                    format!(
                        "探索中: {} (発見合計 {size}・経過 {elapsed_secs}秒)",
                        self.target
                    )
                }
            }
        }
    }

    fn emit(&mut self, elapsed: Duration) -> ProgressDigest {
        self.last_emit_elapsed = Some(elapsed);
        self.last_emit_completed = self.completed;
        self.seq += 1;
        let elapsed_secs = elapsed.as_secs();
        ProgressDigest {
            phase: self.phase.clone(),
            current_target: self.target.clone(),
            completed: self.completed,
            total: self.total,
            bytes_so_far: self.bytes_so_far,
            elapsed_secs,
            summary: self.format_summary(elapsed_secs),
            recent_items: self.recent_items.iter().cloned().collect(),
            seq: self.seq,
        }
    }

    pub fn record_init(&mut self, target: &str, total: usize, elapsed: Duration) -> ProgressDigest {
        self.target = sanitize_label(target);
        self.total = total;
        self.completed = 0;
        self.emit(elapsed)
    }

    pub fn force_digest(&mut self, elapsed: Duration) -> ProgressDigest {
        self.emit(elapsed)
    }

    fn should_emit_tick(&self, current: usize, elapsed: Duration) -> bool {
        if self.last_emit_elapsed.is_none() {
            return true;
        }
        if self.last_emit_completed == 0 && current > 0 {
            return true;
        }
        if self.total > 0 && current >= self.total {
            return true;
        }
        if current.saturating_sub(self.last_emit_completed) >= TICK_THROTTLE_ITEMS {
            return true;
        }
        if let Some(last) = self.last_emit_elapsed {
            if elapsed.saturating_sub(last) >= Duration::from_millis(TICK_THROTTLE_MS) {
                return true;
            }
        }
        false
    }

    pub fn record_tick(
        &mut self,
        display_name: &str,
        current: usize,
        bytes_delta: u64,
        elapsed: Duration,
    ) -> Option<ProgressDigest> {
        let safe_name = sanitize_label(display_name);
        self.completed = current;
        self.bytes_so_far = self.bytes_so_far.saturating_add(bytes_delta);
        self.last_display_name = Some(safe_name.clone());
        self.push_recent(&safe_name);
        if self.should_emit_tick(current, elapsed) {
            Some(self.emit(elapsed))
        } else {
            None
        }
    }

    pub fn record_sub_tick(
        &mut self,
        display_name: &str,
        bytes_delta: u64,
        elapsed: Duration,
    ) -> Option<ProgressDigest> {
        let safe_name = sanitize_label(display_name);
        self.bytes_so_far = self.bytes_so_far.saturating_add(bytes_delta);
        self.last_display_name = Some(safe_name.clone());
        self.push_recent(&safe_name);
        let should_emit = match self.last_emit_elapsed {
            None => true,
            Some(last) => elapsed.saturating_sub(last) >= Duration::from_millis(TICK_THROTTLE_MS),
        };
        if should_emit {
            Some(self.emit(elapsed))
        } else {
            None
        }
    }

    pub fn record_snapshot_tick(
        &mut self,
        display_name: &str,
        completed: usize,
        total: usize,
        total_bytes: u64,
        elapsed: Duration,
    ) -> Option<ProgressDigest> {
        let safe_name = sanitize_label(display_name);
        self.target = safe_name.clone();
        let monotonic_completed = self.completed.max(completed);
        self.completed = monotonic_completed;
        self.total = total;
        self.bytes_so_far = self.bytes_so_far.max(total_bytes);
        self.push_recent(&safe_name);
        if self.should_emit_tick(monotonic_completed, elapsed) {
            Some(self.emit(elapsed))
        } else {
            None
        }
    }

    pub fn record_heartbeat(&mut self, elapsed: Duration) -> Option<ProgressDigest> {
        let should_emit = match self.last_emit_elapsed {
            None => true,
            Some(last) => {
                elapsed.saturating_sub(last) >= Duration::from_millis(HEARTBEAT_INTERVAL_MS)
            }
        };
        if should_emit {
            Some(self.emit(elapsed))
        } else {
            None
        }
    }
}

#[derive(Debug, Clone)]
pub enum JobState {
    Previewing,
    Preview {
        dry_freed: u64,
        dry_skipped: usize,
    },
    Running,
    Done {
        freed: u64,
        skipped: usize,
        uses_trash: bool,
        removal: Removal,
    },
    Cancelled,
}

impl JobState {
    fn name(&self) -> &'static str {
        match self {
            JobState::Previewing => "previewing",
            JobState::Preview { .. } => "preview",
            JobState::Running => "running",
            JobState::Done { .. } => "done",
            JobState::Cancelled => "cancelled",
        }
    }

    fn is_terminal(&self) -> bool {
        matches!(self, JobState::Done { .. } | JobState::Cancelled)
    }
}

#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct SkippedDetail {
    pub path: String,
    pub category: String,
    pub reason: String,
    pub advice: Option<String>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct ErrorSummary {
    pub category: String,
    pub message: String,
    pub advice: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Job {
    pub id: u64,
    pub target: String,
    pub sub: Option<String>,
    pub selected_items: Option<Vec<String>>,
    pub apfs_thin: Option<(u64, u32)>,
    pub confirmations_required: Vec<ConfirmationRequirement>,
    pub confirmed_warnings: Vec<String>,
    pub skipped_details: Vec<SkippedDetail>,
    pub error_summary: Option<ErrorSummary>,
    pub sudo_commands: Vec<String>,
    pub state: JobState,
    pub latest_digest: Option<ProgressDigest>,
    pub async_preview: bool,
    pub events: VecDeque<String>,
    pub total_events: u64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct JobView {
    pub id: u64,
    pub target: String,
    pub sub: Option<String>,
    pub selected_items: Option<Vec<String>>,
    pub confirmations_required: Vec<ConfirmationRequirement>,
    pub skipped_details: Vec<SkippedDetail>,
    pub error_summary: Option<ErrorSummary>,
    pub sudo_commands: Vec<String>,
    pub state: String,
    pub freed_bytes: u64,
    pub skipped: usize,
    pub uses_trash: bool,
    pub removal: Removal,
    pub latest_digest: Option<ProgressDigest>,
    #[serde(skip)]
    pub async_preview: bool,
    pub events_tail: Vec<String>,
    pub event_count: u64,
}

impl Job {
    fn view(&self) -> JobView {
        let (freed_bytes, skipped) = match &self.state {
            JobState::Preview {
                dry_freed,
                dry_skipped,
            } => (*dry_freed, *dry_skipped),
            JobState::Done { freed, skipped, .. } => (*freed, *skipped),
            _ => (0, 0),
        };
        JobView {
            id: self.id,
            target: self.target.clone(),
            sub: self.sub.clone(),
            selected_items: self.selected_items.clone(),
            confirmations_required: self.confirmations_required.clone(),
            skipped_details: self.skipped_details.clone(),
            error_summary: self.error_summary.clone(),
            sudo_commands: self.sudo_commands.clone(),
            state: self.state.name().to_string(),
            freed_bytes,
            skipped,
            uses_trash: matches!(
                &self.state,
                JobState::Done {
                    uses_trash: true,
                    ..
                }
            ),
            removal: match &self.state {
                JobState::Done { removal, .. } => *removal,
                _ => Removal::Unknown,
            },
            latest_digest: self.latest_digest.clone(),
            async_preview: self.async_preview,
            events_tail: self.events.iter().cloned().collect(),
            event_count: self.total_events,
        }
    }
}

#[derive(Debug, Default)]
pub struct JobRegistry {
    pub jobs: VecDeque<Job>,
    pub running: HashSet<String>,
    pub next_id: u64,
}

impl JobRegistry {
    fn find_mut(&mut self, id: u64) -> Option<&mut Job> {
        self.jobs.iter_mut().find(|j| j.id == id)
    }

    fn find(&self, id: u64) -> Option<&Job> {
        self.jobs.iter().find(|j| j.id == id)
    }

    fn evict_if_full(&mut self) -> Result<(), WebError> {
        if self.jobs.len() < MAX_JOBS {
            return Ok(());
        }
        if let Some(pos) = self.jobs.iter().position(|j| j.state.is_terminal()) {
            self.jobs.remove(pos);
            return Ok(());
        }
        if let Some(pos) = self
            .jobs
            .iter()
            .position(|j| matches!(j.state, JobState::Preview { .. }))
        {
            self.jobs.remove(pos);
            return Ok(());
        }
        Err(WebError::TooManyStreams)
    }

    pub fn clean_params(&self, id: u64) -> Option<(String, WebCleanParams)> {
        self.find(id).map(|job| {
            (
                job.target.clone(),
                WebCleanParams {
                    sub: job.sub.clone(),
                    selected_items: job.selected_items.clone(),
                    approved_confirmations: job.confirmed_warnings.clone(),
                    apfs_thin: job.apfs_thin,
                },
            )
        })
    }

    pub fn submit(&mut self, target: &str, sub: Option<&str>) -> Result<u64, WebError> {
        self.submit_with_options(target, sub, None, None, Vec::new())
    }

    pub fn submit_with_options(
        &mut self,
        target: &str,
        sub: Option<&str>,
        selected_items: Option<Vec<String>>,
        apfs_thin: Option<(u64, u32)>,
        confirmations_required: Vec<ConfirmationRequirement>,
    ) -> Result<u64, WebError> {
        if self.running.contains(target) {
            return Err(WebError::Conflict {
                code: "already_running",
            });
        }
        self.evict_if_full()?;
        let id = self.next_id;
        self.next_id += 1;
        self.jobs.push_back(Job {
            id,
            target: target.to_string(),
            sub: sub.map(|s| s.to_string()),
            selected_items,
            apfs_thin,
            confirmations_required,
            confirmed_warnings: Vec::new(),
            skipped_details: Vec::new(),
            error_summary: None,
            sudo_commands: Vec::new(),
            state: JobState::Preview {
                dry_freed: 0,
                dry_skipped: 0,
            },
            latest_digest: None,
            async_preview: false,
            events: VecDeque::new(),
            total_events: 0,
        });
        Ok(id)
    }

    pub fn submit_preview(&mut self, target: &str, sub: Option<&str>) -> Result<u64, WebError> {
        self.submit_preview_with_options(target, sub, None, None, Vec::new())
    }

    pub fn submit_preview_with_options(
        &mut self,
        target: &str,
        sub: Option<&str>,
        selected_items: Option<Vec<String>>,
        apfs_thin: Option<(u64, u32)>,
        confirmations_required: Vec<ConfirmationRequirement>,
    ) -> Result<u64, WebError> {
        if self.running.contains(target) {
            return Err(WebError::Conflict {
                code: "already_running",
            });
        }
        self.evict_if_full()?;
        let id = self.next_id;
        self.next_id += 1;
        self.jobs.push_back(Job {
            id,
            target: target.to_string(),
            sub: sub.map(|s| s.to_string()),
            selected_items,
            apfs_thin,
            confirmations_required,
            confirmed_warnings: Vec::new(),
            skipped_details: Vec::new(),
            error_summary: None,
            sudo_commands: Vec::new(),
            state: JobState::Previewing,
            latest_digest: None,
            async_preview: true,
            events: VecDeque::new(),
            total_events: 0,
        });
        Ok(id)
    }

    pub fn set_preview(&mut self, id: u64, freed: u64, skipped: usize) {
        if let Some(job) = self.find_mut(id) {
            if matches!(job.state, JobState::Preview { .. }) {
                job.state = JobState::Preview {
                    dry_freed: freed,
                    dry_skipped: skipped,
                };
            }
        }
    }

    pub fn set_preview_details(
        &mut self,
        id: u64,
        freed: u64,
        skipped: usize,
        confirmations: Vec<ConfirmationRequirement>,
        skipped_details: Vec<SkippedDetail>,
        sudo_commands: Vec<String>,
    ) {
        if let Some(job) = self.find_mut(id) {
            if matches!(job.state, JobState::Preview { .. }) {
                job.state = JobState::Preview {
                    dry_freed: freed,
                    dry_skipped: skipped,
                };
                job.confirmations_required = confirmations;
                job.skipped_details = skipped_details;
                job.sudo_commands = sudo_commands;
            }
        }
    }

    pub fn finish_preview(&mut self, id: u64, freed: u64, skipped: usize) -> bool {
        if let Some(job) = self.find_mut(id) {
            if matches!(job.state, JobState::Previewing) {
                job.state = JobState::Preview {
                    dry_freed: freed,
                    dry_skipped: skipped,
                };
                return true;
            }
        }
        false
    }

    pub fn finish_preview_with_details(
        &mut self,
        id: u64,
        freed: u64,
        skipped: usize,
        confirmations: Vec<ConfirmationRequirement>,
        skipped_details: Vec<SkippedDetail>,
        sudo_commands: Vec<String>,
    ) -> bool {
        if let Some(job) = self.find_mut(id) {
            if matches!(job.state, JobState::Previewing) {
                job.state = JobState::Preview {
                    dry_freed: freed,
                    dry_skipped: skipped,
                };
                job.confirmations_required = confirmations;
                job.skipped_details = skipped_details;
                job.sudo_commands = sudo_commands;
                return true;
            }
        }
        false
    }

    pub fn fail_preview(&mut self, id: u64) -> bool {
        if let Some(job) = self.find_mut(id) {
            if matches!(job.state, JobState::Previewing) {
                job.state = JobState::Cancelled;
                return true;
            }
        }
        false
    }

    pub fn fail_preview_with_summary(&mut self, id: u64, summary: ErrorSummary) -> bool {
        if let Some(job) = self.find_mut(id) {
            if matches!(job.state, JobState::Previewing) {
                job.error_summary = Some(summary);
                job.state = JobState::Cancelled;
                return true;
            }
        }
        false
    }

    pub fn confirm(&mut self, id: u64) -> Result<(), WebError> {
        self.confirm_with_warnings(id, Vec::new())
    }

    pub fn confirm_with_warnings(
        &mut self,
        id: u64,
        approved: Vec<String>,
    ) -> Result<(), WebError> {
        let (target, missing_titles) = match self.find(id) {
            Some(job) => match &job.state {
                JobState::Preview { .. } => {
                    let missing: Vec<String> = job
                        .confirmations_required
                        .iter()
                        .filter(|req| !approved.iter().any(|a| a == &req.id))
                        .map(|req| req.title.clone())
                        .collect();
                    (job.target.clone(), missing)
                }
                _ => {
                    return Err(WebError::Conflict {
                        code: "invalid_state",
                    });
                }
            },
            None => return Err(WebError::NotFound),
        };
        if self.running.contains(&target) {
            return Err(WebError::Conflict {
                code: "already_running",
            });
        }
        if !missing_titles.is_empty() {
            return Err(WebError::BadRequest {
                code: "confirmation_required",
                message: format!("確認が必要です: {}", missing_titles.join("、")),
            });
        }
        match self.find_mut(id) {
            Some(job) => {
                job.confirmed_warnings = approved;
                job.state = JobState::Running;
                job.async_preview = false;
                self.running.insert(target);
                Ok(())
            }
            None => Err(WebError::NotFound),
        }
    }

    pub fn cancel(&mut self, id: u64) -> Result<(), WebError> {
        let job = self.find_mut(id).ok_or(WebError::NotFound)?;
        match &job.state {
            JobState::Preview { .. } | JobState::Previewing => {
                job.state = JobState::Cancelled;
                Ok(())
            }
            _ => Err(WebError::Conflict {
                code: "invalid_state",
            }),
        }
    }

    pub fn get(&self, id: u64) -> Option<JobView> {
        self.find(id).map(Job::view)
    }

    pub fn push_event(&mut self, id: u64, frame: String) {
        if let Some(job) = self.find_mut(id) {
            if job.events.len() >= MAX_EVENTS {
                job.events.pop_front();
            }
            job.events.push_back(frame);
            job.total_events += 1;
        }
    }

    pub fn push_digest(&mut self, id: u64, digest: ProgressDigest) {
        let json = serde_json::to_string(&digest).unwrap_or_else(|_| "{}".to_string());
        if let Some(job) = self.find_mut(id) {
            job.latest_digest = Some(digest);
        }
        self.push_event(id, format_event("digest", &json));
    }

    pub fn finish(&mut self, id: u64, freed: u64, skipped: usize, uses_trash: bool) {
        self.finish_with_details(
            id,
            freed,
            skipped,
            uses_trash,
            Removal::from_evidence(freed, uses_trash),
            Vec::new(),
            None,
            Vec::new(),
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn finish_with_details(
        &mut self,
        id: u64,
        freed: u64,
        skipped: usize,
        uses_trash: bool,
        removal: Removal,
        skipped_details: Vec<SkippedDetail>,
        error_summary: Option<ErrorSummary>,
        sudo_commands: Vec<String>,
    ) {
        if let Some(job) = self.find_mut(id) {
            let target = job.target.clone();
            job.state = JobState::Done {
                freed,
                skipped,
                uses_trash,
                removal,
            };
            job.skipped_details = skipped_details;
            job.error_summary = error_summary;
            job.sudo_commands = sudo_commands;
            self.running.remove(&target);
        }
    }
}

#[derive(Debug, Default)]
pub struct ScanStreamState {
    pub active: bool,
    pub latest_digest: Option<ProgressDigest>,
    pub events: VecDeque<String>,
    pub total_events: u64,
    pub run_id: u64,
    pub run_start_seq: u64,
}

impl ScanStreamState {
    pub fn start_run(&mut self) -> u64 {
        self.active = true;
        self.run_id += 1;
        self.run_start_seq = self.total_events;
        self.latest_digest = None;
        self.run_id
    }

    pub fn push_event(&mut self, frame: String) {
        if self.events.len() >= MAX_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(frame);
        self.total_events += 1;
    }

    pub fn push_digest(&mut self, digest: ProgressDigest) {
        let json = serde_json::to_string(&digest).unwrap_or_else(|_| "{}".to_string());
        self.latest_digest = Some(digest);
        self.push_event(format_event("digest", &json));
    }

    pub fn finish_run(&mut self, total_bytes: u64, count: usize) {
        self.active = false;
        let payload = serde_json::json!({
            "total_reclaimable_bytes": total_bytes,
            "count": count,
        })
        .to_string();
        self.push_event(format_event("done", &payload));
    }
}

#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct ExploreItemView {
    /// Sanitized display path inside home (`~/...`) — canonical UI & API identifier.
    pub display_path: String,
    #[serde(skip)]
    pub abs_path: PathBuf,
    pub size_bytes: u64,
    pub managed_target: Option<String>,
    /// None = 第1階層、Some = 第2階層の親サイズ。
    pub parent_size_bytes: Option<u64>,
}

#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct ExploreCleanPreviewItem {
    pub display_path: String,
    pub size_bytes: u64,
}

#[derive(Debug, Default)]
pub struct ExploreStreamState {
    pub active: bool,
    pub clean_active: bool,
    pub preset: String,
    pub latest_digest: Option<ProgressDigest>,
    pub events: VecDeque<String>,
    pub total_events: u64,
    pub run_id: u64,
    pub run_start_seq: u64,
    pub computed_at_secs: Option<u64>,
    pub managed: Vec<ExploreItemView>,
    pub unmanaged: Vec<ExploreItemView>,
}

impl ExploreStreamState {
    pub fn start_run(&mut self, preset: &str) -> u64 {
        self.active = true;
        self.preset = preset.to_string();
        self.run_id += 1;
        self.run_start_seq = self.total_events;
        self.latest_digest = None;
        self.run_id
    }

    pub fn push_event(&mut self, frame: String) {
        if self.events.len() >= MAX_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(frame);
        self.total_events += 1;
    }

    pub fn push_digest(&mut self, digest: ProgressDigest) {
        let json = serde_json::to_string(&digest).unwrap_or_else(|_| "{}".to_string());
        self.latest_digest = Some(digest);
        self.push_event(format_event("digest", &json));
    }

    pub fn finish_run(
        &mut self,
        managed: Vec<ExploreItemView>,
        unmanaged: Vec<ExploreItemView>,
        computed_at_secs: u64,
    ) {
        let managed_count = managed.len();
        let unmanaged_count = unmanaged.len();
        let total_bytes = managed
            .iter()
            .chain(unmanaged.iter())
            .fold(0u64, |acc, item| acc.saturating_add(item.size_bytes));
        self.managed = managed;
        self.unmanaged = unmanaged;
        self.computed_at_secs = Some(computed_at_secs);
        self.active = false;
        let payload = serde_json::json!({
            "preset": self.preset,
            "managed_count": managed_count,
            "unmanaged_count": unmanaged_count,
            "total_bytes": total_bytes,
        })
        .to_string();
        self.push_event(format_event("done", &payload));
    }

    pub fn remove_unmanaged_paths(&mut self, removed_abs_paths: &HashSet<PathBuf>) {
        self.unmanaged
            .retain(|item| !removed_abs_paths.contains(&item.abs_path));
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct BatchItemSpec {
    pub target: String,
    pub sub: Option<String>,
    pub items: Option<Vec<String>>,
    pub thin: Option<(u64, u32)>,
}

#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct PreviewSummary {
    pub freed_bytes: u64,
    pub skipped: usize,
    pub confirmations_required: Vec<ConfirmationRequirement>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct BatchItemResult {
    pub target: String,
    pub sub: Option<String>,
    pub job_id: Option<u64>,
    pub preview: Option<PreviewSummary>,
    pub error: Option<String>,
    pub error_summary: Option<ErrorSummary>,
}

#[derive(Debug, Clone)]
pub struct Batch {
    pub id: u64,
    pub items: Vec<BatchItemSpec>,
    pub state: String,
    pub latest_digest: Option<ProgressDigest>,
    pub results: Vec<BatchItemResult>,
    pub events: VecDeque<String>,
    pub total_events: u64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct BatchView {
    pub id: u64,
    pub state: String,
    pub latest_digest: Option<ProgressDigest>,
    pub results: Vec<BatchItemResult>,
    pub events_tail: Vec<String>,
    pub event_count: u64,
}

impl Batch {
    fn view(&self) -> BatchView {
        BatchView {
            id: self.id,
            state: self.state.clone(),
            latest_digest: self.latest_digest.clone(),
            results: self.results.clone(),
            events_tail: self.events.iter().cloned().collect(),
            event_count: self.total_events,
        }
    }
}

#[derive(Debug, Default)]
pub struct BatchRegistry {
    pub batches: VecDeque<Batch>,
    pub next_id: u64,
}

impl BatchRegistry {
    fn find_mut(&mut self, id: u64) -> Option<&mut Batch> {
        self.batches.iter_mut().find(|b| b.id == id)
    }

    fn find(&self, id: u64) -> Option<&Batch> {
        self.batches.iter().find(|b| b.id == id)
    }

    pub fn create(&mut self, items: Vec<BatchItemSpec>) -> Result<u64, WebError> {
        if self.batches.len() >= MAX_BATCHES {
            if let Some(pos) = self.batches.iter().position(|b| b.state != "previewing") {
                self.batches.remove(pos);
            } else {
                return Err(WebError::TooManyStreams);
            }
        }
        let id = self.next_id;
        self.next_id += 1;
        self.batches.push_back(Batch {
            id,
            items,
            state: "previewing".to_string(),
            latest_digest: None,
            results: Vec::new(),
            events: VecDeque::new(),
            total_events: 0,
        });
        Ok(id)
    }

    pub fn get(&self, id: u64) -> Option<BatchView> {
        self.find(id).map(Batch::view)
    }

    pub fn items(&self, id: u64) -> Option<Vec<BatchItemSpec>> {
        self.find(id).map(|b| b.items.clone())
    }

    pub fn push_event(&mut self, id: u64, frame: String) {
        if let Some(batch) = self.find_mut(id) {
            if batch.events.len() >= MAX_EVENTS {
                batch.events.pop_front();
            }
            batch.events.push_back(frame);
            batch.total_events += 1;
        }
    }

    pub fn push_digest(&mut self, id: u64, digest: ProgressDigest) {
        let json = serde_json::to_string(&digest).unwrap_or_else(|_| "{}".to_string());
        if let Some(batch) = self.find_mut(id) {
            batch.latest_digest = Some(digest);
        }
        self.push_event(id, format_event("digest", &json));
    }

    pub fn record_item(&mut self, id: u64, item: BatchItemResult) {
        if let Some(batch) = self.find_mut(id) {
            batch.results.push(item);
        }
    }

    pub fn finish(&mut self, id: u64, has_fatal_error: bool) {
        let count = {
            let Some(batch) = self.find_mut(id) else {
                return;
            };
            batch.state = if has_fatal_error {
                "error".to_string()
            } else {
                "ready".to_string()
            };
            batch.results.len()
        };
        let state_str = if has_fatal_error { "error" } else { "ready" };
        let payload = serde_json::json!({
            "batch_id": id,
            "state": state_str,
            "count": count,
        })
        .to_string();
        self.push_event(id, format_event("done", &payload));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submit_assigns_incrementing_ids_in_preview() {
        let mut reg = JobRegistry::default();
        let a = reg.submit("uv", None).unwrap();
        let b = reg.submit("brew", None).unwrap();
        assert_eq!((a, b), (0, 1));
        let view = reg.get(a).unwrap();
        assert_eq!(view.state, "preview");
        assert_eq!(view.target, "uv");
    }

    #[test]
    fn duplicate_running_target_conflicts() {
        let mut reg = JobRegistry::default();
        let id = reg.submit("uv", None).unwrap();
        reg.confirm(id).unwrap();
        let err = reg.submit("uv", None).unwrap_err();
        assert!(matches!(
            err,
            WebError::Conflict {
                code: "already_running"
            }
        ));
    }

    #[test]
    fn preview_allows_resubmit_while_running_blocks() {
        let mut reg = JobRegistry::default();
        reg.submit("uv", None).unwrap();
        assert!(reg.submit("uv", None).is_ok());
    }

    #[test]
    fn submit_submit_confirm_confirm_second_conflicts() {
        let mut reg = JobRegistry::default();
        let first = reg.submit("uv", None).unwrap();
        let second = reg.submit("uv", None).unwrap();
        reg.confirm(first).unwrap();
        let err = reg.confirm(second).unwrap_err();
        assert!(matches!(
            err,
            WebError::Conflict {
                code: "already_running"
            }
        ));
    }

    #[test]
    fn confirm_moves_preview_to_running() {
        let mut reg = JobRegistry::default();
        let id = reg.submit("uv", None).unwrap();
        reg.set_preview(id, 100, 2);
        reg.confirm(id).unwrap();
        assert!(reg.running.contains("uv"));
        let view = reg.get(id).unwrap();
        assert_eq!(view.state, "running");
    }

    #[test]
    fn confirm_from_wrong_state_conflicts() {
        let mut reg = JobRegistry::default();
        let id = reg.submit("uv", None).unwrap();
        reg.confirm(id).unwrap();
        let err = reg.confirm(id).unwrap_err();
        assert!(matches!(
            err,
            WebError::Conflict {
                code: "invalid_state"
            }
        ));
    }

    #[test]
    fn confirm_unknown_is_not_found() {
        let mut reg = JobRegistry::default();
        assert!(matches!(reg.confirm(99), Err(WebError::NotFound)));
    }

    #[test]
    fn cancel_preview_marks_cancelled() {
        let mut reg = JobRegistry::default();
        let id = reg.submit("uv", None).unwrap();
        reg.cancel(id).unwrap();
        assert_eq!(reg.get(id).unwrap().state, "cancelled");
    }

    #[test]
    fn cancel_running_is_invalid_state() {
        let mut reg = JobRegistry::default();
        let id = reg.submit("uv", None).unwrap();
        reg.confirm(id).unwrap();
        let err = reg.cancel(id).unwrap_err();
        assert!(matches!(
            err,
            WebError::Conflict {
                code: "invalid_state"
            }
        ));
    }

    #[test]
    fn events_cap_at_32() {
        let mut reg = JobRegistry::default();
        let id = reg.submit("uv", None).unwrap();
        for i in 0..40 {
            reg.push_event(id, format!("e{i}"));
        }
        let view = reg.get(id).unwrap();
        assert_eq!(view.events_tail.len(), 32);
        assert_eq!(view.events_tail[0], "e8");
        assert_eq!(view.event_count, 40);
    }

    #[test]
    fn jobs_cap_evicts_oldest_terminal_first() {
        let mut reg = JobRegistry::default();
        for i in 0..32 {
            let id = reg.submit(&format!("t{i}"), None).unwrap();
            reg.cancel(id).unwrap();
        }
        assert_eq!(reg.jobs.len(), 32);
        let id = reg.submit("new", None).unwrap();
        assert_eq!(reg.jobs.len(), 32);
        assert!(reg.get(0).is_none());
        assert!(reg.get(id).is_some());
    }

    #[test]
    fn jobs_cap_never_evicts_running() {
        let mut reg = JobRegistry::default();
        for i in 0..32 {
            let id = reg.submit(&format!("t{i}"), None).unwrap();
            reg.confirm(id).unwrap();
        }
        assert!(matches!(
            reg.submit("overflow", None),
            Err(WebError::TooManyStreams)
        ));
    }

    #[test]
    fn finish_records_done_and_releases_target() {
        let mut reg = JobRegistry::default();
        let id = reg.submit("uv", None).unwrap();
        reg.confirm(id).unwrap();
        reg.finish(id, 500, 1, true);
        let view = reg.get(id).unwrap();
        assert_eq!(view.state, "done");
        assert_eq!(view.freed_bytes, 500);
        assert_eq!(view.skipped, 1);
        assert!(!reg.running.contains("uv"));
        assert!(reg.submit("uv", None).is_ok());
    }

    #[test]
    fn digest_collector_throttles_1000_fast_ticks_and_caps_recent_items_at_5() {
        let mut c = DigestCollector::new("clean", "logs");
        let init = c.record_init("logs", 1000, Duration::ZERO);
        assert_eq!(init.seq, 1);
        assert_eq!(init.phase, "clean");

        let mut emitted = Vec::new();
        for i in 1..=1000 {
            let elapsed = Duration::from_millis((i / 10) as u64); // max 100ms < 250ms
            if let Some(d) = c.record_tick(&format!("old-{i}.log"), i, 1024, elapsed) {
                emitted.push(d);
            }
        }
        // Bounded well below 1,000 (first item + every 50 items + completion = 21)
        assert!(
            emitted.len() <= 25 && emitted.len() >= 2,
            "unexpected emit count: {}",
            emitted.len()
        );
        let last = emitted.last().unwrap();
        assert_eq!(last.completed, 1000);
        assert_eq!(last.total, 1000);
        assert_eq!(last.bytes_so_far, 1000 * 1024);
        assert_eq!(last.recent_items.len(), 5);
        assert_eq!(
            last.recent_items,
            vec![
                "old-996.log",
                "old-997.log",
                "old-998.log",
                "old-999.log",
                "old-1000.log"
            ]
        );
        // Monotonic seq
        for w in emitted.windows(2) {
            assert!(w[1].seq > w[0].seq);
        }
    }

    #[test]
    fn digest_collector_emits_on_250ms_and_heartbeat_at_1000ms() {
        let mut c = DigestCollector::new("clean", "brew");
        let d0 = c.record_init("brew", 10, Duration::ZERO);
        assert_eq!(d0.seq, 1);

        // First tick emits immediately
        let d1 = c
            .record_tick("a.tar.gz", 1, 512, Duration::from_millis(10))
            .expect("first tick emits");
        assert_eq!(d1.seq, 2);

        // Second tick within 250ms is throttled
        assert!(c
            .record_tick("b.tar.gz", 2, 512, Duration::from_millis(100))
            .is_none());

        // Tick >= 250ms after d1 emits
        let d2 = c
            .record_tick("c.tar.gz", 3, 512, Duration::from_millis(300))
            .expect("250ms elapsed emits");
        assert_eq!(d2.seq, 3);
        assert_eq!(d2.bytes_so_far, 1536);

        // Heartbeat before 1000ms is suppressed
        assert!(c.record_heartbeat(Duration::from_millis(1200)).is_none());

        // Heartbeat >= 1000ms after d2 emits with updated elapsed_secs
        let hb = c
            .record_heartbeat(Duration::from_millis(1350))
            .expect("1000ms heartbeat emits");
        assert_eq!(hb.seq, 4);
        assert_eq!(hb.elapsed_secs, 1);
    }

    #[test]
    fn safe_display_name_strips_os_paths() {
        assert_eq!(
            safe_display_name(Path::new("/tmp/secret/dir/cache.bin")),
            "cache.bin"
        );
        assert_eq!(safe_display_name(Path::new("/")), "item");
        assert_eq!(sanitize_label("/Users/alice/.cache/uv"), "uv");
    }

    #[test]
    fn job_registry_push_digest_and_previewing_lifecycle() {
        let mut reg = JobRegistry::default();
        let id = reg.submit_preview("logs", None).unwrap();
        assert_eq!(reg.get(id).unwrap().state, "previewing");
        // Cannot confirm while still previewing
        assert!(matches!(
            reg.confirm(id),
            Err(WebError::Conflict {
                code: "invalid_state"
            })
        ));
        let mut c = DigestCollector::new("preview", "logs");
        let d = c.record_init("logs", 1, Duration::ZERO);
        reg.push_digest(id, d.clone());
        let view = reg.get(id).unwrap();
        assert_eq!(view.latest_digest, Some(d));
        assert_eq!(view.event_count, 1);
        assert!(view.events_tail[0].starts_with("event: digest\n"));
        assert!(reg.finish_preview(id, 4096, 1));
        assert_eq!(reg.get(id).unwrap().state, "preview");
        assert_eq!(reg.get(id).unwrap().freed_bytes, 4096);
        reg.confirm(id).unwrap();
        assert!(!reg.get(id).unwrap().async_preview);
    }

    #[test]
    fn scan_stream_state_caps_events_at_32_and_tracks_runs() {
        let mut scan = ScanStreamState::default();
        let r1 = scan.start_run();
        assert_eq!(r1, 1);
        assert!(scan.active);
        let mut c = DigestCollector::new("scan", "scan");
        for i in 1..=40 {
            let d = c.record_snapshot_tick(
                &format!("t{i}"),
                i,
                40,
                (i * 100) as u64,
                Duration::from_secs(i as u64),
            );
            if let Some(d) = d {
                scan.push_digest(d);
            }
        }
        scan.finish_run(4000, 40);
        assert!(!scan.active);
        assert_eq!(scan.events.len(), 32);
        assert!(scan.events.back().unwrap().starts_with("event: done\n"));
    }

    #[test]
    fn batch_registry_creates_tracks_and_evicts() {
        let mut reg = BatchRegistry::default();
        let id = reg
            .create(vec![BatchItemSpec {
                target: "uv".to_string(),
                sub: None,
                items: None,
                thin: None,
            }])
            .unwrap();
        assert_eq!(reg.get(id).unwrap().state, "previewing");
        reg.record_item(
            id,
            BatchItemResult {
                target: "uv".to_string(),
                sub: None,
                job_id: Some(0),
                preview: Some(PreviewSummary {
                    freed_bytes: 128,
                    skipped: 0,
                    confirmations_required: Vec::new(),
                }),
                error: None,
                error_summary: None,
            },
        );
        reg.finish(id, false);
        let view = reg.get(id).unwrap();
        assert_eq!(view.state, "ready");
        assert_eq!(view.results.len(), 1);
        assert!(view
            .events_tail
            .last()
            .unwrap()
            .starts_with("event: done\n"));
    }

    #[test]
    fn digest_collector_record_sub_tick_preserves_completed_and_monotonic_seq() {
        let mut c = DigestCollector::new("preview", "uv");
        let d0 = c.record_init("uv", 3, Duration::ZERO);
        c.set_target("brew", 3);
        c.set_progress(1, 3, 1000);
        let d1 = c.force_digest(Duration::from_millis(10));
        assert_eq!(d1.completed, 1);

        // Fast sub-tick (<250ms) throttled, slow sub-tick (>=250ms) emits without resetting completed
        assert!(c
            .record_sub_tick("fast.tar.gz", 100, Duration::from_millis(50))
            .is_none());
        let d2 = c
            .record_sub_tick("/tmp/secret/slow.tar.gz", 250, Duration::from_millis(300))
            .expect("250ms sub-tick emits");
        assert_eq!(d2.completed, 1, "sub-tick must not reset completed to 0");
        assert_eq!(d2.total, 3);
        assert_eq!(d2.bytes_so_far, 1350);
        assert!(d2.recent_items.contains(&"slow.tar.gz".to_string()));
        assert!(d2.seq > d1.seq && d1.seq > d0.seq);

        // Finishing the batch item with slightly lower clean-reported total keeps bytes monotonic
        let d3 = c
            .record_snapshot_tick("brew", 2, 3, 1200, Duration::from_millis(600))
            .expect("snapshot tick emits");
        assert_eq!(d3.completed, 2);
        assert_eq!(d3.bytes_so_far, 1350);
    }

    #[test]
    fn digest_collector_record_snapshot_tick_guards_against_out_of_order_regression() {
        let mut c = DigestCollector::new("scan", "scan");
        c.record_init("scan", 4, Duration::ZERO);
        let d1 = c
            .record_snapshot_tick("brew", 3, 4, 5000, Duration::from_millis(300))
            .expect("emits");
        assert_eq!(d1.completed, 3);
        assert_eq!(d1.bytes_so_far, 5000);

        // Out-of-order completion from rayon with smaller completed / total_bytes
        let d2 = c
            .record_snapshot_tick("uv", 2, 4, 2000, Duration::from_millis(600))
            .expect("emits");
        assert_eq!(d2.completed, 3);
        assert_eq!(d2.bytes_so_far, 5000);
    }

    #[test]
    fn job_registry_fail_preview_returns_false_when_already_cancelled() {
        let mut reg = JobRegistry::default();
        let id1 = reg.submit_preview("uv", None).unwrap();
        assert!(reg.fail_preview(id1));
        assert_eq!(reg.get(id1).unwrap().state, "cancelled");
        assert!(!reg.fail_preview(id1));

        let id2 = reg.submit_preview("brew", None).unwrap();
        reg.cancel(id2).unwrap();
        assert!(!reg.fail_preview(id2));
    }

    #[test]
    fn confirm_with_warnings_requires_all_confirmations_and_preserves_preview_state() {
        let mut reg = JobRegistry::default();
        let reqs = vec![
            ConfirmationRequirement {
                id: "apfs_snapshot_urgency_4".to_string(),
                target: "apfs-snapshot".to_string(),
                title: "緊急度 4".to_string(),
                message: "バックアップ中断".to_string(),
            },
            ConfirmationRequirement {
                id: "extra_check".to_string(),
                target: "apfs-snapshot".to_string(),
                title: "追加確認".to_string(),
                message: "確認".to_string(),
            },
        ];
        let id = reg
            .submit_with_options("apfs-snapshot", None, None, Some((1_000_000_000, 4)), reqs)
            .unwrap();
        let err = reg
            .confirm_with_warnings(id, vec!["apfs_snapshot_urgency_4".to_string()])
            .unwrap_err();
        assert!(matches!(
            err,
            WebError::BadRequest {
                code: "confirmation_required",
                ..
            }
        ));
        assert_eq!(reg.get(id).unwrap().state, "preview");
        assert!(!reg.running.contains("apfs-snapshot"));

        reg.confirm_with_warnings(
            id,
            vec![
                "apfs_snapshot_urgency_4".to_string(),
                "extra_check".to_string(),
            ],
        )
        .unwrap();
        assert_eq!(reg.get(id).unwrap().state, "running");
        assert!(reg.running.contains("apfs-snapshot"));
        let (target, params) = reg.clean_params(id).unwrap();
        assert_eq!(target, "apfs-snapshot");
        assert_eq!(params.apfs_thin, Some((1_000_000_000, 4)));
        assert_eq!(
            params.approved_confirmations,
            vec!["apfs_snapshot_urgency_4", "extra_check"]
        );
    }

    #[test]
    fn fail_preview_with_summary_records_summary_only_from_previewing() {
        let mut reg = JobRegistry::default();
        let id = reg.submit_preview("uv", None).unwrap();
        let summary = ErrorSummary {
            category: "command_failed".to_string(),
            message: "エラー".to_string(),
            advice: Some("再試行".to_string()),
        };
        assert!(reg.fail_preview_with_summary(id, summary.clone()));
        let view = reg.get(id).unwrap();
        assert_eq!(view.state, "cancelled");
        assert_eq!(view.error_summary, Some(summary.clone()));
        assert!(!reg.fail_preview_with_summary(id, summary));
    }

    #[test]
    fn finish_with_details_exposes_structured_fields_without_leaking_apfs_thin() {
        let mut reg = JobRegistry::default();
        let id = reg
            .submit_with_options(
                "apfs-snapshot",
                None,
                Some(vec!["snap-1".to_string()]),
                Some((500_000_000, 3)),
                Vec::new(),
            )
            .unwrap();
        reg.confirm(id).unwrap();
        let details = vec![SkippedDetail {
            path: "2026-05-10-120000".to_string(),
            category: "reason".to_string(),
            reason: "root権限が必要です".to_string(),
            advice: None,
            detail: None,
        }];
        let cmds = vec!["sudo tmutil deletelocalsnapshots 2026-05-10-120000".to_string()];
        reg.finish_with_details(
            id,
            0,
            1,
            false,
            Removal::Nothing,
            details.clone(),
            None,
            cmds.clone(),
        );
        let view = reg.get(id).unwrap();
        assert_eq!(view.selected_items, Some(vec!["snap-1".to_string()]));
        assert_eq!(view.skipped_details, details);
        assert_eq!(view.sudo_commands, cmds);
        assert!(!view.uses_trash);
        let serialized = serde_json::to_string(&view).unwrap();
        assert!(!serialized.contains("apfs_thin"));
        assert!(!serialized.contains("confirmed_warnings"));
    }

    #[test]
    fn explore_stream_state_tracks_runs_caps_events_and_skips_abs_path() {
        let mut ex = ExploreStreamState::default();
        assert_eq!(ex.start_run("default"), 1);
        assert!(ex.active);
        assert_eq!(ex.preset, "default");

        let mut c = DigestCollector::new("explore", "default");
        for i in 1..=35 {
            if let Some(d) = c.record_snapshot_tick(
                &format!("dir-{i}"),
                i,
                35,
                (i * 1024) as u64,
                Duration::from_secs(i as u64),
            ) {
                ex.push_digest(d);
            }
        }
        let managed = vec![ExploreItemView {
            display_path: "~/.cache/uv".to_string(),
            abs_path: PathBuf::from("/Users/alice/.cache/uv"),
            size_bytes: 1024,
            managed_target: Some("uv".to_string()),
            parent_size_bytes: None,
        }];
        let unmanaged = vec![ExploreItemView {
            display_path: "~/.cache/huge".to_string(),
            abs_path: PathBuf::from("/Users/alice/.cache/huge"),
            size_bytes: 4096,
            managed_target: None,
            parent_size_bytes: None,
        }];
        ex.finish_run(managed, unmanaged, 1700000000);
        assert!(!ex.active);
        assert!(ex.events.len() <= MAX_EVENTS);
        assert!(ex.events.back().unwrap().starts_with("event: done\n"));

        let serialized = serde_json::to_string(&ex.unmanaged).unwrap();
        assert!(!serialized.contains("/Users/alice"));
        assert!(serialized.contains("~/.cache/huge"));

        let mut removed = HashSet::new();
        removed.insert(PathBuf::from("/Users/alice/.cache/huge"));
        ex.remove_unmanaged_paths(&removed);
        assert!(ex.unmanaged.is_empty());
    }
}
