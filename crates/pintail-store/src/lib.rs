//! Pintail's from-scratch columnar storage engine.
//!
//! [`DatabaseStore`] is the production seam: it multiplexes table batches
//! through one checksummed database WAL before making them visible. Each table
//! retains independent manifests, immutable segments, and reader snapshots.
//! [`TableStore`] provides the same behavior as a standalone compatibility
//! handle for one physical table.

// Engine code reports through its result, its counters or the log; a line
// printed to the terminal is a leftover from debugging. The few traces an
// operator asks for by environment variable carry their own allowance.
#![cfg_attr(
    not(test),
    deny(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)
)]
mod codec;
mod database;
mod error;
mod file_identity;
mod ingest_pool;
mod maintenance;
mod manifest;
mod memtable;
mod publication;
mod segment;
mod sketch;
mod store;
mod wal;

pub use database::DatabaseStore;
pub use error::StoreError;
pub use ingest_pool::{ingest_batches_spread, ingest_map, ingest_threads};
pub use maintenance::{
    CopyInFlight, MaintenanceStatus, copies_in_flight, copy_started, maintenance_status,
    merge_threads, merge_write_rate, segment_upgrade_deferral, segment_upgrade_enabled,
    segment_upgrade_setting, statement_finished, statement_started,
};
pub use publication::{
    directory_epoch, lease_unwritten_table, publication_epoch, publish_changes_under,
    published_generation, retain_writer_locks, stop_merges_under, writer_locks_retained,
};
pub use segment::{
    BLOCK_CACHE_SETTING, BlockCacheAccounting, BlockCacheStats, BoundDomain, ColumnBounds,
    ColumnDecode, ColumnSma, NativeUnits, SegmentSmas, SmaExtremes, SmaSum, TextAdmits,
    TextValueFilter, WRITTEN_SEGMENT_FORMAT, block_cache_environment_limit, block_cache_stats,
    configure_block_cache, shrink_block_cache, sync_directory,
};
pub use sketch::DistinctSketch;
pub use store::GroupedFoldSpan;
pub use store::STATEMENT_STACK_BYTES;
pub use store::{
    BackupArtifacts, BackupSegment, BulkIngestOutcome, ColumnValidity, CompactionOutcome,
    CompactionStatus, DecodedColumn, FlushOutcome, IndexKey, IndexLookup, IndexProbe,
    IngestOutcome, PrewhereRanges, PrewhereSelect, ProjectedColumnChunk, ProjectedRow,
    ProjectedScan, ProjectedScanStream, ProjectedValueChunk, ScanStats, StorageMetrics,
    StoreOptions, TableSnapshot, TableStore, TextKeyFn, TextKeyer, ValidityIter, VisibleRows,
    WalSync, changes_applied_at_rest, columns_with_null_rows_at_rest, override_side_index,
    projected_scan_width, scan_threads_setting, segment_formats_at_rest, side_index_cache_default,
    side_index_cache_limit, side_index_cache_usage, side_index_enabled, side_index_note,
    side_index_totals, side_index_trace, size_overrides,
};

/// The instruction set the vector kernels run at in this process, and the
/// `PINTAIL_SIMD` setting when one is set.
#[must_use]
pub fn simd_dispatch() -> (&'static str, Option<String>) {
    (pintail_simd::level().name(), pintail_simd::setting())
}

/// The stable on-disk directory for one table inside a database's `tables`
/// root.
///
/// The name is derived, not stored: a readable prefix for humans plus a
/// hash of the lowercased table name for uniqueness and case-insensitive
/// identity. Every caller MUST agree byte-for-byte, because a different
/// answer silently addresses a different (empty) table rather than
/// failing - which is why this lives here, below every reader and writer,
/// instead of being copied into each.
#[must_use]
pub fn table_directory(root: &std::path::Path, table: &str) -> std::path::PathBuf {
    use std::hash::{Hash as _, Hasher as _};

    let safe = table
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .take(48)
        .collect::<String>();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    table.to_ascii_lowercase().hash(&mut hasher);
    root.join(format!("table-{safe}-{:016x}", hasher.finish()))
}

/// Test-only entry points for malformed persisted records. Never enabled by default.
#[cfg(feature = "fuzzing")]
pub mod fuzzing {
    /// Exercises the row and WAL-batch decoders without the checksum envelope,
    /// allowing mutations to reach their length and type validation.
    pub fn decode_record(bytes: &[u8]) {
        let _ = crate::codec::decode_row(&mut crate::codec::Decoder::new(bytes));
        let _ = crate::wal::decode_batch(bytes);
    }

    /// Exercises the complete read-only WAL recovery path, including checksums.
    pub fn read_wal(path: &std::path::Path) {
        let _ = crate::wal::recover_read_only(path);
    }
}

/// Writes one line of a trace an operator asked for through the
/// environment. The only place this crate prints.
#[allow(clippy::print_stderr)]
pub(crate) fn trace_line(line: std::fmt::Arguments<'_>) {
    eprintln!("{line}");
}
