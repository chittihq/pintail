//! Read-only `MySQL` wire protocol server for Pintail.

// Engine code reports through its result, its counters or the log; a line
// printed to the terminal is a leftover from debugging. The few traces an
// operator asks for by environment variable carry their own allowance.
#![cfg_attr(
    not(test),
    deny(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)
)]
/// The server's allocator: planning is measured through its counts.
#[cfg(test)]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

mod admission;
mod engine;
mod interruption;
mod limits;
mod observe;
mod plan_cache;
mod presentation;
mod replica_cache;
mod reporting;
mod result_rows;
mod server;
mod shared_query;
mod trace;

pub use admission::{
    DEFAULT_QUEUE_WAIT, QueryAdmission, QueryClass, QueryPermit, default_max_concurrent_queries,
    init_shared_admission, init_shared_admission_with_reserved, init_shared_admission_with_wait,
    shared_admission,
};
pub use engine::{
    Answer, DEFAULT_MAX_ROWS, DEFAULT_QUERY_MEMORY_LIMIT, InPlace, InlineAnswer, QueryError,
    QueryField, QueryOutput, QueryStats, ReplicaEngine, RowSink, SMALL_READ_ROWS,
    STREAM_AFTER_ROWS, SqlRejection, table_directory, take_small_read_seen,
};
pub mod managed_tls;

pub use interruption::{
    InterruptCause, InterruptDiagnostics, OperatorRows, OperatorTimes, TableState,
};

pub use limits::{
    DEFAULT_MAX_CONNECTIONS, DEFAULT_MAX_PREPARED_STATEMENT_BYTES, DEFAULT_MAX_PREPARED_STATEMENTS,
    WireLimits, WireMetrics, wire_metrics,
};
pub use server::{
    DEFAULT_WIRE_IDLE_TIMEOUT, WireOptions, WireTls, load_wire_tls, serve, serve_until,
    serve_until_configured, serve_until_with_memory_limit, serve_until_with_options,
};

pub use engine::{plan_cache_stats, replica_cache_stats};
pub use plan_cache::{
    PlanCacheStats, configured_bounds as plan_cache_bounds,
    default_bounds as plan_cache_default_bounds,
};
pub use replica_cache::ReplicaCacheStats;
pub use result_rows::ResultRows;
pub use server::{inline_statements, small_reads_mode};
pub use shared_query::{SharedQueryStats, shared_queries_enabled, shared_query_stats};

mod metadata_provider;
