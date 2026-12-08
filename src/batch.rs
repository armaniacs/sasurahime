//! Batch pipeline facade (PBI 2026-12-09-06 split): execution, reporting and
//! history live in [`crate::batch_run`], [`crate::batch_report`] and
//! [`crate::batch_history`]; this module only re-exports the public API so
//! every `batch::X` path keeps working unchanged.
//!
//! Exit-code contract (intentional asymmetry, formerly documented beside
//! `run_batch`'s doc): single-target reports are a CLI error custom
//! (`exit_code() != 0` -> exit 1 via `run_and_exit`), batch runs are
//! report-only (always exit 0). See [`crate::batch_run::run_batch`]'s doc.

pub use crate::batch_history::write_history_entry_if_needed;
pub use crate::batch_report::{
    freed_message, post_clean_note, render_skip_line, report_single_target, SingleTargetReport,
    SkipAdvice,
};
pub use crate::batch_run::{
    run_batch, run_selected_batch, BatchFailure, BatchOptions, BatchSummary,
};
