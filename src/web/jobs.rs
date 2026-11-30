//! Job registry: Preview -> Running -> Done/Cancelled state machine.
//!
//! Owns the running-target set, the 32-job cap and the 32-frame event
//! window consumed by SSE. `confirm` is the only Preview -> Running edge.

use std::collections::{HashSet, VecDeque};

use crate::web::http::WebError;

const MAX_JOBS: usize = 32;
const MAX_EVENTS: usize = 32;

#[derive(Debug, Clone)]
pub enum JobState {
    Preview {
        dry_freed: u64,
        dry_skipped: usize,
    },
    Running,
    Done {
        freed: u64,
        skipped: usize,
        uses_trash: bool,
    },
    Cancelled,
}

impl JobState {
    fn name(&self) -> &'static str {
        match self {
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

#[derive(Debug, Clone)]
pub struct Job {
    pub id: u64,
    pub target: String,
    pub sub: Option<String>,
    pub state: JobState,
    pub events: VecDeque<String>,
    pub total_events: u64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct JobView {
    pub id: u64,
    pub target: String,
    pub sub: Option<String>,
    pub state: String,
    pub freed_bytes: u64,
    pub skipped: usize,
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
            state: self.state.name().to_string(),
            freed_bytes,
            skipped,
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

    pub fn submit(&mut self, target: &str, sub: Option<&str>) -> Result<u64, WebError> {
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
            state: JobState::Preview {
                dry_freed: 0,
                dry_skipped: 0,
            },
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

    pub fn confirm(&mut self, id: u64) -> Result<(), WebError> {
        let target = match self.find(id) {
            Some(job) => match &job.state {
                JobState::Preview { .. } => job.target.clone(),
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
        match self.find_mut(id) {
            Some(job) => {
                job.state = JobState::Running;
                self.running.insert(target);
                Ok(())
            }
            None => Err(WebError::NotFound),
        }
    }

    pub fn cancel(&mut self, id: u64) -> Result<(), WebError> {
        let job = self.find_mut(id).ok_or(WebError::NotFound)?;
        match &job.state {
            JobState::Preview { .. } => {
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

    pub fn finish(&mut self, id: u64, freed: u64, skipped: usize, uses_trash: bool) {
        if let Some(job) = self.find_mut(id) {
            let target = job.target.clone();
            job.state = JobState::Done {
                freed,
                skipped,
                uses_trash,
            };
            self.running.remove(&target);
        }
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
}
