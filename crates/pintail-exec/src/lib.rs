//! Planner, optimizer, and vectorized executor for Pintail.

// Engine code reports through its result, its counters or the log; a line
// printed to the terminal is a leftover from debugging. The few traces an
// operator asks for by environment variable carry their own allowance.
#![cfg_attr(
    not(test),
    deny(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)
)]
mod calendar_locale;
pub use calendar_locale::{
    calendar_locale_name, session_calendar_locale, set_session_calendar_locale,
};

mod admission;
pub use admission::AdmissionCost;

pub mod array;
mod batch;
pub mod collation;
mod counters;
mod estimate;
mod execution;
mod explain;
mod expression;
use pintail_sql::json_field;
mod json_order;
mod logical;
mod optimizer;
mod plain_columns;
mod planning;
pub use planning::{PlanHeld, limit_statement_to, plan_within};
pub mod spill;
mod storage;
mod temporal_rewrite;

pub use batch::{
    BatchError, Cell, ColumnVector, DEFAULT_BATCH_ROWS, RecordBatch, SPILL_SERVE_BATCH_ROWS,
    SelectedRows, SelectionMask,
};
pub use counters::{ExecCounters, take_exec_counters};
pub use execution::compare_collated_text;
pub use execution::take_fold_phase_timings;
pub use execution::{
    BatchStream, ConversionWarning, DEFAULT_CTE_MAX_RECURSION_DEPTH, DEFAULT_MAX_ALLOWED_PACKET,
    ExecError, Execution, ExecutionCancellation, IntegerMembership, MemoryTracker, OutputField,
    PhysicalPlan, PhysicalPlanner, RegexError, ScanProvider, SpatialError, statement_is_cancelled,
    with_execution_cancellation,
};
pub use execution::{FoldedRound, ScanBatchFold, ScanBatchPlace};
pub use execution::{
    MemoryBudget, MemoryScope, init_block_cache, init_parallel_pool, init_shared_memory_budget,
    session_cte_max_recursion_depth, session_group_concat_max_len, session_max_allowed_packet,
    session_warning_counts, session_window_high_precision, set_session_cte_max_recursion_depth,
    set_session_group_concat_max_len, set_session_max_allowed_packet,
    set_session_window_high_precision, shared_memory_budget, take_session_conversion_warnings,
    take_session_division_warnings, take_session_group_concat_warnings,
};
pub use execution::{PathSwitch, parallel_pool_threads, path_switches};
pub use execution::{SettledMemoStats, settled_memo_stats};
pub use execution::{
    dependent_index_builds, dependent_index_declines, dependent_index_probes,
    dependent_memo_disabled, dependent_memo_hits, dependent_memo_misses, dependent_set_executions,
    dependent_subquery_executions, take_dependent_declines,
};
pub use explain::{
    ExplainError, check_explain_analyze, explain_analyze_statement,
    explain_analyze_statement_with_deadline, explain_statement, format_physical_plan,
    format_physical_plan_with_stats,
};
pub use logical::{JsonTableApply, LogicalPlan, LogicalPlanner, Scan};
pub use optimizer::{
    Optimizer, session_default_week_format, session_statement_date, session_time_zone_key,
    session_timestamp_micros, set_session_default_week_format, set_session_time_zone,
    set_session_timestamp_micros,
};
pub use pintail_store::STATEMENT_STACK_BYTES;
pub use storage::{PhysicalScanStats, SnapshotScanProvider};

pub use execution::cancel_query_under_memory_pressure;
pub use execution::{ExecutionProfile, OperatorProfile, ProfileSink, profiling_requested};

/// Writes one line of a trace an operator asked for through the
/// environment. The only place this crate prints.
#[allow(clippy::print_stderr)]
pub(crate) fn trace_line(line: std::fmt::Arguments<'_>) {
    eprintln!("{line}");
}
