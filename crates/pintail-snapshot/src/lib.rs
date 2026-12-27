//! Consistent, resumable parallel `MySQL` snapshots for Pintail.
//!
//! The coordinator briefly acquires a global read lock, captures the CDC
//! start position, opens every worker's repeatable-read consistent snapshot,
//! and releases the lock before table data is copied. Each completed keyset
//! page is published directly as a checksummed Pintail segment and then
//! checkpointed in `SQLite`.

// Engine code reports through its result, its counters or the log; a line
// printed to the terminal is a leftover from debugging. The few traces an
// operator asks for by environment variable carry their own allowance.
#![cfg_attr(
    not(test),
    deny(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)
)]
mod seek;

use std::{
    collections::{BTreeMap, HashMap},
    fmt::Write as _,
    ops::Bound,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};

use chrono::Utc;
use futures_util::StreamExt as _;
use mysql_async::{
    IsolationLevel, Pool, Row, Transaction, TxOpts, Value as MysqlValue, prelude::Queryable,
};
use pintail_meta::{CopyMark, LogPlace, MetaStore, SnapshotChunkStatus, SnapshotFence, SourceMark};
use pintail_probe::{ProbeReport, SourceColumn, SourceFlavor, SourceTable};
use pintail_store::{StoreError, TableStore};
use pintail_types::{DataType, KeyMode, KeyPart, PrimaryKey, SchemaError, StoredRow, Value};
use serde::Serialize;
use serde_json::json;
use thiserror::Error;

pub use crate::seek::{Seek, Walk};

/// Runtime controls for one database snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnapshotOptions {
    /// Maximum simultaneously open source snapshot transactions.
    pub workers: usize,
    /// Source rows per durable chunk.
    pub chunk_rows: usize,
    /// Continue with per-worker consistent snapshots if the brief global lock
    /// is not permitted. The result records the degraded guarantee.
    pub allow_degraded_lock: bool,
    /// Optional execution budget used by supervisors and deterministic resume
    /// tests. Reaching it returns [`SnapshotError::Paused`] after the preceding
    /// chunk is durable.
    pub max_new_chunks: Option<usize>,
    /// Leave a copied table marked as mid-copy. For a caller whose stream
    /// stands before this copy: the table is whole only once that caller has
    /// fenced it off from the changes the copy already holds, and has said so
    /// itself with `finish_table_resnapshot`.
    pub completed_by_caller: bool,
}

impl Default for SnapshotOptions {
    fn default() -> Self {
        Self {
            // PINTAIL_SNAPSHOT_WORKERS caps copy parallelism for hosts
            // where four workers saturate CPU or disk and starve the query
            // and dashboard paths sharing the process. Clamped to [1, 16];
            // unset or unparsable keeps the tuned default of 4.
            workers: std::env::var("PINTAIL_SNAPSHOT_WORKERS")
                .ok()
                .and_then(|value| value.parse::<usize>().ok())
                .map_or(4, |workers| workers.clamp(1, 16)),
            chunk_rows: 100_000,
            allow_degraded_lock: true,
            max_new_chunks: None,
            completed_by_caller: false,
        }
    }
}

/// Takes the global read lock the copy's start position is captured under,
/// or says why it was not taken.
///
/// The lock flushes every open table. While any session holds a table -
/// LOCK TABLES, as a dump without a consistent snapshot takes for its whole
/// run, or a long query - the flush cannot finish: a pending lock queues
/// every write on the source behind it, and even once it gives up, the
/// tables it marked stay marked, so every later read of them (the copy's
/// own included) waits until that session lets go. So the lock is only
/// attempted once no table is in use, and then with a bounded wait.
async fn acquire_global_read_lock(
    coordinator: &mut mysql_async::Conn,
) -> Result<Result<(), String>, SnapshotError> {
    let mut in_use = Vec::new();
    for attempt in 0..10 {
        let rows: Vec<Row> = coordinator
            .query("SHOW OPEN TABLES WHERE In_use > 0")
            .await?;
        in_use = rows
            .iter()
            .map(|row| {
                format!(
                    "{}.{}",
                    row.get::<String, _>(0).unwrap_or_default(),
                    row.get::<String, _>(1).unwrap_or_default()
                )
            })
            .collect();
        if in_use.is_empty() {
            break;
        }
        if attempt < 9 {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    }
    if !in_use.is_empty() {
        return Ok(Err(format!("tables in use: {}", in_use.join(", "))));
    }
    coordinator
        .query_drop(format!(
            "SET SESSION lock_wait_timeout = {}",
            global_lock_wait_seconds()
        ))
        .await?;
    let locked = coordinator
        .query_drop("FLUSH TABLES WITH READ LOCK")
        .await
        .map_err(|error| error.to_string());
    // The bound was for the global lock alone; the connection goes back to
    // the pool with the server's own lock wait.
    coordinator
        .query_drop("SET SESSION lock_wait_timeout = DEFAULT")
        .await?;
    Ok(locked)
}

/// Opens one worker's snapshot transaction with a bounded lock wait.
///
/// A table another session holds under LOCK TABLES ... WRITE cannot be read
/// until it is released, and a new table is copied while change capture
/// waits for it: an unbounded wait froze the stream for as long as the lock
/// was held. Bounded, the copy of that table fails, is flagged, and is taken
/// again later, while the stream goes on. The pool resets the setting when
/// the connection returns.
async fn start_copy_transaction(
    pool: &Pool,
    options: TxOpts,
) -> Result<Transaction<'static>, mysql_async::Error> {
    let begin = || pool.start_transaction(options.clone());
    let mut transaction = pintail_probe::reaching(begin).await?;
    transaction
        .query_drop(format!(
            "SET SESSION lock_wait_timeout = {}",
            global_lock_wait_seconds()
        ))
        .await?;
    Ok(transaction)
}

/// How many connections a copy of `tables` with the default options reads
/// through at once: one to coordinate, and two for each worker.
#[must_use]
pub fn copy_connections(tables: usize) -> usize {
    1 + 2 * SnapshotOptions::default().workers.min(tables)
}

/// Whether a source error is the server giving up on a lock another
/// session holds (`ER_LOCK_WAIT_TIMEOUT`, which `lock_wait_timeout` bounds
/// for metadata locks and `innodb_lock_wait_timeout` for row locks).
fn is_lock_wait_timeout(error: &mysql_async::Error) -> bool {
    matches!(error, mysql_async::Error::Server(server) if server.code == 1205)
}

/// Whether a source error says that a table is not the one an open snapshot
/// began with: dropped (`ER_NO_SUCH_TABLE`), or made again since by an
/// `ALTER`, a `TRUNCATE` or a `CREATE` (`ER_TABLE_DEF_CHANGED`).
fn is_table_gone_or_rebuilt(error: &mysql_async::Error) -> bool {
    matches!(error, mysql_async::Error::Server(server) if matches!(server.code, 1146 | 1412))
}

/// Seconds a snapshot waits for a lock another session holds - the global
/// read lock, or a table it copies:
/// `PINTAIL_SNAPSHOT_LOCK_WAIT_SECS`, clamped to [1, 3600], or 5.
fn global_lock_wait_seconds() -> u64 {
    std::env::var("PINTAIL_SNAPSHOT_LOCK_WAIT_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .map_or(5, |seconds| seconds.clamp(1, 3600))
}

/// Source position captured while writes were briefly locked.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SnapshotPosition {
    /// `MySQL` or `MariaDB` GTID set.
    Gtid {
        /// Server-reported executed/binlog GTID set.
        set: String,
        /// File/position captured alongside the GTID when available.
        file: Option<String>,
        /// File offset captured alongside the GTID when available.
        position: Option<u64>,
    },
    /// Classic binlog file and offset.
    FilePosition {
        /// Binlog file name.
        file: String,
        /// Event offset.
        position: u64,
    },
    /// Binary logging is unavailable, as expected for polling-only sources.
    Unavailable,
}

/// One table/store pair consumed by the snapshot run.
pub struct SnapshotTarget {
    source: SourceTable,
    store: TableStore,
}

impl SnapshotTarget {
    /// Validates and constructs a source-to-store target.
    ///
    /// # Errors
    ///
    /// Returns an error when the store schema differs from the probed source
    /// schema.
    pub fn new(source: SourceTable, store: TableStore) -> Result<Self, SnapshotError> {
        // Compare at the store's catalog generation: live DDL (ALTER,
        // TRUNCATE) advances the durable schema version, and a version-1
        // rebuild would reject every store that ever evolved even though
        // the column layout still matches.
        let expected = source.table_schema_with_version(store.schema().version())?;
        if store.schema() != &expected {
            return Err(SnapshotError::InvalidConfiguration(format!(
                "store schema for {} does not match the probed source schema",
                source.name
            )));
        }
        Ok(Self { source, store })
    }

    /// Returns source table metadata.
    #[must_use]
    pub const fn source(&self) -> &SourceTable {
        &self.source
    }

    /// Returns the populated store.
    #[must_use]
    pub const fn store(&self) -> &TableStore {
        &self.store
    }

    /// Consumes the target and returns the populated store.
    #[must_use]
    pub fn into_store(self) -> TableStore {
        self.store
    }
}

/// Durable progress emitted after each completed chunk.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnapshotProgress {
    /// Control-plane source identifier.
    pub database_id: String,
    /// Source table name.
    pub table: String,
    /// Stable chunk identifier.
    pub chunk_id: String,
    /// Total rows durably checkpointed across all attempts for the table.
    pub rows: u64,
    /// Approximate bytes converted and published in this run.
    pub bytes: u64,
    /// Estimated remaining seconds when source statistics are available.
    pub eta_seconds: Option<u64>,
}

/// Per-table completion summary.
/// A table the copy could not finish. It is flagged for a resync and the
/// rest of the run proceeds: one table's failure used to abort its worker,
/// fail the whole job, and mark every other table - copied or not - as
/// error, which is how a restart left a live database with nothing streaming.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct TableSnapshotFailure {
    /// Source table name.
    pub table: String,
    /// The error, as the table's `last_error` records it.
    pub error: String,
    /// Whether the table was refused because it is not the one that was
    /// probed any more. A copy from a fresh probe can follow at once.
    pub changed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableSnapshotOutcome {
    /// Source table name.
    pub table: String,
    /// Durable completed chunks, including chunks from an earlier attempt.
    pub chunks: usize,
    /// Durable row count, including chunks from an earlier attempt.
    pub rows: u64,
}

/// Successful snapshot result.
pub struct SnapshotResult {
    /// Source position from which CDC can replay after snapshot completion.
    ///
    /// A pre-existing handoff checkpoint is preserved, so this can sit
    /// BEHIND the data actually read — see [`SnapshotResult::captured_position`].
    pub position: SnapshotPosition,
    /// The position captured fresh under this snapshot's read lock — the
    /// exact point the copied data reflects. Row events at or before it are
    /// already in the data and must not replay.
    pub captured_position: SnapshotPosition,
    /// Whether all workers were established under the global read lock.
    pub globally_consistent: bool,
    /// Explanation when global consistency gracefully degraded.
    pub consistency_warning: Option<String>,
    /// Per-table durable totals.
    pub tables: Vec<TableSnapshotOutcome>,
    /// Tables the run could not copy; each is flagged `needs_resync`.
    pub failed: Vec<TableSnapshotFailure>,
    /// Populated stores in the same source-name order as the input.
    pub targets: Vec<SnapshotTarget>,
}

/// Snapshot failure.
#[derive(Debug, Error)]
pub enum SnapshotError {
    /// Invalid worker/chunk/schema configuration.
    #[error("invalid snapshot configuration: {0}")]
    InvalidConfiguration(String),
    /// The global read lock a consistent start needs could not be taken, and
    /// the options do not allow a copy without it.
    #[error("global read lock unavailable: {0}")]
    GlobalLockUnavailable(String),
    /// `MySQL` protocol or query failure.
    #[error("MySQL snapshot failed: {0}")]
    Mysql(#[from] mysql_async::Error),
    /// Another session held a lock on the table past the copy's bounded
    /// wait. The table is flagged and copied again later.
    #[error("the table stayed locked past the copy's wait: {0}")]
    TableLocked(String),
    /// The table is not the one the copy was given any more. It is flagged
    /// and copied again from a fresh probe.
    #[error("the table changed after it was probed for this copy: {0}")]
    TableChanged(String),
    /// Control-plane checkpoint failure.
    #[error("snapshot metadata failed: {0}")]
    Metadata(#[from] anyhow::Error),
    /// Pintail segment publication failure.
    #[error("snapshot storage failed: {0}")]
    Store(#[from] StoreError),
    /// Probed schema could not form a valid table schema.
    #[error("snapshot schema failed: {0}")]
    Schema(#[from] SchemaError),
    /// A source cell did not match its declared `MySQL` type.
    #[error("cannot map {table}.{column}: {reason}")]
    TypeMapping {
        /// Source table.
        table: String,
        /// Source column.
        column: String,
        /// Precise conversion failure.
        reason: String,
    },
    /// A supervisor-requested chunk budget was reached at a durable boundary.
    #[error("every table failed to copy ({count}); first: {first}")]
    EveryTableFailed {
        /// How many tables failed.
        count: usize,
        /// The first table's error.
        first: String,
        /// Whether each was refused as changed since its probe.
        changed: bool,
    },
    #[error("snapshot paused after {completed_chunks} newly completed chunks")]
    Paused {
        /// Number of chunks durably completed by this attempt.
        completed_chunks: usize,
    },
}

impl SnapshotError {
    /// Whether the copy failed because the source could not be reached, so
    /// running it again once the source is back is the whole repair.
    #[must_use]
    pub fn source_unavailable(&self) -> bool {
        matches!(self, Self::Mysql(error) if pintail_probe::source_unavailable(error))
    }

    /// Whether every table was refused because the source had changed it since
    /// it was probed: a copy from another probe can be made at once.
    #[must_use]
    pub fn changed_since_the_probe(&self) -> bool {
        matches!(self, Self::EveryTableFailed { changed: true, .. })
    }
}

type ProgressListener = Arc<dyn Fn(SnapshotProgress) + Send + Sync>;

/// Runs a snapshot without progress callbacks.
///
/// # Errors
///
/// Returns the first coordination, source, mapping, metadata, or storage
/// failure. Completed chunks remain resumable.
pub async fn run_snapshot(
    pool: &Pool,
    metadata_path: &Path,
    database_id: &str,
    report: &ProbeReport,
    targets: Vec<SnapshotTarget>,
    options: SnapshotOptions,
) -> Result<SnapshotResult, SnapshotError> {
    run_snapshot_inner(
        pool,
        metadata_path,
        database_id,
        report,
        targets,
        options,
        Arc::new(|_| {}),
    )
    .await
}

/// Runs a snapshot and emits durable per-chunk progress.
///
/// # Errors
///
/// Returns the same failures as [`run_snapshot`].
pub async fn run_snapshot_with_progress<F>(
    pool: &Pool,
    metadata_path: &Path,
    database_id: &str,
    report: &ProbeReport,
    targets: Vec<SnapshotTarget>,
    options: SnapshotOptions,
    progress: F,
) -> Result<SnapshotResult, SnapshotError>
where
    F: Fn(SnapshotProgress) + Send + Sync + 'static,
{
    run_snapshot_inner(
        pool,
        metadata_path,
        database_id,
        report,
        targets,
        options,
        Arc::new(progress),
    )
    .await
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn run_snapshot_inner(
    pool: &Pool,
    metadata_path: &Path,
    database_id: &str,
    report: &ProbeReport,
    mut targets: Vec<SnapshotTarget>,
    options: SnapshotOptions,
    progress: ProgressListener,
) -> Result<SnapshotResult, SnapshotError> {
    // No segment upgrade starts anywhere in the process while a copy runs.
    let _copy = pintail_store::copy_started();
    if options.workers == 0 {
        return Err(SnapshotError::InvalidConfiguration(
            "worker count must be non-zero".to_owned(),
        ));
    }
    if options.chunk_rows == 0 {
        return Err(SnapshotError::InvalidConfiguration(
            "chunk row count must be non-zero".to_owned(),
        ));
    }
    if targets.is_empty() {
        return Err(SnapshotError::InvalidConfiguration(
            "snapshot requires at least one table target".to_owned(),
        ));
    }
    // A snapshot is the longest operation the system performs, and until this
    // line existed it began and ended in silence. An operator watching a
    // multi-hour initial copy had no way to tell it apart from a hang.
    pintail_log::log_info!(
        "snapshot start db={database_id} tables={} workers={} chunk_rows={}",
        targets.len(),
        options.workers,
        options.chunk_rows
    );
    targets.sort_by(|left, right| left.source.name.cmp(&right.source.name));
    for pair in targets.windows(2) {
        if pair[0].source.name == pair[1].source.name {
            return Err(SnapshotError::InvalidConfiguration(format!(
                "duplicate target table {}",
                pair[0].source.name
            )));
        }
    }
    for target in &targets {
        if !report
            .tables
            .iter()
            .any(|table| table.name == target.source.name)
        {
            return Err(SnapshotError::InvalidConfiguration(format!(
                "target {} is absent from the probe report",
                target.source.name
            )));
        }
    }

    let metadata = MetaStore::open(metadata_path)?;
    for target in &targets {
        let key_json = serde_json::to_string(&target.source.key.columns)
            .map_err(|error| anyhow::anyhow!("serialize snapshot key: {error}"))?;
        metadata.upsert_snapshot_table(
            database_id,
            &target.source.name,
            Some(&key_json),
            Some(&key_json),
        )?;
    }

    let mut coordinator = pintail_probe::connect(pool).await?;
    // Only now that the source answers: what there is may be all there will be.
    for target in &mut targets {
        start_over_where_read_by_text(&metadata, database_id, target)?;
    }
    let polled =
        metadata
            .database(database_id)?
            .is_some_and(|database| match database.mode.as_str() {
                "auto" => database.effective_mode.as_deref() == Some("polling"),
                mode => mode == "polling",
            });
    let (globally_consistent, consistency_warning) = match acquire_global_read_lock(
        &mut coordinator,
    )
    .await?
    {
        Ok(()) => (true, None),
        Err(reason) if options.allow_degraded_lock => (
            false,
            Some(format!(
                "global read lock unavailable; worker snapshots may have different start times: {reason}"
            )),
        ),
        Err(reason) => return Err(SnapshotError::GlobalLockUnavailable(reason)),
    };
    // Without the lock the log goes on between the questions for the position.
    let captured = async {
        let before = if globally_consistent || report.server.flavor != SourceFlavor::Mysql {
            None
        } else {
            let executed = "SELECT @@GLOBAL.gtid_executed";
            let before = answered(coordinator.query_first::<String, _>(executed).await)?;
            Some(before.unwrap_or_default())
        };
        let position = capture_position(&mut coordinator, report.server.flavor).await?;
        Ok::<_, SnapshotError>((position, before))
    };
    let (captured_position, before) = match captured.await {
        Ok(captured) => captured,
        Err(error) => {
            if globally_consistent {
                let _unlock = coordinator.query_drop("UNLOCK TABLES").await;
            }
            return Err(error);
        }
    };
    // A position by file and offset is this server's own; one by the names of
    // transactions says so itself.
    let copied_from = if report.server.flavor == SourceFlavor::MariaDb
        || matches!(captured_position, SnapshotPosition::FilePosition { .. })
    {
        server_name(&mut coordinator).await
    } else {
        None
    };
    // Polling goes on from any copy. A stream that is turned on before the
    // first poll would not, where the tables get no mark as `place_of` has it:
    // it begins with a copy of its own then, as after a poll.
    let unplaced = matches!(
        place_of(&mut coordinator, &captured_position, true).await,
        Ok(None)
    );
    let handed_on = if polled && unplaced {
        &SnapshotPosition::Unavailable
    } else {
        &captured_position
    };
    let everything = metadata.snapshot_checkpoint(database_id)?.is_none();
    let keyed = |target: &SnapshotTarget| target.source.key.mode != KeyMode::AppendRowId;
    let reads = globally_consistent || targets.iter().any(keyed);
    let marks = marks_of(
        &metadata,
        database_id,
        &mut coordinator,
        &captured_position,
        (report.server.flavor, before.as_deref()),
        (copied_from, reads),
    )
    .await;
    let handed_on = marks
        .and_then(|marks| preserve_handoff_position(&metadata, database_id, handed_on, &marks));
    let position = match handed_on {
        Ok(position) => position,
        Err(error) => {
            if globally_consistent {
                let _unlock = coordinator.query_drop("UNLOCK TABLES").await;
            }
            return Err(error);
        }
    };
    // Before a row is read, so that no table is ever whole without it.
    let by_name = followed_by_name(&metadata, database_id, report.server.flavor);
    let fence = match by_name {
        Ok(by_name) => place_of(&mut coordinator, &captured_position, by_name).await,
        Err(error) => Err(error),
    };
    let fenced = fence.and_then(|fence| {
        let (position, captured) = (&position, &captured_position);
        fence_targets(
            &metadata,
            database_id,
            &targets,
            position,
            captured,
            fence.as_ref(),
        )
    });
    if let Err(error) = fenced {
        if globally_consistent {
            let _unlock = coordinator.query_drop("UNLOCK TABLES").await;
        }
        return Err(error);
    }

    // Without the global read lock, a worker's snapshot begins some time
    // after the position was captured, and the events in between are
    // replayed on top of the copy. A keyed table absorbs that: the replay
    // upserts rows the copy already holds. A keyless one cannot - its rows
    // are identified by where they arrived in the stream, so a row that was
    // both copied and replayed becomes two rows, with nothing able to tell
    // afterwards that it happened. Those tables are left uncopied and
    // flagged instead, and the next attempt takes them once the source is
    // quiet enough for the lock.
    let mut deferred = Vec::new();
    let mut deferred_failures = Vec::new();
    if !globally_consistent {
        let (keyless, keyed): (Vec<_>, Vec<_>) = targets
            .into_iter()
            .partition(|target| target.source.key.mode == KeyMode::AppendRowId);
        targets = keyed;
        for target in keyless {
            let reason = "a keyless table is copied only under the global read lock, which was \
                          not available: without it the copy and the replay that follows it \
                          would each hold the same rows"
                .to_owned();
            pintail_log::log_error!(
                database = database_id, table = &target.source.name;
                "snapshot table deferred db={database_id} table={} flagged for resync: {reason}",
                target.source.name
            );
            metadata.mark_table_needs_resync(database_id, &target.source.name, &reason)?;
            deferred_failures.push(TableSnapshotFailure {
                table: target.source.name.clone(),
                error: reason,
                changed: false,
            });
            deferred.push(target);
        }
        if targets.is_empty() {
            return Err(SnapshotError::EveryTableFailed {
                count: deferred_failures.len(),
                first: deferred_failures[0].error.clone(),
                changed: false,
            });
        }
    }

    let worker_count = options.workers.min(targets.len());
    let mut transactions = Vec::with_capacity(worker_count);
    for _ in 0..worker_count {
        let mut transaction_options = TxOpts::default();
        transaction_options
            .with_consistent_snapshot(true)
            .with_isolation_level(IsolationLevel::RepeatableRead)
            .with_readonly(true);
        match start_copy_transaction(pool, transaction_options).await {
            Ok(transaction) => transactions.push(transaction),
            Err(error) => {
                if globally_consistent {
                    let _unlock = coordinator.query_drop("UNLOCK TABLES").await;
                }
                for transaction in transactions {
                    let _rollback = transaction.rollback().await;
                }
                return Err(SnapshotError::Mysql(error));
            }
        }
    }
    if globally_consistent {
        coordinator.query_drop("UNLOCK TABLES").await?;
    }
    drop(coordinator);
    // Asked after the position: a rename in between, which could give a name
    // another table's time here, moves the log, so the table's read-to mark
    // lies past it and the stream sets the copy aside when it reads it.
    let created = pintail_probe::table_creation_times(pool, &report.database)
        .await
        .map_err(|error| match error {
            pintail_probe::ProbeError::Mysql(error) => SnapshotError::Mysql(error),
            invalid @ pintail_probe::ProbeError::InvalidMetadata(_) => {
                SnapshotError::InvalidConfiguration(invalid.to_string())
            }
        })?;

    let mut queues = (0..worker_count)
        .map(|_| Vec::new())
        .collect::<Vec<Vec<SnapshotTarget>>>();
    for (index, target) in targets.into_iter().enumerate() {
        queues[index % worker_count].push(target);
    }
    let newly_completed = Arc::new(AtomicUsize::new(0));
    let metadata_path = metadata_path.to_path_buf();
    let futures = transactions
        .into_iter()
        .zip(queues)
        .map(|(transaction, queue)| {
            snapshot_worker(
                CopyOrigin {
                    pool: pool.clone(),
                    flavor: report.server.flavor,
                    probed: report
                        .tables
                        .iter()
                        .filter(|table| queue.iter().any(|target| target.source.name == table.name))
                        .cloned()
                        .collect(),
                    created: created.clone(),
                    captured: captured_position.clone(),
                    polled,
                    streamed: !matches!(position, SnapshotPosition::Unavailable),
                },
                transaction,
                queue,
                metadata_path.clone(),
                database_id.to_owned(),
                report.database.clone(),
                options.clone(),
                Arc::clone(&newly_completed),
                Arc::clone(&progress),
            )
        });
    // Each worker is its own task. Joined inside one future they were polled
    // by one runtime thread, so a worker's row conversion and segment writes
    // ran only while every other worker waited: four workers copied four
    // tables in the time one would have taken. Spawned, they run on as many
    // runtime threads as the pool has, and the CPU-bound half of each chunk
    // runs on a blocking-permitted thread (see `run_blocking`). Measured on a
    // one-million-row synthetic source with four tables: 6.4 s to 2.2 s.
    //
    // A `JoinSet` rather than detached tasks: dropping it aborts the workers,
    // so cancelling the snapshot future still cancels the copy.
    let mut workers = tokio::task::JoinSet::new();
    for future in futures {
        workers.spawn(future);
    }
    let mut worker_results = Vec::with_capacity(worker_count);
    while let Some(joined) = workers.join_next().await {
        worker_results.push(joined.map_err(|error| {
            SnapshotError::InvalidConfiguration(format!("snapshot worker stopped: {error}"))
        })?);
    }
    let mut populated = Vec::new();
    let mut failed = Vec::new();
    for result in worker_results {
        let (targets, failures) = result?;
        populated.extend(targets);
        failed.extend(failures);
    }
    // Deferred keyless tables join the result the way a failed copy does:
    // the store comes back so the caller still holds it, and the failure
    // beside it keeps the table out of the outcomes and in `needs_resync`.
    populated.extend(deferred);
    failed.extend(deferred_failures);
    populated.sort_by(|left, right| left.source.name.cmp(&right.source.name));
    failed.sort_by(|left, right| left.table.cmp(&right.table));
    if !failed.is_empty() && failed.len() == populated.len() {
        return Err(SnapshotError::EveryTableFailed {
            count: failed.len(),
            first: failed[0].error.clone(),
            changed: failed.iter().all(|failure| failure.changed),
        });
    }

    let metadata = MetaStore::open(metadata_path.as_path())?;
    if everything {
        // What could not be read is flagged by now, and copied by itself.
        metadata.settle_after_a_copy(database_id)?;
    }
    let mut table_outcomes = Vec::with_capacity(populated.len());
    for target in &populated {
        if failed
            .iter()
            .any(|failure| failure.table == target.source.name)
        {
            continue;
        }
        let chunks = metadata.snapshot_chunks(database_id, &target.source.name)?;
        table_outcomes.push(TableSnapshotOutcome {
            table: target.source.name.clone(),
            chunks: chunks
                .iter()
                .filter(|chunk| chunk.status == SnapshotChunkStatus::Completed)
                .count(),
            rows: chunks
                .iter()
                .filter(|chunk| chunk.status == SnapshotChunkStatus::Completed)
                .map(|chunk| chunk.rows)
                .sum(),
        });
    }
    // Consistency is reported because it is a property of the run that no
    // later inspection can recover: whether the copy shared one source
    // transaction is decided here and nowhere else.
    pintail_log::log_info!(
        "snapshot done db={database_id} tables={} rows={} failed={} consistent={globally_consistent}{}",
        table_outcomes.len(),
        table_outcomes.iter().map(|table| table.rows).sum::<u64>(),
        failed.len(),
        consistency_warning
            .as_deref()
            .map_or_else(String::new, |warning| format!(" warning={warning}"))
    );
    Ok(SnapshotResult {
        position,
        captured_position,
        globally_consistent,
        consistency_warning,
        tables: table_outcomes,
        failed,
        targets: populated,
    })
}

/// Forgets a copy that an earlier release left unfinished under an ENUM or a
/// SET. It went on from the label as text, which is not the order the source
/// has, and may have passed over rows already: the pages it has are not a
/// part of the table that a copy can go on from.
fn start_over_where_read_by_text(
    metadata: &MetaStore,
    database_id: &str,
    target: &mut SnapshotTarget,
) -> Result<(), SnapshotError> {
    let name = &target.source.name;
    let numbered = numbered_keys(&target.source);
    let by_text = metadata
        .snapshot_chunks(database_id, name)?
        .iter()
        .filter(|chunk| chunk.status == SnapshotChunkStatus::Completed)
        .any(|chunk| pages_went_by_text(chunk.hi_key_json.as_deref(), &numbered));
    if by_text {
        pintail_log::log_warn!(
            "snapshot table db={database_id} table={name} starts over: an earlier release copied \
             a part of it in the order of its labels' text"
        );
        metadata.start_table_copy_over(database_id, name)?;
        target
            .store
            .bulk_ingest_snapshot_covering(Vec::new(), (Bound::Unbounded, Bound::Unbounded))?;
        metadata.forget_snapshot_chunks(database_id, name)?;
    }
    Ok(())
}

/// The places in a table's key of the columns the source sorts by a number
/// and shows as text.
fn numbered_keys(source: &SourceTable) -> Vec<usize> {
    let column = |name: &String| {
        let mut columns = source.columns.iter();
        columns.find(|column| column.name.eq_ignore_ascii_case(name))
    };
    Walk::new(source.key.columns.iter().filter_map(column).collect()).numbered()
}

/// Whether the journaled end of a chunk lacks the numbers a walk goes on by.
/// Releases before 0.1.9 did not have them.
fn pages_went_by_text(end: Option<&str>, numbered: &[usize]) -> bool {
    let Some(Ok(end)) = end.map(serde_json::from_str::<Vec<serde_json::Value>>) else {
        return false;
    };
    numbered.iter().any(|at| {
        end.get(*at)
            .is_some_and(|value| !value.is_null() && value.get(NUMBER).is_none())
    })
}

/// Records how far the copy of each target reaches, where that is ahead of
/// the position its stream goes on from. The stream passes over what the
/// copy holds, and the table is not whole before this is stored.
///
/// A copy that goes on from an earlier attempt's chunks holds nothing up to
/// one position: it keeps the fence it began with, if any.
fn fence_targets(
    metadata: &MetaStore,
    database_id: &str,
    targets: &[SnapshotTarget],
    position: &SnapshotPosition,
    captured: &SnapshotPosition,
    fence: Option<&SnapshotFence>,
) -> Result<(), SnapshotError> {
    // A polling database has no stream to hold back.
    if matches!(position, SnapshotPosition::Unavailable) {
        return Ok(());
    }
    let ahead = position != captured;
    for target in targets {
        let name = &target.source.name;
        let resumed = metadata
            .snapshot_chunks(database_id, name)?
            .iter()
            .any(|chunk| chunk.status == SnapshotChunkStatus::Completed);
        if resumed {
            continue;
        }
        metadata.clear_copy_mark(CopyMark::ReadTo, database_id, name)?;
        match (fence, ahead) {
            (_, false) => metadata.clear_copy_mark(CopyMark::Holds, database_id, name)?,
            (Some(fence), true) => {
                metadata.set_copy_mark(CopyMark::Holds, database_id, name, fence)?;
            }
            (None, true) => {
                return Err(SnapshotError::InvalidConfiguration(
                    "source did not report a binlog position for the snapshot, so its tables \
                     cannot be fenced against replaying their own rows"
                        .to_owned(),
                ));
            }
        }
    }
    Ok(())
}

/// What a worker knows of the tables it copies from before it reads them.
struct CopyOrigin {
    pool: Pool,
    flavor: SourceFlavor,
    /// The tables as they were probed for this copy.
    probed: Vec<SourceTable>,
    /// When each was created, asked just after the copy's position.
    created: BTreeMap<String, Option<String>>,
    captured: SnapshotPosition,
    /// Whether the database is polled: no stream comes past this copy then.
    polled: bool,
    /// Whether a stream reads on from before this copy or from it.
    streamed: bool,
}

/// Takes hold of a table for this copy, or refuses one that is not the table
/// the copy was given.
///
/// The copy's position is captured first, and its tables are read by name,
/// one after another, for as long as that takes. A statement up to the
/// position is passed over by the stream as already in the copy, so an
/// `ALTER` between the probe and the position would be in neither. And by
/// the time a table is read its name can be another table's: a rename
/// changes nothing an open snapshot looks at, and the source answers it with
/// that table's rows.
///
/// A read that asks for no row locks the table's definition and its name
/// until this worker's transaction ends. What is asked after it therefore
/// stays true: the shape and the time of creation have to be the ones known
/// before. Two tables made in one second pass for each other, so how far the
/// source had got is recorded too: a rename the stream finds between the
/// copy's position and that one was in the way.
async fn hold_table(
    transaction: &mut Transaction<'static>,
    metadata: &mut MetaStore,
    database_id: &str,
    database: &str,
    origin: &CopyOrigin,
    name: &str,
) -> Result<(), SnapshotError> {
    let gone = || SnapshotError::TableChanged("the source no longer has it".to_owned());
    transaction
        .query_drop(format!(
            "SELECT 1 FROM {}.{} LIMIT 0",
            quote_identifier(database),
            quote_identifier(name)
        ))
        .await?;
    let refused = |error| match error {
        pintail_probe::ProbeError::Mysql(error) => SnapshotError::Mysql(error),
        invalid @ pintail_probe::ProbeError::InvalidMetadata(_) => {
            SnapshotError::TableChanged(invalid.to_string())
        }
    };
    let (shape, created) =
        pintail_probe::probe_table_shape(&origin.pool, database, name, origin.flavor)
            .await
            .map_err(refused)?
            .ok_or_else(gone)?;
    if !origin
        .probed
        .iter()
        .any(|table| table.name == name && table.same_shape(&shape))
    {
        return Err(SnapshotError::TableChanged(
            "its columns, keys or foreign keys are not the ones that were probed".to_owned(),
        ));
    }
    if origin.created.get(name) != Some(&created) {
        return Err(SnapshotError::TableChanged(
            "the name is another table's by now".to_owned(),
        ));
    }
    if origin.streamed {
        let mut connection = pintail_probe::connect(&origin.pool).await?;
        let now = capture_position(&mut connection, origin.flavor).await?;
        let by_name = followed_by_name(metadata, database_id, origin.flavor)?;
        if now != origin.captured {
            match place_of(&mut connection, &now, by_name).await? {
                Some(now) => metadata.set_copy_mark(CopyMark::ReadTo, database_id, name, &now)?,
                None if by_name && !origin.polled => return Err(no_place_any_more()),
                None => {}
            }
        }
    }
    Ok(())
}

/// How far the source on `connection` has got, as a mark on a table whose
/// rows were read before this, for a stream that is `by_name` or not
/// ([`followed_by_name`]). `None` where the account may not ask for the file
/// and offset that a stream goes by.
///
/// # Errors
///
/// Returns an error when the source does not answer, its answer cannot be
/// read, or a stream goes by names and not all of its transactions have one.
pub async fn source_place(
    connection: &mut mysql_async::Conn,
    flavor: SourceFlavor,
    by_name: bool,
) -> Result<Option<SnapshotFence>, SnapshotError> {
    let position = capture_position(connection, flavor).await?;
    let place = place_of(connection, &position, by_name).await?;
    if place.is_none() && by_name {
        return Err(no_place_any_more());
    }
    Ok(place)
}

/// A source that is followed by the names of transactions has stopped to give
/// all of them one, as `gtid_mode` was changed. The stream stands still then,
/// but it goes on if that is taken back, and meets a rename by which the rows
/// that were just read are another table's. Nothing would tell it so: they are
/// not stored, and read again later.
fn no_place_any_more() -> SnapshotError {
    SnapshotError::InvalidConfiguration(
        "the source does not say how far it has got in a way that its stream goes by: \
         its gtid_mode is not ON; the rows are read again later"
            .to_owned(),
    )
}

/// Whether the database is followed by the names of transactions, which then
/// are all that its marks are compared by.
///
/// # Errors
///
/// Returns an error when the metadata cannot be read.
pub fn followed_by_name(
    metadata: &MetaStore,
    database_id: &str,
    flavor: SourceFlavor,
) -> Result<bool, SnapshotError> {
    let checkpoint = metadata.snapshot_checkpoint(database_id)?;
    Ok(flavor == SourceFlavor::Mysql
        && checkpoint.is_some_and(|checkpoint| checkpoint.kind == "gtid"))
}

/// The `position` that the source on `connection` gave, as a mark on a table's
/// copy: see [`fence_at`]. A mark that has nothing but the names is of no use for
/// a transaction without one, and the stream would take that for new. Only
/// under `gtid_mode = ON` is there none.
async fn place_of(
    connection: &mut mysql_async::Conn,
    position: &SnapshotPosition,
    by_name: bool,
) -> Result<Option<SnapshotFence>, SnapshotError> {
    let unplaced = matches!(position, SnapshotPosition::Gtid { file: None, .. });
    let named = by_name && unplaced && {
        let mode = connection.query_first::<String, _>("SELECT @@GLOBAL.gtid_mode");
        answered(mode.await)?.is_some_and(|mode| mode.eq_ignore_ascii_case("ON"))
    };
    Ok(fence_at(position, named))
}

/// The position as a mark on a table's copy, where the source names one.
///
/// An account that may not ask where the log ends is still told which
/// transactions the source has. Where all have names, for a stream that goes by
/// them, they are enough, and
/// the mark is of no file: every release that knows the names goes by them
/// alone, and a stream by file and offset is never given such a mark.
fn fence_at(position: &SnapshotPosition, all_named: bool) -> Option<SnapshotFence> {
    let named = |set: &str| Some(set.split_whitespace().collect());
    match position {
        SnapshotPosition::Gtid {
            set,
            file: Some(file),
            position: Some(position),
        } => Some(SnapshotFence {
            file: file.clone(),
            position: *position,
            gtid_set: named(set),
        }),
        SnapshotPosition::Gtid { set, .. } if all_named => Some(SnapshotFence {
            file: String::new(),
            position: 0,
            gtid_set: named(set),
        }),
        SnapshotPosition::FilePosition { file, position } => Some(SnapshotFence {
            file: file.clone(),
            position: *position,
            gtid_set: None,
        }),
        SnapshotPosition::Gtid { .. } | SnapshotPosition::Unavailable => None,
    }
}

#[allow(clippy::too_many_arguments)]
async fn snapshot_worker(
    origin: CopyOrigin,
    mut transaction: Transaction<'static>,
    mut targets: Vec<SnapshotTarget>,
    metadata_path: PathBuf,
    database_id: String,
    source_database: String,
    options: SnapshotOptions,
    newly_completed: Arc<AtomicUsize>,
    progress: ProgressListener,
) -> Result<(Vec<SnapshotTarget>, Vec<TableSnapshotFailure>), SnapshotError> {
    let mut metadata = MetaStore::open(&metadata_path)?;
    let mut failures = Vec::new();
    for target in &mut targets {
        let name = target.source.name.clone();
        let result = match hold_table(
            &mut transaction,
            &mut metadata,
            &database_id,
            &source_database,
            &origin,
            &name,
        )
        .await
        {
            Ok(()) => {
                snapshot_table(
                    &mut transaction,
                    &mut metadata,
                    &database_id,
                    &source_database,
                    target,
                    &options,
                    &newly_completed,
                    &progress,
                )
                .await
            }
            refused => refused,
        };
        // A lock another session holds on this table past the copy's wait
        // is this table's condition, not the source's: the server rolls
        // back only the statement that waited, so the transaction and the
        // tables after it are unaffected.
        let result = match result {
            Err(SnapshotError::Mysql(error)) if is_lock_wait_timeout(&error) => {
                Err(SnapshotError::TableLocked(error.to_string()))
            }
            Err(SnapshotError::Mysql(error)) if is_table_gone_or_rebuilt(&error) => {
                Err(SnapshotError::TableChanged(error.to_string()))
            }
            other => other,
        };
        match result {
            Ok(()) => {
                pintail_failpoint::hit("snapshot.table.before_complete").map_err(|source| {
                    StoreError::Io {
                        action: "recovery failpoint".to_owned(),
                        source,
                    }
                })?;
                if !options.completed_by_caller {
                    metadata.complete_snapshot_table(&database_id, &target.source.name)?;
                }
            }
            // The source, the metadata store, or the run's own budget: not
            // this table's fault, and the tables after it would fail the
            // same way, so the worker stops as a whole.
            Err(
                error @ (SnapshotError::Mysql(_)
                | SnapshotError::Metadata(_)
                | SnapshotError::InvalidConfiguration(_)
                | SnapshotError::Paused { .. }
                | SnapshotError::EveryTableFailed { .. }),
            ) => {
                let _record_error = metadata.fail_snapshot_table(
                    &database_id,
                    &target.source.name,
                    &error.to_string(),
                );
                let _rollback = transaction.rollback().await;
                return Err(error);
            }
            // This table's data or schema: flag it for a resync and copy the
            // rest. CDC blocks a flagged table, and the automatic resync
            // recopies it with a fresh probe.
            Err(error) => {
                let message = error.to_string();
                pintail_log::log_error!(
                    database = &database_id, table = &target.source.name;
                    "snapshot table failed db={database_id} table={} flagged for resync: {message}",
                    target.source.name
                );
                metadata.mark_table_needs_resync(&database_id, &target.source.name, &message)?;
                failures.push(TableSnapshotFailure {
                    table: target.source.name.clone(),
                    error: message,
                    changed: matches!(error, SnapshotError::TableChanged(_)),
                });
            }
        }
    }
    transaction.commit().await?;
    Ok((targets, failures))
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn snapshot_table(
    transaction: &mut Transaction<'static>,
    metadata: &mut MetaStore,
    database_id: &str,
    source_database: &str,
    target: &mut SnapshotTarget,
    options: &SnapshotOptions,
    newly_completed: &AtomicUsize,
    progress: &ProgressListener,
) -> Result<(), SnapshotError> {
    // The journal is the resume: a chunk it records as completed is in the
    // store already, and its upper key is where the next chunk starts. A
    // resumed table therefore advances past its completed chunks without
    // asking the source for their rows again - re-reading them made a
    // restarted copy of a large replica pull the whole source through the
    // network before it reached the one table that needed copying.
    let completed = metadata
        .snapshot_chunks(database_id, &target.source.name)?
        .into_iter()
        .filter(|chunk| chunk.status == SnapshotChunkStatus::Completed)
        .map(|chunk| (chunk.chunk_id.clone(), chunk))
        .collect::<HashMap<_, _>>();
    let previously_completed_rows = completed.values().map(|chunk| chunk.rows).sum::<u64>();
    pintail_log::log_info!(
        "snapshot table start db={database_id} table={} completed_chunks={} rows_in_store={previously_completed_rows}",
        target.source.name,
        completed.len()
    );
    let mut skipped_chunks = 0_usize;
    let columns = target
        .source
        .columns
        .iter()
        .map(|column| quote_identifier(&column.name))
        .collect::<Vec<_>>()
        .join(", ");
    let qualified_table = format!(
        "{}.{}",
        quote_identifier(source_database),
        quote_identifier(&target.source.name)
    );
    let key_indices = target
        .source
        .key
        .columns
        .iter()
        .map(|key| {
            target
                .source
                .columns
                .iter()
                .position(|column| column.name.eq_ignore_ascii_case(key))
                .ok_or_else(|| {
                    SnapshotError::InvalidConfiguration(format!(
                        "snapshot key column {}.{} is not materialized",
                        target.source.name, key
                    ))
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let source = target.source.clone();
    let walk = Walk::new(
        key_indices
            .iter()
            .map(|index| &source.columns[*index])
            .collect(),
    );
    let numbered = walk.numbered();
    // A copy taken up again goes by what is there now, and the chunks it has
    // may hold rows with numbers that have gone since.
    let ordered = !(holds_other_numbers(transaction, &target.source, &qualified_table).await?
        || !completed.is_empty() && flags_in_key(&target.source).next().is_some());
    let started = Instant::now();
    let mut page = 0_usize;
    let mut cursor: Option<Vec<MysqlValue>> = None;
    let mut run_rows = previously_completed_rows;
    let mut newly_completed_rows = 0_u64;
    let mut run_bytes = 0_u64;
    loop {
        let chunk_id = format!("chunk-{page:020}");
        if let Some(record) = completed.get(&chunk_id)
            && let JournalResume::Skip(next) =
                journal_cursor(record, key_indices.is_empty(), &numbered)?
        {
            skipped_chunks += 1;
            cursor = next;
            page = page.saturating_add(1);
            if key_indices.is_empty() && page.saturating_mul(options.chunk_rows) == usize::MAX {
                return Err(SnapshotError::InvalidConfiguration(
                    "PK-less snapshot offset overflowed".to_owned(),
                ));
            }
            continue;
        }
        let fetch_started = Instant::now();
        let rows: Vec<Row> = if key_indices.is_empty() {
            let offset = page.saturating_mul(options.chunk_rows);
            transaction
                .exec(
                    format!("SELECT {columns} FROM {qualified_table} LIMIT ? OFFSET ?"),
                    (options.chunk_rows as u64, offset as u64),
                )
                .await?
        } else {
            let last = cursor.as_deref();
            walk.page(
                transaction,
                &columns,
                &qualified_table,
                last,
                None,
                options.chunk_rows,
            )
            .await?
        };
        let fetch_ms = fetch_started.elapsed().as_millis();
        let row_offset = page.saturating_mul(options.chunk_rows);
        // `None` when the bound cannot be trusted to order the store's keys
        // the way the source's ORDER BY ordered the rows (see `order_safe` and
        // `holds_other_numbers`). Without it the chunk declares no range.
        let lower = if !ordered {
            None
        } else if key_indices.is_empty() {
            Some(Bound::Included(append_key(row_offset)?))
        } else {
            match &cursor {
                Some(cursor) => {
                    let key = cursor_key(&target.source, &key_indices, cursor)?;
                    order_safe(&key).then_some(Bound::Excluded(key))
                }
                None => Some(Bound::Unbounded),
            }
        };
        if rows.is_empty() {
            // The source ends here. A store a previous, interrupted run left
            // ahead of the journal can hold copies of rows past this point
            // that the source no longer has; they go now.
            if let Some(lower) = lower {
                run_blocking(|| {
                    target
                        .store
                        .bulk_ingest_snapshot_covering(Vec::new(), (lower, Bound::Unbounded))
                })?;
            }
            break;
        }
        let next_cursor = if key_indices.is_empty() {
            None
        } else {
            let last = rows.last().expect("non-empty source chunk");
            Some(walk.place(last, &key_indices, source.columns.len()))
        };
        if !completed.contains_key(&chunk_id) {
            let chunk_reserved = reserve_snapshot_chunk(newly_completed, options.max_new_chunks)?;
            let lo_json = cursor
                .as_ref()
                .map(|values| cursor_json(values, &numbered))
                .transpose()?;
            let hi_json = next_cursor
                .as_ref()
                .map(|values| cursor_json(values, &numbered))
                .transpose()?;
            metadata.start_snapshot_chunk(
                database_id,
                &target.source.name,
                &chunk_id,
                lo_json.as_deref(),
                hi_json.as_deref(),
            )?;
            pintail_failpoint::hit("snapshot.chunk.before_ingest").map_err(|source| {
                StoreError::Io {
                    action: "recovery failpoint".to_owned(),
                    source,
                }
            })?;
            // The chunk is the source's whole content between the cursor it
            // started after and the key it ended on - or everything past the
            // cursor when the page came back short. Declaring that range lets
            // the store retire a copy of it an interrupted run already
            // published, instead of keeping both (see
            // `TableStore::bulk_ingest_snapshot_covering`).
            let upper = if rows.len() < options.chunk_rows {
                Some(Bound::Unbounded)
            } else if key_indices.is_empty() {
                Some(Bound::Excluded(append_key(
                    row_offset.saturating_add(options.chunk_rows),
                )?))
            } else {
                match &next_cursor {
                    Some(next) => {
                        let key = cursor_key(&target.source, &key_indices, next)?;
                        order_safe(&key).then_some(Bound::Included(key))
                    }
                    None => Some(Bound::Unbounded),
                }
            };
            let covers = lower.zip(upper);
            // Conversion and the segment write are CPU and disk work with
            // no await in them; on a multi-thread runtime they run with the
            // worker thread's other tasks handed off, so a chunk being
            // encoded never stalls the server's requests or another worker.
            let write_started = Instant::now();
            let (outcome, chunk_bytes) = run_blocking(|| {
                // Each row converts from its own source row and nothing
                // else, so the chunk's rows convert across the ingest
                // threads and come back in the order they were read.
                let source = &target.source;
                let stored_rows = pintail_store::ingest_map(rows, |index, row| {
                    convert_row(
                        source,
                        row,
                        u64::try_from(row_offset.saturating_add(index)).unwrap_or(u64::MAX),
                    )
                })?;
                let chunk_bytes = stored_rows
                    .iter()
                    .map(StoredRow::estimated_bytes)
                    .sum::<usize>();
                let outcome = match covers {
                    Some(covers) => target
                        .store
                        .bulk_ingest_snapshot_covering(stored_rows, covers)?,
                    None => target.store.bulk_ingest_snapshot(stored_rows)?,
                };
                Ok::<_, SnapshotError>((outcome, chunk_bytes))
            })?;
            let write_ms = write_started.elapsed().as_millis();
            pintail_failpoint::hit("snapshot.chunk.after_ingest").map_err(|source| {
                StoreError::Io {
                    action: "recovery failpoint".to_owned(),
                    source,
                }
            })?;
            let rows = u64::try_from(outcome.row_count()).unwrap_or(u64::MAX);
            metadata.complete_snapshot_chunk(database_id, &target.source.name, &chunk_id, rows)?;
            if !chunk_reserved {
                newly_completed.fetch_add(1, Ordering::Relaxed);
            }
            run_rows = run_rows.saturating_add(rows);
            newly_completed_rows = newly_completed_rows.saturating_add(rows);
            run_bytes = run_bytes.saturating_add(chunk_bytes as u64);
            let eta_seconds = target.source.estimated_rows.and_then(|estimated| {
                if newly_completed_rows == 0 || estimated <= run_rows {
                    None
                } else {
                    let elapsed = started.elapsed().as_secs().max(1);
                    Some(
                        (estimated - run_rows)
                            .saturating_mul(elapsed)
                            .div_ceil(newly_completed_rows),
                    )
                }
            });
            // Debug, not info: a chunk lands every chunk_rows source rows, so
            // a large table emits thousands of these. The value is watching a
            // specific slow table, not narrating every snapshot.
            pintail_log::log_debug!(
                "snapshot chunk db={database_id} table={} chunk={chunk_id} rows={run_rows} bytes={run_bytes} fetch={fetch_ms}ms convert_write={write_ms}ms eta={}",
                target.source.name,
                eta_seconds.map_or_else(|| "unknown".to_owned(), |seconds| format!("{seconds}s"))
            );
            progress(SnapshotProgress {
                database_id: database_id.to_owned(),
                table: target.source.name.clone(),
                chunk_id: chunk_id.clone(),
                rows: run_rows,
                bytes: run_bytes,
                eta_seconds,
            });
        }
        cursor = next_cursor;
        page = page.saturating_add(1);
        if key_indices.is_empty() && page.saturating_mul(options.chunk_rows) == usize::MAX {
            return Err(SnapshotError::InvalidConfiguration(
                "PK-less snapshot offset overflowed".to_owned(),
            ));
        }
    }
    pintail_log::log_info!(
        "snapshot table done db={database_id} table={} rows={run_rows} new_rows={newly_completed_rows} skipped_chunks={skipped_chunks} {}ms",
        target.source.name,
        started.elapsed().as_millis()
    );
    Ok(())
}

/// The store key of a keyless table's row at `offset` in the source's
/// unordered scan, as `convert_row` assigns it.
fn append_key(offset: usize) -> Result<PrimaryKey, SnapshotError> {
    Ok(PrimaryKey::new(vec![KeyPart::UInt64(
        u64::try_from(offset).unwrap_or(u64::MAX),
    )])?)
}

/// Whether a key orders the same in the store as under the source's ORDER
/// BY. Integer keys do; a string key sorts by its collation at the source and
/// by its bytes here, so a range bounded by one could take in rows another
/// chunk of the same copy wrote. Such a chunk declares no range and retires
/// only byte-identical earlier copies of itself.
fn order_safe(key: &PrimaryKey) -> bool {
    key.parts()
        .iter()
        .all(|part| matches!(part, KeyPart::Int64(_) | KeyPart::UInt64(_)))
}

/// The key's `TINYINT(1)` columns.
fn flags_in_key(table: &SourceTable) -> impl Iterator<Item = &SourceColumn> {
    table.columns.iter().filter(|column| {
        let named = |key: &String| key.eq_ignore_ascii_case(&column.name);
        column.pintail_type == DataType::Boolean && table.key.columns.iter().any(named)
    })
}

/// Whether a `TINYINT(1)` key column holds another number than 0 and 1. The
/// store has it as a truth value, so the source's order of such rows is not
/// the store's, and the rows of one chunk lie among those of others.
async fn holds_other_numbers(
    transaction: &mut Transaction<'static>,
    table: &SourceTable,
    qualified_table: &str,
) -> Result<bool, SnapshotError> {
    let ranges = flags_in_key(table)
        .map(|column| {
            let column = quote_identifier(&column.name);
            format!("{column} < 0 OR {column} > 1")
        })
        .collect::<Vec<_>>();
    if ranges.is_empty() {
        return Ok(false);
    }
    let found: Option<u8> = transaction
        .query_first(format!(
            "SELECT 1 FROM {qualified_table} WHERE {} LIMIT 1",
            ranges.join(" OR ")
        ))
        .await?;
    Ok(found.is_some())
}

/// The store key a source key cursor names, converted exactly as the
/// chunk's own rows are.
fn cursor_key(
    table: &SourceTable,
    key_indices: &[usize],
    cursor: &[MysqlValue],
) -> Result<PrimaryKey, SnapshotError> {
    let parts = key_indices
        .iter()
        .zip(cursor)
        .map(|(index, value)| {
            let column = &table.columns[*index];
            let value = map_mysql_value(&table.name, column, value.clone())?;
            key_part(&value).ok_or_else(|| SnapshotError::TypeMapping {
                table: table.name.clone(),
                column: column.name.clone(),
                reason: "key value is NULL or cannot be ordered".to_owned(),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(PrimaryKey::new(parts)?)
}

/// Runs CPU-bound work from inside an async task without holding up the
/// runtime: on a multi-thread runtime the thread's other tasks are handed
/// off first (`block_in_place`); a current-thread runtime has nobody to hand
/// them to and runs the work inline, as it always did.
fn run_blocking<T>(work: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(work)
        }
        _ => work(),
    }
}

/// Where a resumed copy continues after a chunk the journal holds complete.
#[derive(Debug, PartialEq)]
enum JournalResume {
    /// Skip the chunk and carry this cursor into the next page. Offset-paged
    /// (keyless) chunks carry no cursor at all, so they always skip.
    Skip(Option<Vec<MysqlValue>>),
    /// The journal cannot say where the chunk ended, so it is read again.
    Reread,
}

fn journal_cursor(
    record: &pintail_meta::SnapshotChunkRecord,
    keyless: bool,
    numbered: &[usize],
) -> Result<JournalResume, SnapshotError> {
    if keyless {
        return Ok(JournalResume::Skip(None));
    }
    match record.hi_key_json.as_deref() {
        Some(json) => Ok(JournalResume::Skip(Some(cursor_from_json(json, numbered)?))),
        None => Ok(JournalResume::Reread),
    }
}

/// What a value in the journal has beside itself where the source sorts it by
/// a number. A release before 0.1.9 reads the first of the two and is not
/// disturbed by it.
const NUMBER: &str = "number";

/// The reverse of [`cursor_json`]: the values, and then their numbers.
fn cursor_from_json(json: &str, numbered: &[usize]) -> Result<Vec<MysqlValue>, SnapshotError> {
    let values: Vec<serde_json::Value> = serde_json::from_str(json)
        .map_err(|error| SnapshotError::Metadata(anyhow::anyhow!("snapshot cursor: {error}")))?;
    let mut cursor = values
        .iter()
        .map(json_mysql_value)
        .collect::<Result<Vec<_>, _>>()?;
    cursor.extend(numbered.iter().map(|at| {
        let number = values.get(*at).and_then(|value| value.get(NUMBER));
        let number = number.and_then(serde_json::Value::as_u64);
        number.map_or(MysqlValue::NULL, MysqlValue::UInt)
    }));
    Ok(cursor)
}

fn json_mysql_value(value: &serde_json::Value) -> Result<MysqlValue, SnapshotError> {
    fn invalid(what: &str) -> SnapshotError {
        SnapshotError::Metadata(anyhow::anyhow!("snapshot cursor: invalid {what}"))
    }
    fn number<T: TryFrom<u64>>(value: &serde_json::Value, what: &str) -> Result<T, SnapshotError> {
        value
            .as_u64()
            .and_then(|number| T::try_from(number).ok())
            .ok_or_else(|| invalid(what))
    }
    let serde_json::Value::Object(fields) = value else {
        return if value.is_null() {
            Ok(MysqlValue::NULL)
        } else {
            Err(invalid("value"))
        };
    };
    let Some((kind, inner)) = fields.iter().next() else {
        return Err(invalid("value"));
    };
    Ok(match kind.as_str() {
        "int" => MysqlValue::Int(inner.as_i64().ok_or_else(|| invalid("int"))?),
        "uint" => MysqlValue::UInt(inner.as_u64().ok_or_else(|| invalid("uint"))?),
        "float_bits" => MysqlValue::Float(f32::from_bits(number(inner, "float")?)),
        "double_bits" => MysqlValue::Double(f64::from_bits(
            inner.as_u64().ok_or_else(|| invalid("double"))?,
        )),
        "bytes_hex" => {
            let hex = inner.as_str().ok_or_else(|| invalid("bytes"))?;
            if hex.len() % 2 != 0 {
                return Err(invalid("bytes"));
            }
            let bytes = (0..hex.len())
                .step_by(2)
                .map(|index| u8::from_str_radix(&hex[index..index + 2], 16))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| invalid("bytes"))?;
            MysqlValue::Bytes(bytes)
        }
        "date" => {
            let parts = inner
                .as_array()
                .filter(|parts| parts.len() == 7)
                .ok_or_else(|| invalid("date"))?;
            MysqlValue::Date(
                number(&parts[0], "date")?,
                number(&parts[1], "date")?,
                number(&parts[2], "date")?,
                number(&parts[3], "date")?,
                number(&parts[4], "date")?,
                number(&parts[5], "date")?,
                number(&parts[6], "date")?,
            )
        }
        "time" => {
            let parts = inner
                .as_array()
                .filter(|parts| parts.len() == 6)
                .ok_or_else(|| invalid("time"))?;
            MysqlValue::Time(
                parts[0].as_bool().ok_or_else(|| invalid("time"))?,
                number(&parts[1], "time")?,
                number(&parts[2], "time")?,
                number(&parts[3], "time")?,
                number(&parts[4], "time")?,
                number(&parts[5], "time")?,
            )
        }
        _ => return Err(invalid("kind")),
    })
}

fn reserve_snapshot_chunk(
    newly_completed: &AtomicUsize,
    maximum: Option<usize>,
) -> Result<bool, SnapshotError> {
    let Some(maximum) = maximum else {
        return Ok(false);
    };
    newly_completed
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |completed| {
            (completed < maximum).then(|| completed + 1)
        })
        .map(|_| true)
        .map_err(|completed_chunks| SnapshotError::Paused { completed_chunks })
}

fn convert_row(
    table: &SourceTable,
    row: Row,
    append_row_id: u64,
) -> Result<StoredRow, SnapshotError> {
    // A walk's numbers come after the columns.
    if row.len() < table.columns.len() {
        return Err(SnapshotError::TypeMapping {
            table: table.name.clone(),
            column: "<row>".to_owned(),
            reason: format!(
                "source returned {} values for {} projected columns",
                row.len(),
                table.columns.len()
            ),
        });
    }
    let values = row
        .unwrap()
        .into_iter()
        .zip(&table.columns)
        .map(|(value, column)| map_mysql_value(&table.name, column, value))
        .collect::<Result<Vec<_>, _>>()?;
    let key = if table.key.mode == KeyMode::AppendRowId {
        PrimaryKey::new(vec![KeyPart::UInt64(append_row_id)])?
    } else {
        let parts = table
            .key
            .columns
            .iter()
            .map(|key| {
                let index = table
                    .columns
                    .iter()
                    .position(|column| column.name.eq_ignore_ascii_case(key))
                    .ok_or_else(|| SnapshotError::TypeMapping {
                        table: table.name.clone(),
                        column: key.clone(),
                        reason: "key column is absent from the materialized row".to_owned(),
                    })?;
                key_part(&values[index]).ok_or_else(|| SnapshotError::TypeMapping {
                    table: table.name.clone(),
                    column: key.clone(),
                    reason: "key value is NULL or cannot be ordered".to_owned(),
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        PrimaryKey::new(parts)?
    };
    Ok(StoredRow::new(key, values, 0, false))
}

/// Converts one value returned by a source query using probed column metadata.
///
/// CDC reuses this normalization after adapting binlog-only representations
/// such as ENUM indexes and packed timestamps.
///
/// # Errors
///
/// Returns a typed mapping error when the source representation is invalid.
pub fn map_mysql_value(
    table: &str,
    column: &SourceColumn,
    value: MysqlValue,
) -> Result<Value, SnapshotError> {
    if value == MysqlValue::NULL {
        return Ok(Value::Null);
    }
    let mapped = match column.pintail_type {
        DataType::Boolean => Value::Boolean(mysql_bool(&value).ok_or_else(|| {
            mapping_error(table, column, "expected a MySQL boolean/integer value")
        })?),
        DataType::Int8 | DataType::Int16 | DataType::Int32 | DataType::Int64 => {
            let value = mysql_i64(&value)
                .ok_or_else(|| mapping_error(table, column, "expected a signed integer"))?;
            validate_signed_range(column.pintail_type, value)
                .map_err(|reason| mapping_error(table, column, reason))?;
            Value::Int64(value)
        }
        DataType::UInt8
        | DataType::UInt16
        | DataType::UInt32
        | DataType::UInt64
        | DataType::Year => {
            let value = if column.mysql_data_type.eq_ignore_ascii_case("bit")
                && let MysqlValue::Bytes(bytes) = &value
            {
                // BIT payloads are big-endian bytes even when every byte
                // happens to spell an ASCII decimal digit.
                (bytes.len() <= 8).then(|| {
                    bytes
                        .iter()
                        .fold(0_u64, |bits, byte| (bits << 8) | u64::from(*byte))
                })
            } else {
                mysql_u64(&value)
            }
            .ok_or_else(|| mapping_error(table, column, "expected an unsigned integer"))?;
            validate_unsigned_range(column.pintail_type, value)
                .map_err(|reason| mapping_error(table, column, reason))?;
            Value::UInt64(value)
        }
        DataType::Float32 | DataType::Float64 => Value::float64(
            mysql_f64(&value)
                .ok_or_else(|| mapping_error(table, column, "expected a floating-point value"))?,
        ),
        DataType::Decimal { .. } => Value::Utf8(
            mysql_text(&value)
                .ok_or_else(|| mapping_error(table, column, "expected decimal text"))?,
        ),
        DataType::Date32 => match normalize_date(&value) {
            Some(value) => Value::Utf8(value),
            None => Value::Null,
        },
        DataType::DateTime64 { fsp } => match normalize_datetime(&value, fsp) {
            Some(value) => Value::Utf8(value),
            None => Value::Null,
        },
        DataType::Time64 { fsp } => Value::Utf8(
            normalize_time(&value, fsp)
                .ok_or_else(|| mapping_error(table, column, "invalid MySQL TIME value"))?,
        ),
        DataType::Utf8 => {
            let mut text = mysql_text(&value)
                .ok_or_else(|| mapping_error(table, column, "value is not valid UTF-8"))?;
            // A CHAR(n) value is stored without its trailing spaces: that is
            // what a row image carries and what a default session reads. A
            // source whose sql_mode has PAD_CHAR_TO_FULL_LENGTH reads it back
            // padded to n, and the copy would then disagree with every
            // change streamed after it.
            if column.mysql_data_type.eq_ignore_ascii_case("char") {
                text.truncate(text.trim_end_matches(' ').len());
            }
            Value::Utf8(text)
        }
        DataType::Binary => Value::Binary(
            // Geometry stays in MySQL's internal format - 4-byte SRID then
            // WKB - because that is byte-for-byte what a MySQL client reads
            // back with SELECT. Stripping the SRID here made every geometry
            // differ from the source (#263), and the poll path once stripped
            // AGAIN on top of ST_AsWKB, corrupting reconciled values.
            mysql_bytes(value)
                .ok_or_else(|| mapping_error(table, column, "expected binary bytes"))?,
        ),
        DataType::Json => {
            let text = mysql_text(&value)
                .ok_or_else(|| mapping_error(table, column, "JSON is not valid UTF-8"))?;
            // Numbers keep their spelling: a DECIMAL member reads `1.50`
            // from the source, and stores as that, not as the `1.5` a
            // parsed number would print.
            Value::Utf8(
                pintail_types::mysql_json_document_text(&text).map_err(|error| {
                    mapping_error(table, column, format!("invalid JSON: {error}"))
                })?,
            )
        }
    };
    Ok(mapped)
}

fn mapping_error(table: &str, column: &SourceColumn, reason: impl Into<String>) -> SnapshotError {
    SnapshotError::TypeMapping {
        table: table.to_owned(),
        column: column.name.clone(),
        reason: reason.into(),
    }
}

fn mysql_bool(value: &MysqlValue) -> Option<bool> {
    match value {
        MysqlValue::Int(value) => Some(*value != 0),
        MysqlValue::UInt(value) => Some(*value != 0),
        MysqlValue::Bytes(value) => match value.as_slice() {
            b"0" | [0] => Some(false),
            b"1" | [1] => Some(true),
            _ => std::str::from_utf8(value)
                .ok()?
                .parse::<i64>()
                .ok()
                .map(|value| value != 0),
        },
        _ => None,
    }
}

fn mysql_i64(value: &MysqlValue) -> Option<i64> {
    match value {
        MysqlValue::Int(value) => Some(*value),
        MysqlValue::UInt(value) => i64::try_from(*value).ok(),
        MysqlValue::Bytes(value) => std::str::from_utf8(value).ok()?.parse().ok(),
        _ => None,
    }
}

fn mysql_u64(value: &MysqlValue) -> Option<u64> {
    match value {
        MysqlValue::UInt(value) => Some(*value),
        MysqlValue::Int(value) => u64::try_from(*value).ok(),
        MysqlValue::Bytes(value) if value.len() <= 8 && !value.iter().all(u8::is_ascii_digit) => {
            Some(
                value
                    .iter()
                    .fold(0_u64, |result, byte| (result << 8) | u64::from(*byte)),
            )
        }
        MysqlValue::Bytes(value) => std::str::from_utf8(value).ok()?.parse().ok(),
        _ => None,
    }
}

#[allow(clippy::cast_precision_loss)]
fn mysql_f64(value: &MysqlValue) -> Option<f64> {
    match value {
        MysqlValue::Float(value) => Some(f64::from(*value)),
        MysqlValue::Double(value) => Some(*value),
        MysqlValue::Int(value) => Some(*value as f64),
        MysqlValue::UInt(value) => Some(*value as f64),
        MysqlValue::Bytes(value) => std::str::from_utf8(value).ok()?.parse().ok(),
        _ => None,
    }
}

fn mysql_text(value: &MysqlValue) -> Option<String> {
    match value {
        MysqlValue::Bytes(value) => String::from_utf8(value.clone()).ok(),
        MysqlValue::Int(value) => Some(value.to_string()),
        MysqlValue::UInt(value) => Some(value.to_string()),
        MysqlValue::Float(value) => Some(value.to_string()),
        MysqlValue::Double(value) => Some(value.to_string()),
        MysqlValue::Date(year, month, day, hour, minute, second, micros) => Some(
            format_mysql_datetime(*year, *month, *day, *hour, *minute, *second, *micros, 6),
        ),
        MysqlValue::Time(negative, days, hours, minutes, seconds, micros) => Some(
            format_mysql_time(*negative, *days, *hours, *minutes, *seconds, *micros, 6),
        ),
        MysqlValue::NULL => None,
    }
}

fn mysql_bytes(value: MysqlValue) -> Option<Vec<u8>> {
    match value {
        MysqlValue::Bytes(value) => Some(value),
        _ => mysql_text(&value).map(String::into_bytes),
    }
}

fn validate_signed_range(data_type: DataType, value: i64) -> Result<(), &'static str> {
    let valid = match data_type {
        DataType::Int8 => i8::try_from(value).is_ok(),
        DataType::Int16 => i16::try_from(value).is_ok(),
        DataType::Int32 => i32::try_from(value).is_ok(),
        DataType::Int64 => true,
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err("signed value exceeds the declared source width")
    }
}

fn validate_unsigned_range(data_type: DataType, value: u64) -> Result<(), &'static str> {
    let valid = match data_type {
        DataType::UInt8 => u8::try_from(value).is_ok(),
        DataType::UInt16 => u16::try_from(value).is_ok(),
        DataType::UInt32 => u32::try_from(value).is_ok(),
        DataType::UInt64 => true,
        DataType::Year => value == 0 || (1901..=2155).contains(&value),
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err("unsigned value exceeds the declared source width")
    }
}

/// `MySQL`'s all-zero date, which is a value rather than an absence.
///
/// Legacy sources are full of these: every `MySQL` before 5.7 accepted
/// `0000-00-00` by default. `MySQL` returns it from a `SELECT`, does not match
/// it with `IS NULL`, and counts it in `COUNT(column)`. Mapping it to NULL -
/// as this did - inverted all three of those, silently.
const ZERO_DATE: &str = "0000-00-00";
const ZERO_DATETIME: &str = "0000-00-00 00:00:00";

/// Whether every date component is zero, which is the all-zero date rather
/// than a merely invalid one like February 31st.
const fn is_zero_date(year: u16, month: u8, day: u8) -> bool {
    year == 0 && month == 0 && day == 0
}

/// The all-zero datetime rendered at the column's fractional precision, so
/// it matches the width every other value of that column carries.
fn zero_datetime_text(fsp: u8) -> String {
    if fsp == 0 {
        return ZERO_DATETIME.to_owned();
    }
    format!("{ZERO_DATETIME}.{}", "0".repeat(usize::from(fsp)))
}

fn normalize_date(value: &MysqlValue) -> Option<String> {
    let (year, month, day) = match value {
        MysqlValue::Date(year, month, day, ..) => (*year, *month, *day),
        MysqlValue::Bytes(value) => {
            let value = std::str::from_utf8(value).ok()?;
            let date = value.get(..10)?;
            let mut parts = date.split('-');
            (
                parts.next()?.parse().ok()?,
                parts.next()?.parse().ok()?,
                parts.next()?.parse().ok()?,
            )
        }
        _ => return None,
    };
    // Preserved verbatim: it is a value MySQL round-trips, not a missing
    // one - and so is a date only a lenient source holds, such as
    // February 30th or a zero month.
    if is_zero_date(year, month, day) {
        return Some(ZERO_DATE.to_owned());
    }
    storable_date(year, month, day).then(|| format!("{year:04}-{month:02}-{day:02}"))
}

/// Whether a source can hold these date parts. A strict source rejects
/// February 30th and zero months or days, but one running with
/// `ALLOW_INVALID_DATES`, or without `NO_ZERO_IN_DATE`, stores them and hands
/// them back from every `SELECT`. The part ranges themselves are fixed by
/// the storage format, so anything outside them never came from a source.
const fn storable_date(year: u16, month: u8, day: u8) -> bool {
    year <= 9999 && month <= 12 && day <= 31
}

const fn storable_time(hour: u8, minute: u8, second: u8, micros: u32) -> bool {
    hour < 24 && minute < 60 && second < 60 && micros < 1_000_000
}

/// `YYYY-MM-DD HH:MM:SS[.ffffff]` (or with a `T`) read part by part, so a
/// date a calendar would reject still yields its parts.
fn datetime_parts(text: &str) -> Option<(u16, u8, u8, u8, u8, u8, u32)> {
    let (date, time) = text.split_once([' ', 'T'])?;
    let mut date = date.split('-');
    let (year, month, day) = (
        date.next()?.parse().ok()?,
        date.next()?.parse().ok()?,
        date.next()?.parse().ok()?,
    );
    let (clock, fraction) = time.split_once('.').unwrap_or((time, ""));
    let mut clock = clock.split(':');
    let (hour, minute, second) = (
        clock.next()?.parse().ok()?,
        clock.next()?.parse().ok()?,
        clock.next()?.parse().ok()?,
    );
    if date.next().is_some() || clock.next().is_some() {
        return None;
    }
    if !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let digits: String = fraction.chars().chain("000000".chars()).take(6).collect();
    Some((year, month, day, hour, minute, second, digits.parse().ok()?))
}

fn normalize_datetime(value: &MysqlValue, fsp: u8) -> Option<String> {
    let (year, month, day, hour, minute, second, micros) = match value {
        MysqlValue::Date(year, month, day, hour, minute, second, micros) => {
            (*year, *month, *day, *hour, *minute, *second, *micros)
        }
        MysqlValue::Bytes(value) => {
            let value = std::str::from_utf8(value).ok()?;
            if value.starts_with(ZERO_DATE) {
                return Some(zero_datetime_text(fsp));
            }
            datetime_parts(value)?
        }
        _ => return None,
    };
    // Same reasoning as the zero date: MySQL round-trips this rather than
    // treating it as absent, and so a lenient source's February 30th.
    if is_zero_date(year, month, day) {
        return Some(zero_datetime_text(fsp));
    }
    (storable_date(year, month, day) && storable_time(hour, minute, second, micros))
        .then(|| format_mysql_datetime(year, month, day, hour, minute, second, micros, fsp))
}

fn normalize_time(value: &MysqlValue, fsp: u8) -> Option<String> {
    match value {
        MysqlValue::Time(negative, days, hours, minutes, seconds, micros) => Some(
            format_mysql_time(*negative, *days, *hours, *minutes, *seconds, *micros, fsp),
        ),
        MysqlValue::Bytes(value) => {
            let value = std::str::from_utf8(value).ok()?;
            if value.is_empty() {
                None
            } else {
                Some(value.to_owned())
            }
        }
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn format_mysql_datetime(
    year: u16,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
    micros: u32,
    fsp: u8,
) -> String {
    let mut value = format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}");
    append_fraction(&mut value, micros, fsp);
    value
}

fn format_mysql_time(
    negative: bool,
    days: u32,
    hours: u8,
    minutes: u8,
    seconds: u8,
    micros: u32,
    fsp: u8,
) -> String {
    let total_hours = u64::from(days)
        .saturating_mul(24)
        .saturating_add(u64::from(hours));
    let sign = if negative { "-" } else { "" };
    let mut value = format!("{sign}{total_hours:02}:{minutes:02}:{seconds:02}");
    append_fraction(&mut value, micros, fsp);
    value
}

fn append_fraction(value: &mut String, micros: u32, fsp: u8) {
    if fsp == 0 {
        return;
    }
    let fraction = format!("{micros:06}");
    value.push('.');
    value.push_str(&fraction[..usize::from(fsp.min(6))]);
}

fn key_part(value: &Value) -> Option<KeyPart> {
    match value {
        Value::Null => None,
        Value::Boolean(value) => Some(KeyPart::UInt64(u64::from(*value))),
        Value::Int64(value) => Some(KeyPart::Int64(*value)),
        Value::UInt64(value) => Some(KeyPart::UInt64(*value)),
        Value::Float64(value) => {
            let normalized = if value.get() == 0.0 { 0.0 } else { value.get() };
            Some(KeyPart::Utf8(normalized.to_string()))
        }
        Value::Utf8(value) | Value::Enum { label: value, .. } => Some(KeyPart::Utf8(value.clone())),
        Value::DecimalAverage(average) => {
            let value = &average.label;
            Some(KeyPart::Utf8(value.clone()))
        }
        Value::Binary(value) => Some(KeyPart::Binary(value.clone())),
    }
}

/// How far the source on `connection` has got.
///
/// A server without a binary log, or one that does not let the account ask,
/// says so, and has no position to give. Where it did not get to answer, the
/// position is not known to be missing: rows stored without it would pass for
/// rows that need none.
///
/// # Errors
///
/// Returns an error when the source did not answer, or not in a form that can
/// be read.
async fn capture_position(
    connection: &mut mysql_async::Conn,
    flavor: SourceFlavor,
) -> Result<SnapshotPosition, SnapshotError> {
    let mut file_position = None;
    for query in ["SHOW BINARY LOG STATUS", "SHOW MASTER STATUS"] {
        if let Some(row) = answered(connection.query_first::<Row, _>(query).await)? {
            let file = row.as_ref(0).and_then(mysql_text).ok_or_else(|| {
                SnapshotError::InvalidConfiguration(
                    "binlog status did not contain a file name".to_owned(),
                )
            })?;
            let position = row.as_ref(1).and_then(mysql_u64).ok_or_else(|| {
                SnapshotError::InvalidConfiguration(
                    "binlog status did not contain a numeric position".to_owned(),
                )
            })?;
            file_position = Some((file, position));
            break;
        }
    }
    let gtid_query = match flavor {
        SourceFlavor::Mysql => "SELECT @@GLOBAL.gtid_executed",
        SourceFlavor::MariaDb => "SELECT @@GLOBAL.gtid_binlog_pos",
    };
    let gtid = answered(connection.query_first::<String, _>(gtid_query).await)?
        .filter(|value| !value.is_empty());
    Ok(if let Some(set) = gtid {
        SnapshotPosition::Gtid {
            set,
            file: file_position.as_ref().map(|(file, _)| file.clone()),
            position: file_position.as_ref().map(|(_, position)| *position),
        }
    } else if let Some((file, position)) = file_position {
        SnapshotPosition::FilePosition { file, position }
    } else {
        SnapshotPosition::Unavailable
    })
}

/// What was asked for, or nothing where the source refuses to say it.
fn answered<T>(
    asked: Result<Option<T>, mysql_async::Error>,
) -> Result<Option<T>, mysql_async::Error> {
    match asked {
        Err(error) if pintail_probe::is_an_answer(&error) => Ok(None),
        asked => asked,
    }
}

/// What a server calls itself: its UUID, or where it has none (`MariaDB`) its
/// host, port and number. `None` when it does not say.
pub async fn server_name(connection: &mut mysql_async::Conn) -> Option<String> {
    for query in [
        "SELECT @@server_uuid",
        "SELECT CONCAT(@@hostname, ':', @@port, '/', @@server_id)",
    ] {
        if let Ok(Some(Some(name))) = connection.query_first::<Option<String>, _>(query).await
            && !name.is_empty()
        {
            return Some(name);
        }
    }
    None
}

/// What is kept about the source with the `position` of a copy: the server a
/// position by file and offset is of, and for a stream that goes by the names
/// of transactions the place in whose log it is. By that it finds the
/// transactions that have none. A source that does not name all of them at the
/// moment is noted. `None` takes a mark away.
///
/// The file is opened for when it says that it was begun, which it says for as
/// long as it is there: under the lock, or it could be another one by then.
/// Without the lock, transactions executed `before` the position was asked for
/// are the only ones certain to be in that file or an earlier one.
async fn marks_of(
    metadata: &MetaStore,
    database_id: &str,
    connection: &mut mysql_async::Conn,
    position: &SnapshotPosition,
    (flavor, before): (SourceFlavor, Option<&str>),
    (copied_from, reads): (Option<String>, bool),
) -> Result<Vec<(SourceMark, Option<String>)>, SnapshotError> {
    let mut marks = Vec::new();
    marks.extend(copied_from.map(|server| (SourceMark::CopiedFrom, Some(server))));
    let SnapshotPosition::Gtid {
        set,
        file,
        position,
    } = position
    else {
        return Ok(marks);
    };
    if flavor != SourceFlavor::Mysql {
        return Ok(marks);
    }
    // In one question: the lock is held.
    let said = connection
        .query_first::<(String, String), _>("SELECT @@server_uuid, @@GLOBAL.gtid_mode")
        .await;
    let Some((server, mode)) = answered(said)? else {
        return Ok(marks);
    };
    let unnamed = !mode.eq_ignore_ascii_case("ON");
    if metadata.snapshot_checkpoint(database_id)?.is_some() {
        // One of the tables, beside others that were copied before. Where it
        // has to wait for the lock nothing is read, and nothing is changed.
        if reads {
            metadata.a_table_comes_from(database_id, &server, unnamed)?;
        } else if unnamed {
            metadata.owe_for_server(database_id, &server)?;
        }
        return Ok(marks);
    }
    let owed = metadata.owed_while_copying(database_id, &server, unnamed)?;
    marks.push((SourceMark::UnnamedOn, owed));
    let ahead = match before {
        None => String::new(),
        Some(before) => connection
            .exec_first("SELECT GTID_SUBTRACT(?, ?)", (set, before))
            .await?
            .unwrap_or_default(),
    };
    if let (Some(file), Some(position)) = (file.clone(), *position)
        && let Some(begun) = file_begun(connection.opts(), &server, (&file, position)).await?
    {
        let place = LogPlace {
            server,
            file,
            position,
            begun,
            ahead,
            missed: false,
        };
        marks.push((SourceMark::Place, Some(place.encoded())));
    }
    Ok(marks)
}

/// When `file` in the log of `server` was begun, and by the server of which
/// number, as its first event says. `None` where it is not dated, or the
/// account may not read the log.
///
/// It is opened at the `position` of the copy, where it ends for now: a server
/// says how the file began there too, and has nothing more to send. From its
/// first byte on it would send all of it, and behind a proxy can go on with
/// that for a minute after the connection was closed. It keeps the file from
/// being purged for as long.
async fn file_begun(
    opts: &mysql_async::Opts,
    server: &str,
    (file, position): (&str, u64),
) -> Result<Option<(u32, u32)>, SnapshotError> {
    /// The lock is held for as long.
    const WITHIN: std::time::Duration = std::time::Duration::from_secs(10);
    /// How often another server may answer at the address.
    const TRIES: usize = 8;
    let read = async {
        for _ in 0..TRIES {
            // Of no pool: where the limit cuts this off, an answer can still be on
            // its way, and whoever is next would read that as its own.
            let mut connection =
                pintail_probe::reaching(|| mysql_async::Conn::new(opts.clone())).await?;
            let answers = connection
                .query_first::<String, _>("SELECT @@server_uuid")
                .await?;
            if answers.as_deref() != Some(server) {
                continue;
            }
            let number = log_reader_number(connection.id());
            let request = mysql_async::BinlogStreamRequest::new(number)
                .with_filename(file.as_bytes())
                .with_pos(position)
                .with_non_blocking();
            let mut stream = connection.get_binlog_stream(request).await?;
            while let Some(event) = stream.next().await {
                let event = event?;
                let header = event.header();
                // The event before it only names the file.
                if header.event_type_raw() == FORMAT_DESCRIPTION_EVENT {
                    let begun = (header.timestamp(), header.server_id());
                    return Ok(Some(begun).filter(|(time, _)| *time != 0));
                }
            }
            return Ok(None);
        }
        Err(mysql_async::Error::from(std::io::Error::other(
            "another server answered than is copied from",
        )))
    };
    match tokio::time::timeout(WITHIN, read).await {
        Ok(begun) => Ok(answered(begun)?),
        Err(_) => Err(SnapshotError::Mysql(
            std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the source did not open its log in time",
            )
            .into(),
        )),
    }
}

/// The type of the event that begins a log file.
const FORMAT_DESCRIPTION_EVENT: u8 = 0x0f;

/// A number for a short look at the log: a server ends the stream of a replica
/// when another of the same number comes.
fn log_reader_number(connection: u32) -> u32 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |now| now.subsec_nanos());
    0x8000_0000 | (now ^ connection.rotate_left(16))
}

fn preserve_handoff_position(
    metadata: &MetaStore,
    database_id: &str,
    position: &SnapshotPosition,
    marks: &[(SourceMark, Option<String>)],
) -> Result<SnapshotPosition, SnapshotError> {
    let now = Utc::now().to_rfc3339();
    // Of the position kept, not of a later copy's: before it, so that no
    // position is ever there without it.
    if metadata.snapshot_checkpoint(database_id)?.is_none() {
        for (mark, value) in marks {
            metadata.set_source_mark(*mark, database_id, value.as_deref())?;
        }
    }
    match position {
        SnapshotPosition::Gtid {
            set,
            file,
            position,
        } => metadata.insert_snapshot_checkpoint_if_absent(
            database_id,
            "gtid",
            Some(set),
            file.as_deref(),
            *position,
            &now,
        )?,
        SnapshotPosition::FilePosition { file, position } => {
            metadata.insert_snapshot_checkpoint_if_absent(
                database_id,
                "filepos",
                None,
                Some(file),
                Some(*position),
                &now,
            )?;
        }
        SnapshotPosition::Unavailable => metadata.insert_snapshot_checkpoint_if_absent(
            database_id,
            "polling",
            None,
            None,
            None,
            &now,
        )?,
    }
    let checkpoint = metadata.snapshot_checkpoint(database_id)?.ok_or_else(|| {
        SnapshotError::InvalidConfiguration(
            "snapshot handoff checkpoint was not persisted".to_owned(),
        )
    })?;
    match checkpoint.kind.as_str() {
        "gtid" => Ok(SnapshotPosition::Gtid {
            set: checkpoint.gtid_set.ok_or_else(|| {
                SnapshotError::InvalidConfiguration(
                    "GTID snapshot checkpoint is missing its GTID set".to_owned(),
                )
            })?,
            file: checkpoint.binlog_file,
            position: checkpoint.binlog_pos,
        }),
        "filepos" => Ok(SnapshotPosition::FilePosition {
            file: checkpoint.binlog_file.ok_or_else(|| {
                SnapshotError::InvalidConfiguration(
                    "file/position snapshot checkpoint is missing its file".to_owned(),
                )
            })?,
            position: checkpoint.binlog_pos.ok_or_else(|| {
                SnapshotError::InvalidConfiguration(
                    "file/position snapshot checkpoint is missing its position".to_owned(),
                )
            })?,
        }),
        "polling" => Ok(SnapshotPosition::Unavailable),
        kind => Err(SnapshotError::InvalidConfiguration(format!(
            "unsupported snapshot checkpoint kind {kind}"
        ))),
    }
}

/// Where a walk stands, for the journal: its values, each with its number
/// where it has one, which come after all of them.
fn cursor_json(values: &[MysqlValue], numbered: &[usize]) -> Result<String, SnapshotError> {
    let (values, numbers) = values.split_at(values.len() - numbered.len());
    let mut values = values.iter().map(mysql_value_json).collect::<Vec<_>>();
    for (at, number) in numbered.iter().zip(numbers) {
        let number = match number {
            MysqlValue::UInt(number) => *number,
            MysqlValue::Int(number) => number.cast_unsigned(),
            _ => continue,
        };
        if let Some(serde_json::Value::Object(value)) = values.get_mut(*at) {
            value.insert(NUMBER.to_owned(), number.into());
        }
    }
    serde_json::to_string(&values).map_err(|error| SnapshotError::Metadata(anyhow::anyhow!(error)))
}

fn mysql_value_json(value: &MysqlValue) -> serde_json::Value {
    match value {
        MysqlValue::NULL => serde_json::Value::Null,
        MysqlValue::Bytes(value) => {
            let hex = value.iter().fold(String::new(), |mut output, byte| {
                write!(output, "{byte:02x}").expect("writing to a string cannot fail");
                output
            });
            json!({"bytes_hex": hex})
        }
        MysqlValue::Int(value) => json!({"int": value}),
        MysqlValue::UInt(value) => json!({"uint": value}),
        MysqlValue::Float(value) => json!({"float_bits": value.to_bits()}),
        MysqlValue::Double(value) => json!({"double_bits": value.to_bits()}),
        MysqlValue::Date(year, month, day, hour, minute, second, micros) => {
            json!({"date": [year, month, day, hour, minute, second, micros]})
        }
        MysqlValue::Time(negative, days, hours, minutes, seconds, micros) => {
            json!({"time": [negative, days, hours, minutes, seconds, micros]})
        }
    }
}

fn quote_identifier(identifier: &str) -> String {
    format!("`{}`", identifier.replace('`', "``"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{
        append_fraction, key_part, normalize_date, normalize_datetime, normalize_time,
        quote_identifier, reserve_snapshot_chunk,
    };
    use mysql_async::Value as MysqlValue;
    use pintail_types::{KeyPart, Value};
    use std::sync::atomic::AtomicUsize;

    pub(crate) fn source_column(
        data_type: &str,
        column_type: &str,
        pintail_type: pintail_types::DataType,
    ) -> pintail_probe::SourceColumn {
        pintail_probe::SourceColumn {
            id: 1,
            name: "value".to_owned(),
            mysql_data_type: data_type.to_owned(),
            mysql_column_type: column_type.to_owned(),
            pintail_type,
            nullable: true,
            character_set: Some("utf8mb4".to_owned()),
            collation: Some("utf8mb4_0900_ai_ci".to_owned()),
            generated_stored: false,
            generation_expression: String::new(),
            generation_captured: true,
            extra: String::new(),
            auto_increment: false,
            default_value: None,
            default_generated: false,
            absent_fill: None,
            ordinal: 0,
        }
    }

    /// A copy stores values exactly as the changes streamed after it carry
    /// them: a CHAR without its pad spaces even from a source that reads it
    /// back padded, and a JSON document with each number as the source
    /// printed it.
    #[test]
    fn copied_values_match_the_streamed_form() {
        let fixed = source_column("char", "char(5)", pintail_types::DataType::Utf8);
        let text = source_column("varchar", "varchar(5)", pintail_types::DataType::Utf8);
        let map = |column, bytes: &[u8]| {
            super::map_mysql_value("t", column, MysqlValue::Bytes(bytes.to_vec())).expect("maps")
        };
        assert_eq!(map(&fixed, b"q    "), Value::Utf8("q".to_owned()));
        assert_eq!(map(&fixed, b" a b "), Value::Utf8(" a b".to_owned()));
        assert_eq!(map(&text, b"q  "), Value::Utf8("q  ".to_owned()));
        let json = source_column("json", "json", pintail_types::DataType::Json);
        assert_eq!(
            map(&json, br#"{"e": 3.000, "d": 1.50}"#),
            Value::Utf8(r#"{"d": 1.50, "e": 3.000}"#.to_owned())
        );
        assert!(super::map_mysql_value("t", &json, MysqlValue::Bytes(b"{".to_vec())).is_err());
    }

    #[test]
    fn a_journal_cursor_round_trips_every_value_kind() {
        let values = vec![
            MysqlValue::NULL,
            MysqlValue::Int(-42),
            MysqlValue::UInt(u64::MAX),
            MysqlValue::Float(1.5),
            MysqlValue::Double(-2.25),
            MysqlValue::Bytes(vec![0, 255, 16, 222]),
            MysqlValue::Date(2026, 9, 5, 7, 55, 45, 123_456),
            MysqlValue::Time(true, 3, 4, 5, 6, 7),
        ];
        let json = super::cursor_json(&values, &[]).expect("encode");
        assert_eq!(super::cursor_from_json(&json, &[]).expect("decode"), values);
        assert!(super::cursor_from_json("[{\"kind\":1}]", &[]).is_err());
        assert!(super::cursor_from_json("[{\"bytes_hex\":\"abc\"}]", &[]).is_err());
    }

    /// An earlier release takes the first entry of a value for the value.
    #[test]
    fn a_label_is_journaled_with_its_number_beside_it() {
        let text = |value: &str| MysqlValue::Bytes(value.into());
        let cursor = [text("b"), MysqlValue::Int(7), MysqlValue::NULL];
        let cursor = [&cursor[..], &[MysqlValue::UInt(2), MysqlValue::NULL]].concat();
        let json = super::cursor_json(&cursor, &[0, 2]).expect("encode");
        assert_eq!(json, r#"[{"bytes_hex":"62","number":2},{"int":7},null]"#);
        assert_eq!(
            super::cursor_from_json(&json, &[0, 2]).expect("decode"),
            cursor
        );
        assert_eq!(
            super::cursor_from_json(&json, &[]).expect("decode"),
            cursor[..3]
        );
        assert!(!super::pages_went_by_text(Some(&json), &[0, 2]));
        let earlier = r#"[{"bytes_hex":"62"},{"int":7},null]"#;
        assert!(super::pages_went_by_text(Some(earlier), &[0, 2]));
        assert!(!super::pages_went_by_text(Some(earlier), &[2]));
        assert!(!super::pages_went_by_text(None, &[0]));
    }

    #[test]
    fn a_completed_chunk_resumes_from_its_journaled_upper_key() {
        let record = pintail_meta::SnapshotChunkRecord {
            chunk_id: "chunk-00000000000000000003".to_owned(),
            lo_key_json: Some("[{\"int\":300000}]".to_owned()),
            hi_key_json: Some("[{\"int\":400000}]".to_owned()),
            status: pintail_meta::SnapshotChunkStatus::Completed,
            rows: 100_000,
        };
        assert_eq!(
            super::journal_cursor(&record, false, &[]).expect("cursor"),
            super::JournalResume::Skip(Some(vec![MysqlValue::Int(400_000)]))
        );
        // Offset paging carries no cursor; the page number is the resume.
        assert_eq!(
            super::journal_cursor(&record, true, &[]).expect("cursor"),
            super::JournalResume::Skip(None)
        );
        // A keyed chunk without an upper key has to be read again.
        let mut bare = record;
        bare.hi_key_json = None;
        assert_eq!(
            super::journal_cursor(&bare, false, &[]).expect("cursor"),
            super::JournalResume::Reread
        );
    }

    #[test]
    fn preserves_zero_dates_and_nulls_only_genuinely_invalid_ones() {
        // MySQL returns the all-zero date from a SELECT, does not match it
        // with IS NULL, and counts it. Mapping it to NULL inverted all three.
        assert_eq!(
            normalize_date(&MysqlValue::Date(0, 0, 0, 0, 0, 0, 0)),
            Some("0000-00-00".to_owned())
        );
        assert_eq!(
            normalize_date(&MysqlValue::Bytes(b"0000-00-00".to_vec())),
            Some("0000-00-00".to_owned())
        );
        // A zero datetime carries the column's fractional width, so it is
        // the same shape as every other value in that column.
        assert_eq!(
            normalize_datetime(&MysqlValue::Date(0, 0, 0, 0, 0, 0, 0), 0),
            Some("0000-00-00 00:00:00".to_owned())
        );
        assert_eq!(
            normalize_datetime(&MysqlValue::Date(0, 0, 0, 0, 0, 0, 0), 3),
            Some("0000-00-00 00:00:00.000".to_owned())
        );
        assert_eq!(
            normalize_datetime(&MysqlValue::Bytes(b"0000-00-00 00:00:00".to_vec()), 6),
            Some("0000-00-00 00:00:00.000000".to_owned())
        );

        // A lenient source holds dates a calendar rejects and returns them
        // from every SELECT, so they are values too.
        assert_eq!(
            normalize_date(&MysqlValue::Date(2024, 2, 30, 0, 0, 0, 0)),
            Some("2024-02-30".to_owned())
        );
        assert_eq!(
            normalize_date(&MysqlValue::Date(2024, 0, 1, 0, 0, 0, 0)),
            Some("2024-00-01".to_owned())
        );
        assert_eq!(
            normalize_datetime(&MysqlValue::Date(2024, 2, 30, 12, 0, 0, 0), 0),
            Some("2024-02-30 12:00:00".to_owned())
        );
        assert_eq!(
            normalize_datetime(&MysqlValue::Bytes(b"2024-04-31 23:59:59.5".to_vec()), 2),
            Some("2024-04-31 23:59:59.50".to_owned())
        );
        // Parts outside what the storage format holds never came from a
        // source.
        assert_eq!(
            normalize_date(&MysqlValue::Date(2024, 13, 1, 0, 0, 0, 0)),
            None
        );
        assert_eq!(
            normalize_datetime(&MysqlValue::Date(2024, 2, 1, 24, 0, 0, 0), 0),
            None
        );

        // Ordinary values are unaffected.
        assert_eq!(
            normalize_date(&MysqlValue::Date(1000, 1, 1, 0, 0, 0, 0)),
            Some("1000-01-01".to_owned())
        );
        assert_eq!(
            normalize_datetime(&MysqlValue::Date(2024, 2, 29, 12, 34, 56, 123_456), 3),
            Some("2024-02-29 12:34:56.123".to_owned())
        );
    }

    #[test]
    fn formats_mysql_times_beyond_one_day() {
        assert_eq!(
            normalize_time(&MysqlValue::Time(true, 2, 3, 4, 5, 600_000), 1),
            Some("-51:04:05.6".to_owned())
        );
    }

    #[test]
    fn produces_orderable_physical_keys_and_quotes_identifiers() {
        assert_eq!(
            key_part(&Value::float64(-0.0)),
            Some(KeyPart::Utf8("0".to_owned()))
        );
        assert_eq!(quote_identifier("a`b"), "`a``b`");
        let mut value = "x".to_owned();
        append_fraction(&mut value, 42, 6);
        assert_eq!(value, "x.000042");
    }

    #[test]
    fn chunk_budget_reservation_is_exact() {
        let completed = AtomicUsize::new(0);
        assert!(reserve_snapshot_chunk(&completed, Some(1)).expect("first reservation"));
        let error = reserve_snapshot_chunk(&completed, Some(1)).expect_err("budget exhausted");
        assert!(matches!(
            error,
            super::SnapshotError::Paused {
                completed_chunks: 1
            }
        ));
    }
}
