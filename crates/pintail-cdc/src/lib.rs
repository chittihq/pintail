//! Native row-binlog CDC for Pintail.
//!
//! The stream buffers one source transaction, converts FULL before/after
//! images into versioned Pintail rows, and closes it into the open batch.
//! A batch of whole transactions is written to every touched table WAL,
//! synchronized, and only then does one `SQLite` checkpoint advance the
//! source position past all of them. A crash therefore replays at least once
//! with deterministic versions.

// Engine code reports through its result, its counters or the log; a line
// printed to the terminal is a leftover from debugging. The few traces an
// operator asks for by environment variable carry their own allowance.
#![cfg_attr(
    not(test),
    deny(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)
)]
mod added_fill;
mod ddl;
pub use ddl::{TableDefault, table_default_charset};
mod decoder;
mod event;
pub use event::{TRANSACTION_PAYLOAD_EVENT, check_transaction_payload_header};

const ROTATE_EVENT: u8 = 0x04;
const FORMAT_DESCRIPTION_EVENT: u8 = 0x0f;
mod fence;
mod gtid;
mod guard;
pub use guard::{Admission, Source, admit, any_host, same_data, without_host};
mod head;
mod lineage;
pub use lineage::{Doubt, SourceWait};
mod inventory;
use inventory::edit_stored_probe;
pub use inventory::{
    Own, ProbeStart, RetiredTables, TakenProbe, forget_missed_table, live_probe_json,
    store_live_probe,
};
mod narrowing;
mod place;
#[cfg(test)]
mod place_simulation;
mod rowimage;
mod shape;
#[cfg(test)]
mod simulation;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque, hash_map::DefaultHasher},
    fs::File,
    hash::{Hash as _, Hasher as _},
    io::{BufReader, BufWriter, Seek as _, Write as _},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use chrono::Utc;
use futures_util::{FutureExt as _, StreamExt as _};
use mysql_async::{
    BinlogStream, BinlogStreamRequest, Error as MysqlError, Pool, Value as MysqlValue,
    binlog::{
        EventFlags, RowsEventFlags,
        events::{EventData, RowsEventData},
        row::BinlogRow,
    },
    prelude::Queryable as _,
};
use pintail_meta::{
    CascadeKeyRecord, CdcApplyIntent, CopyMark, GenerationMark, LogPlace, MetaStore,
    SOURCE_LACKS_TABLE, SnapshotCheckpointRecord, SourceMark, TableRecord, TableRename,
};
use pintail_probe::{ProbeReport, SourceFlavor, SourceTable, probe as probe_source, probe_shapes};
use pintail_snapshot::{
    SnapshotError, SnapshotOptions, SnapshotPosition, SnapshotTarget, copy_connections,
    run_snapshot,
};
use pintail_store::{StoreError, StoreOptions, TableStore};
use pintail_types::{
    KeyMode, SchemaError, StoredRow, TableNames, Value, in_any_case, same_in_any_case,
};
use serde_json::json;
use thiserror::Error;

use crate::{
    ddl::{AlterKind, DdlAction},
    decoder::{RowAlignment, UnknownColumn, decode_row, image_ordinals, insert_key, physical_key},
    fence::{EventPlace, Fence, Fences},
    gtid::MysqlGtidSet,
    head::Database,
    rowimage::RowPlan,
};

/// One probed table and its existing snapshot store.
pub struct CdcTarget {
    source: SourceTable,
    store: TableStore,
}

impl CdcTarget {
    /// Validates and constructs a CDC target.
    ///
    /// # Errors
    ///
    /// Returns an error when the store schema differs from the probed source.
    pub fn new(source: SourceTable, store: TableStore) -> Result<Self, CdcError> {
        // Compare at the store's catalog generation: live DDL (ALTER,
        // TRUNCATE) advances the durable schema version, and a version-1
        // rebuild would reject every store that ever evolved even though
        // the column layout still matches.
        let expected = source.table_schema_with_version(store.schema().version())?;
        if store.schema() != &expected {
            return Err(CdcError::InvalidConfiguration(format!(
                "store schema for {} does not match the probed source schema",
                source.name
            )));
        }
        Ok(Self { source, store })
    }

    /// Reopens a table using the latest durable stable-column IDs and schema
    /// generation recorded by the DDL tracker.
    ///
    /// # Errors
    ///
    /// Returns an error when metadata, schema history, or table storage cannot
    /// be opened consistently.
    pub fn open_tracked(
        metadata_path: &Path,
        database_id: &str,
        mut source: SourceTable,
        directory: impl AsRef<Path>,
        options: StoreOptions,
    ) -> Result<Self, CdcError> {
        let mut metadata = MetaStore::open(metadata_path)?;
        let history = metadata.schema_history(database_id, &source.name)?;
        let version = history.last().map_or(1, |record| record.version);
        if let Some(record) = history.last() {
            source.columns = serde_json::from_str(&record.columns_json)
                .map_err(|error| CdcError::Ddl(error.to_string()))?;
        }
        let schema = source.table_schema_with_version(version)?;
        let store = TableStore::open(directory, schema.clone(), options)?;
        if store.schema() != &schema {
            return Err(CdcError::InvalidConfiguration(format!(
                "tracked store schema for {} differs from durable schema history",
                source.name
            )));
        }
        store.check_key_order(&key_column_ids(&source))?;
        if history.is_empty() {
            freeze_first_generation(&mut metadata, database_id, &source)?;
        }
        Ok(Self { source, store })
    }

    /// Returns the probed source table.
    #[must_use]
    pub const fn source(&self) -> &SourceTable {
        &self.source
    }

    /// Returns the live table store.
    #[must_use]
    pub const fn store(&self) -> &TableStore {
        &self.store
    }

    /// Consumes the target and returns its table store.
    #[must_use]
    pub fn into_store(self) -> TableStore {
        self.store
    }
}

/// The IDs of a table's key columns, in the key's order.
#[must_use]
pub fn key_column_ids(source: &SourceTable) -> Vec<u32> {
    source
        .key
        .columns
        .iter()
        .filter_map(|name| {
            source
                .columns
                .iter()
                .find(|column| column.name.eq_ignore_ascii_case(name))
                .map(|column| column.id)
        })
        .collect()
}

/// Flushes the tables holding the most unflushed rows until all of them
/// together hold no more than `keep_bytes`. Returns how many were flushed.
///
/// Every open of a table replays its log, and a supervised stream opens
/// every table once a cycle: with rows left in memory across a hundred and
/// fifty tables each cycle began with seconds of replay, a busy one and an
/// idle one alike, until the memtables happened to fill. Flushed down to a
/// small remainder when a cycle ends, the next one opens in milliseconds.
///
/// Tables that change now and then come to fill the limit between them, and
/// one written all the time is then flushed every few cycles for the little
/// it gained since: files of a few kilobytes, which merges for fewer files
/// take up. Flushing further down than the limit makes those files larger
/// and is worse for the stream: the other tables are then flushed more often
/// and all in one cycle, a hundred and more at a time, and the stream waits.
///
/// A table whose log alone is past `keep_bytes` is flushed too, however few
/// rows it holds: one that writes the same rows over and over keeps them
/// once in memory and every version of them in its log.
///
/// # Errors
///
/// Returns the table and the reason when a flush fails.
pub fn settle_memtables(targets: &mut [CdcTarget], keep_bytes: usize) -> Result<usize, CdcError> {
    let mut held = targets
        .iter()
        .enumerate()
        .map(|(index, target)| (target.store.unflushed_bytes(), index))
        .filter(|(bytes, _)| *bytes > 0)
        .collect::<Vec<_>>();
    held.sort_unstable();
    let mut total = held.iter().map(|(bytes, _)| *bytes).sum::<usize>();
    let mut flushed = 0;
    while let Some((bytes, index)) = held.pop() {
        let target = &mut targets[index];
        let in_table = |error: StoreError| CdcError::from(error).for_table(&target.source.name);
        if total <= keep_bytes {
            let log = target.store.log_bytes().map_err(in_table)?;
            if log <= u64::try_from(keep_bytes).unwrap_or(u64::MAX) {
                continue;
            }
        }
        target.store.flush().map_err(in_table)?;
        total -= bytes;
        flushed += 1;
    }
    Ok(flushed)
}

/// Runtime controls for one CDC stream.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CdcOptions {
    /// Replica server ID. Zero derives a non-zero process-local ID from the
    /// database identifier.
    pub server_id: u32,
    /// Follow new events indefinitely. When false, request the current finite
    /// binlog range and return at EOF.
    pub blocking: bool,
    /// Optional deterministic commit budget for supervisors and tests.
    pub max_commits: Option<usize>,
    /// How long a finite catch-up may run before it returns at the next
    /// commit. A source written faster than the stream applies never reaches
    /// the end of its binlog, so without this one catch-up runs for as long
    /// as the backlog lasts and whatever waits on its return waits with it.
    pub max_duration: Option<Duration>,
    /// Ends the catch-up at the next commit when someone outside asks.
    pub stop: Option<CycleStop>,
    /// Keeps a finite catch-up on the stream once it has read everything
    /// the source holds: the source is asked to hold the stream open, each
    /// transaction is applied as it arrives, and the catch-up returns this
    /// long after it started, at the first moment the stream is quiet and
    /// between transactions - or as soon as `stop` is raised at such a
    /// moment. `None` returns at the end of the source's log. Ignored when
    /// `blocking` is set.
    pub follow: Option<Duration>,
    /// The longest the catch-up waits on its source for one thing it cannot
    /// go on without: the next event of a transaction it has begun to read,
    /// the next event of a finite stream, the events a followed stream is
    /// still owed when its window closes, or the answer to a query it puts
    /// to the source while it reads. A wait that runs out ends the catch-up
    /// with the reason logged, and the next one starts again from the
    /// checkpoint. A blocking stream waiting between transactions is not
    /// bounded: a quiet source sends nothing for as long as it is quiet.
    pub stream_stall: Duration,
    /// Maximum in-memory bytes retained before an uncommitted transaction
    /// spills to an anonymous temporary file.
    pub max_transaction_bytes: usize,
    /// Consecutive connection failures tolerated before surfacing an error.
    pub max_reconnect_attempts: usize,
    /// First reconnect delay. Subsequent failures use bounded exponential
    /// backoff.
    pub reconnect_initial_delay: Duration,
    /// Automatically rebuild all targets once when the source checkpoint has
    /// fallen outside binlog retention.
    pub auto_resnapshot: bool,
    /// Snapshot controls used by automatic purge recovery.
    pub resnapshot_options: SnapshotOptions,
    /// Auto-snapshot newly created source tables.
    pub auto_include_new_tables: bool,
    /// Optional case-insensitive allowlist for newly created tables. Empty
    /// means all tables not explicitly excluded.
    pub new_table_includes: BTreeSet<String>,
    /// Case-insensitive denylist for newly created tables.
    pub new_table_excludes: BTreeSet<String>,
    /// Parent directory for auto-included table stores. When absent, the
    /// first existing target's parent directory is used.
    pub new_table_root: Option<PathBuf>,
}

impl Default for CdcOptions {
    fn default() -> Self {
        Self {
            server_id: 0,
            blocking: true,
            max_commits: None,
            max_duration: None,
            stop: None,
            follow: None,
            stream_stall: Duration::from_secs(30),
            max_transaction_bytes: 256 * 1024 * 1024,
            max_reconnect_attempts: 8,
            reconnect_initial_delay: Duration::from_millis(100),
            auto_resnapshot: true,
            resnapshot_options: SnapshotOptions::default(),
            auto_include_new_tables: true,
            new_table_includes: BTreeSet::new(),
            new_table_excludes: BTreeSet::new(),
            new_table_root: None,
        }
    }
}

/// A request from outside the stream to end a catch-up early.
///
/// The stream looks at it after each commit, so the position it returns is
/// always the end of a whole source transaction. A stream waiting on a quiet
/// source is woken by it rather than left to find out on its own.
#[derive(Clone, Debug, Default)]
pub struct CycleStop {
    requested: Arc<AtomicBool>,
    wake: Arc<tokio::sync::Notify>,
}

impl CycleStop {
    /// A signal nobody has raised yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Asks the stream holding this signal to return at its next commit.
    pub fn request(&self) {
        self.requested.store(true, Ordering::Release);
        self.wake.notify_waiters();
    }

    /// Whether a stop has been asked for.
    #[must_use]
    pub fn requested(&self) -> bool {
        self.requested.load(Ordering::Acquire)
    }

    /// Returns once a stop has been asked for, however long ago.
    pub async fn raised(&self) {
        loop {
            // Registered before the flag is read, so a request landing
            // between the two is not missed.
            let woken = self.wake.notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            if self.requested() {
                return;
            }
            woken.await;
        }
    }
}

impl PartialEq for CycleStop {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.requested, &other.requested)
    }
}

impl Eq for CycleStop {}

/// Durable position after one committed source transaction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CdcCheckpoint {
    /// `gtid` or `filepos`.
    pub kind: String,
    /// Executed `MySQL` GTID set when GTID mode is active.
    pub gtid_set: Option<String>,
    /// Current binlog file.
    pub binlog_file: String,
    /// Next event position.
    pub binlog_pos: u64,
}

/// Progress emitted only after WAL synchronization and checkpoint commit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CdcProgress {
    /// Source transactions durably committed by this runner.
    pub commits: usize,
    /// Row mutations accepted by table stores.
    pub mutations: usize,
    /// Current durable source position.
    pub checkpoint: CdcCheckpoint,
}

/// Finite CDC catch-up result.
pub struct CdcResult {
    /// Transactions durably committed by this invocation.
    pub commits: usize,
    /// Row mutations accepted by this invocation.
    pub mutations: usize,
    /// Last durable position, including an unchanged initial position.
    pub checkpoint: CdcCheckpoint,
    /// How far the stream got against its source.
    pub stream: StreamOutcome,
    /// Every table was copied anew: the source no longer had the position.
    pub recopied: bool,
    /// A rename, a DROP or a CREATE gave a name to another table, or to none:
    /// what was planned by name before this invocation does not hold.
    pub names_changed: bool,
    /// The names, in lower case, that a statement gave to a table or took from
    /// one, mirrored or not: what was known of the table that had such a name
    /// before does not hold for the one that has it now.
    pub names_given: BTreeSet<String>,
    /// Populated stores in deterministic source-name order.
    pub targets: Vec<CdcTarget>,
}

/// Where a catch-up stood against the end of its source's log when it
/// returned. Only the applied position compared with the end the source
/// itself reported says so; how long the catch-up took does not.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Watermark {
    /// The source was not asked or did not answer, or the replica holds
    /// transactions it does not: after a failover to a server that had not
    /// received them, neither side's log says what the replica should hold.
    #[default]
    Unknown,
    /// The source held more than was applied.
    Behind {
        /// How many transactions more, when both sides number them.
        transactions: Option<u64>,
    },
    /// Everything the source held when it was asked had been applied.
    Reached,
}

/// What a catch-up learned about its source.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StreamOutcome {
    /// The applied position against the end of the source's log. Only a
    /// followed catch-up asks the source for it.
    pub watermark: Watermark,
    /// When the source answered with an open stream, after its last failure
    /// if this catch-up saw one.
    pub answered_at: Option<Instant>,
    /// When a [`Watermark::Reached`] was reached: the last write that got
    /// the replica there, or the stream's opening when there was none.
    pub reached_at: Option<Instant>,
    /// The oldest a change was, by its own event timestamp and the source's
    /// clock, when it became durable here. Event timestamps are whole
    /// seconds, so this reads up to a second high. `None` when no
    /// transaction was applied or the source's clock is not known.
    pub lag: Option<Duration>,
    /// Nothing was read: the source lacks transactions that are applied
    /// here. [`SourceWait::of`] says more.
    pub waits_for_source: bool,
}

/// CDC failure.
#[derive(Debug, Error)]
pub enum CdcError {
    /// Invalid runner, target, or source configuration.
    #[error("invalid CDC configuration: {0}")]
    InvalidConfiguration(String),
    /// Durable checkpoint metadata is missing or malformed.
    #[error("invalid CDC checkpoint: {0}")]
    InvalidCheckpoint(String),
    /// `MySQL` protocol or server failure.
    #[error("MySQL CDC failed: {0}")]
    Mysql(#[from] MysqlError),
    /// One server answers the queries and another sends the binary log.
    #[error(
        "the source is two servers: the one with server_id {answers} answers queries, and the \
         one with server_id {sends} sends the binary log. A proxy that parts them stands \
         between, and what the second sends cannot be checked by asking the first, so nothing \
         of it was applied. Connect to one server, or let the proxy lead both to the same one"
    )]
    SplitSource {
        /// The `server_id` of the server that was asked.
        answers: u32,
        /// The `server_id` of the server that sends the log.
        sends: u32,
    },
    /// A purged source position requires a fresh snapshot.
    #[error("CDC position requires resnapshot: {reason}")]
    NeedsResync {
        /// Server explanation, normally error 1236.
        reason: String,
    },
    /// Another server answers than the one an operator confirmed.
    #[error(
        "server {confirmed} was confirmed as the source, and server {answers} answers now: \
         nothing was changed"
    )]
    NotConfirmed {
        /// What the confirmed one calls itself.
        confirmed: String,
        /// What the one that answers does.
        answers: String,
    },
    /// `SQLite` control-plane failure.
    #[error("CDC metadata failed: {0}")]
    Metadata(#[from] anyhow::Error),
    /// Pintail WAL or table-store failure.
    #[error("CDC storage failed: {0}")]
    Store(#[from] StoreError),
    /// Automatic full-snapshot recovery failed.
    #[error("CDC resnapshot failed: {0}")]
    Snapshot(#[from] SnapshotError),
    /// A post-DDL source reprobe failed.
    #[error("CDC source reprobe failed: {0}")]
    Probe(#[from] pintail_probe::ProbeError),
    /// Probed schema or physical key failure.
    #[error("CDC schema failed: {0}")]
    Schema(#[from] SchemaError),
    /// A row event could not be decoded.
    #[error("CDC decode failed: {0}")]
    Decode(String),
    /// A source DDL statement could not be classified or applied safely.
    #[error("CDC schema tracking failed: {0}")]
    Ddl(String),
    /// An oversized transaction could not be written to or read from its
    /// anonymous spill file.
    #[error("CDC transaction spill failed: {0}")]
    TransactionSpill(String),
    /// A failure confined to one table's own storage or copy: the stream
    /// itself is sound, and the supervisor quarantines that table instead
    /// of failing every table the database mirrors.
    #[error("{source} (table {table})")]
    Table {
        /// The source table whose storage or copy failed.
        table: String,
        /// What failed.
        source: Box<CdcError>,
    },
}

impl CdcError {
    /// Scopes this error to `table`.
    #[must_use]
    pub fn for_table(self, table: &str) -> Self {
        match self {
            scoped @ Self::Table { .. } => scoped,
            other => Self::Table {
                table: table.to_owned(),
                source: Box::new(other),
            },
        }
    }

    /// Whether this failure is the source being unreachable - stopped,
    /// restarting, refusing or dropping connections - rather than anything
    /// about the stream or the data. The stream resumes from its durable
    /// checkpoint once the source is back, so such a failure is retried, and
    /// reported as an interruption rather than a fault.
    #[must_use]
    pub fn source_unavailable(&self) -> bool {
        match self {
            Self::Mysql(error) => pintail_probe::source_unavailable(error),
            Self::Probe(error) => error.source_unavailable(),
            Self::Snapshot(error) => error.source_unavailable(),
            Self::Table { source, .. } => source.source_unavailable(),
            _ => false,
        }
    }

    /// The one table this failure is confined to, when it is.
    #[must_use]
    pub fn failing_table(&self) -> Option<&str> {
        match self {
            Self::Table { table, .. } => Some(table),
            _ => None,
        }
    }
}

type ProgressListener = Arc<dyn Fn(CdcProgress) + Send + Sync>;

/// Runs CDC without a progress callback.
///
/// Set [`CdcOptions::blocking`] to false for a finite catch-up.
///
/// # Errors
///
/// Returns a source, decode, storage, or metadata error. Error 1236 is
/// classified as [`CdcError::NeedsResync`] and durably marks the database.
pub async fn run_cdc(
    pool: &Pool,
    metadata_path: &Path,
    database_id: &str,
    report: &ProbeReport,
    targets: Vec<CdcTarget>,
    options: CdcOptions,
) -> Result<CdcResult, CdcError> {
    run_cdc_inner(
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

/// Runs CDC and emits only durable transaction progress.
///
/// # Errors
///
/// Returns the same failures as [`run_cdc`].
pub async fn run_cdc_with_progress<F>(
    pool: &Pool,
    metadata_path: &Path,
    database_id: &str,
    report: &ProbeReport,
    targets: Vec<CdcTarget>,
    options: CdcOptions,
    progress: F,
) -> Result<CdcResult, CdcError>
where
    F: Fn(CdcProgress) + Send + Sync + 'static,
{
    run_cdc_inner(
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
async fn run_cdc_inner(
    pool: &Pool,
    metadata_path: &Path,
    database_id: &str,
    report: &ProbeReport,
    mut targets: Vec<CdcTarget>,
    options: CdcOptions,
    progress: ProgressListener,
) -> Result<CdcResult, CdcError> {
    validate_configuration(report, &targets, &options)?;
    // An operator action waiting for this stream must not also wait for the
    // merges its tables have running when they close.
    if let Some(stop) = &options.stop {
        for target in &mut targets {
            target.store.yield_merges_to(Arc::clone(&stop.requested));
        }
    }
    targets.sort_by(|left, right| left.source.name.cmp(&right.source.name));
    let mut target_indexes = targets
        .iter()
        .enumerate()
        .map(|(index, target)| (in_any_case(&target.source.name), index))
        .collect::<BTreeMap<_, _>>();
    let mut metadata = MetaStore::open(metadata_path)?;
    // Tables auto-included mid-stream are snapshotted at a position AHEAD
    // of the stream; row events at or before that position are already in
    // the snapshot and must not replay (append-row-id tables would
    // duplicate — keyed tables merely upsert, but the fence is exact for
    // both). Read at the head of the loop below, with the checkpoint they
    // are measured against.
    let mut snapshot_fences: Fences;
    // And how far the source had got when each of those copies read its
    // table by name.
    let mut read_to: Fences;
    // Tables whose drift heal already failed once. A source that keeps
    // disagreeing must not be re-probed per row: one attempt, then the
    // decoder's quarantine path owns it.
    let mut drift_heals: BTreeSet<(usize, usize)> = BTreeSet::new();
    // A paused table is blocked the same way a quarantined one is: its row
    // events are passed over, the position still advances, and nothing is
    // queued for it. The events it misses are gone for good, which is why
    // resuming it goes through a resync rather than a replay.
    let by_probe = Database::new(&report.database, report.names());
    let mut paused_targets = metadata
        .paused_tables(database_id)?
        .iter()
        .filter_map(|name| open_index(&target_indexes, &targets, by_probe, name))
        .collect::<BTreeSet<_>>();
    // Paused targets whose skipped changes this run has already recorded.
    let mut paused_skipped = BTreeSet::new();
    let mut blocked_targets = metadata
        .tables_needing_resync(database_id)?
        .iter()
        .filter_map(|name| open_index(&target_indexes, &targets, by_probe, name))
        .chain(paused_targets.iter().copied())
        .collect::<BTreeSet<_>>();
    // Another release that ran the stream since moved the checkpoint and
    // not the marks; what they recorded may no longer hold.
    if metadata.drop_unfollowed_generation_marks(database_id)? {
        pintail_log::log_info!(
            "cdc schema marks dropped db={database_id}: the stream moved without them"
        );
    }
    let mut defaults_marked = false;
    let checkpoint = metadata
        .snapshot_checkpoint(database_id)?
        .ok_or_else(|| CdcError::InvalidCheckpoint("snapshot position is absent".to_owned()))?;
    let mut position = StreamPosition::from_checkpoint(checkpoint, report.server.flavor)?;
    // The resumed position is the single most useful line in a replication
    // log: a mirror that looks stalled is usually one that resumed from an
    // older checkpoint than the operator assumed. It earns that only when
    // something about it CHANGED, though - a supervised pass is not
    // blocking, so one runs every few seconds and an unconditional line here
    // prints hundreds of times an hour per database and buries the log it
    // was meant to clarify. The position itself advances on every pass by
    // definition and is left out of the comparison for that reason.
    let summary = format!(
        "targets={} blocked={} paused={} file={} gtid={}",
        targets.len(),
        blocked_targets.len(),
        paused_targets.len(),
        position.file,
        // Presence only. A GTID set names every transaction the replica has
        // seen and grows without bound on a busy source, so printing it would
        // swamp the log it is meant to clarify.
        position.gtid_set.as_ref().map_or("none", |_| "present")
    );
    if start_summary_changed(database_id, &summary) {
        pintail_log::log_info!("cdc start db={database_id} {summary} pos={}", position.pos);
    } else {
        pintail_log::log_debug!("cdc start db={database_id} {summary} pos={}", position.pos);
    }
    let server_id = if options.server_id == 0 {
        generated_server_id(database_id)
    } else {
        options.server_id
    };
    let mut pending = PendingTransaction::default();
    let mut batch = ApplyBatch::default();
    // What each table's row images mean, resolved once per table map and
    // schema instead of once per row.
    let mut row_plans: HashMap<usize, RowPlan> = HashMap::new();
    let mut key_image = Vec::new();
    let mut durable;
    let mut phases = PhaseTimes::default();
    // A commit budget makes every transaction its own batch and returns on
    // the one that spends it, which leaves nothing to read ahead of.
    let read_ahead = options.max_commits.is_none();
    let read_ahead_rows = read_ahead_rows();
    // The control-plane connection a batch stored off the stream writes
    // through; opened for the first such batch.
    let mut away_metadata: Option<MetaStore> = None;
    let mut commits = 0_usize;
    let cycle_started = Instant::now();
    // A followed catch-up reads a stream the source holds open, and ends on
    // its own clock instead of at the end of the log.
    let follow_until = options
        .follow
        .filter(|_| !options.blocking)
        .map(|window| cycle_started + window);
    // Whether this cycle has looked for a failure an earlier one recorded,
    // and the source position at which that failure is lifted.
    let mut failure_checked = false;
    let mut lift_failure_at: Option<SourceLogEnd> = None;
    // Where the source's log ended when a followed window closed with the
    // stream still behind it: the catch-up reads on to there.
    let mut follow_drain: Option<SourceLogEnd> = None;
    let mut observed = StreamObservation::default();
    let mut mutations = 0_usize;
    let mut events_read = 0_usize;
    let mut reconnect_attempts = 0_usize;
    // When the stream first lost its source, while it is reconnecting: the
    // reopened stream reports how long that took.
    // The server the open stream reads; none until it is asked.
    let mut stream_server: Option<String>;
    let mut stream_server_id: Option<u32>;
    let mut stream_called: Option<String>;
    // Where the mirror stood before the stream has opened its first file.
    let mut stood;
    let mut server_names;
    let mut reconnecting_since: Option<std::time::Instant> = None;
    // A catch-up that ends with the log reads a file once more for a gap.
    let mut reads_again = false;
    let mut resnapshot_attempted = false;
    let mut handed_over = ChangedNames::default();
    let resnapshot_context = AutoResnapshotContext {
        metadata_path,
        database_id,
        report,
        enabled: options.auto_resnapshot,
        snapshot_options: &options.resnapshot_options,
    };
    // Nothing is read from a server that lacks what is stored here, or that
    // is another one. The next cycle asks again; one that has no next does so
    // itself.
    macro_rules! stand_still {
        () => {{
            if options.blocking {
                tokio::select! {
                    () = tokio::time::sleep(LOOK_AGAIN) => {
                        pending = PendingTransaction::default();
                        continue;
                    }
                    () = stop_raised(options.stop.as_ref()) => {}
                }
            }
            observed.answered_at.get_or_insert_with(Instant::now);
            settle_paused_skips(&metadata, database_id, &targets, &paused_skipped)?;
            let mut outcome = observed.outcome(&position, position.pos);
            outcome.watermark = Watermark::Unknown;
            outcome.waits_for_source = true;
            return finish_result(
                commits,
                mutations,
                &position,
                outcome,
                targets,
                options.stop.as_ref(),
                false,
                &blocked_targets,
                (resnapshot_attempted, handed_over),
            );
        }};
    }
    // The position a copy of everything goes on from, where the source may be
    // copied from again.
    // The server whose log was asked for. What follows from its answer is
    // done with that one, whichever else answers at its address.
    let mut asked: Option<Source>;
    macro_rules! recover {
        ($error:expr) => {
            match Box::pin(resnapshot_context.recover(
                (
                    asked.take().as_ref().map_or(pool, Source::pool),
                    $error,
                    &position,
                ),
                &mut targets,
                &mut target_indexes,
                &mut blocked_targets,
                &paused_targets,
                (&mut resnapshot_attempted, &mut reads_again),
            ))
            .await?
            {
                Some(position) => position,
                None => stand_still!(),
            }
        };
    }
    loop {
        asked = None;
        // Every path back here - start, reconnect, recopy - rebuilt the
        // position from its checkpoint, which does not carry the floor.
        let stored_at_resume = stored_version_floor(target_indexes.values().map(|i| &targets[*i]));
        position.floor = position.floor.max(resume_floor(
            &metadata,
            database_id,
            &position,
            stored_at_resume,
        )?);
        // Nor does it carry the slots earlier transactions ran on into. An
        // empty batch means the position is the durable one, and so is the
        // count stored beside it.
        if batch.is_empty() {
            position.carry = metadata.cdc_version_carry(database_id)?;
            position.without_effect = lineage::without_effect(&metadata, database_id)?;
        }
        // A table that waits for its copy may hold rows of an earlier life.
        blocked_targets.extend(
            metadata
                .tables_needing_resync(database_id)?
                .iter()
                .filter_map(|name| open_index(&target_indexes, &targets, by_probe, name)),
        );
        let recorded = metadata.source_mark(SourceMark::VersionFloor, database_id)?;
        let stored = stored_version_floor(
            target_indexes
                .values()
                .filter(|index| !blocked_targets.contains(index))
                .map(|index| &targets[*index]),
        );
        if let Some(reason) = rows_past_the_position(&position, stored, recorded.as_deref()) {
            position = recover!(CdcError::NeedsResync { reason });
            continue;
        }
        [snapshot_fences, read_to] = {
            let marks =
                |mark| fence::load(&metadata, mark, database_id, &target_indexes, &position);
            [marks(CopyMark::Holds)?, marks(CopyMark::ReadTo)?]
        };
        drop_defaults_behind_copies(&metadata, database_id, &targets, &snapshot_fences)?;
        // A full copy above may have left tables behind, flagged.
        blocked_targets.extend(
            metadata
                .tables_needing_resync(database_id)?
                .iter()
                .filter_map(|name| open_index(&target_indexes, &targets, by_probe, name)),
        );
        durable = DurablePoint {
            file: position.file.clone(),
            pos: position.pos,
            floor: position.floor,
            carry: position.carry,
            stored_at_resume,
            place: metadata.log_place(database_id)?,
        };
        // Writes out the closed transactions waiting in the batch: one WAL
        // record and one sync per touched table, one checkpoint for all of
        // them. Every place that needs the stores and the checkpoint to
        // agree with the stream - a schema change, a return, a reconnect -
        // calls it first.
        // What follows a stored batch, wherever it was stored.
        macro_rules! account {
            ($flushed:expr) => {
                let flushed: FlushedBatch = $flushed;
                commits += flushed.transactions;
                mutations += flushed.mutations;
                observed.applied(flushed.oldest_event);
                for (mark, marks) in [
                    (CopyMark::Holds, &mut snapshot_fences),
                    (CopyMark::ReadTo, &mut read_to),
                ] {
                    fence::lift_passed(
                        &metadata,
                        mark,
                        database_id,
                        marks,
                        &flushed.checkpoint,
                        |index| &targets[index].source.name,
                    )?;
                }
                progress(CdcProgress {
                    commits,
                    mutations,
                    checkpoint: flushed.checkpoint,
                });
            };
        }
        macro_rules! flush {
            () => {
                if !batch.is_empty() {
                    let flushed = flush_batch(
                        &mut targets,
                        &mut metadata,
                        database_id,
                        &position,
                        &mut batch,
                        &mut durable,
                        &mut phases,
                    )?;
                    account!(flushed);
                }
            };
        }
        // The same, and lets the place follow a log that went on to its next
        // file without a transaction, or is another server's. Left behind, it
        // would be in a file that is purged one day, or that was never read.
        macro_rules! come_to_rest {
            () => {
                flush!();
                follow_the_log(&mut metadata, database_id, &position, &mut durable)?;
            };
        }
        // Closes the open transaction into the batch. One that spilled is
        // staged in the stores a piece at a time, and the transactions
        // before it have to be stored first: see `seal_transaction`.
        macro_rules! seal {
            () => {
                if pending.spill.is_some() {
                    flush!();
                }
                seal_transaction(
                    &mut position,
                    &mut pending,
                    &mut batch,
                    &mut targets,
                    STAGE_BYTES,
                )?;
            };
        }
        // What a table's copy holds is measured against the source's log,
        // once that is known to be this mirror's.
        let end_at_open;
        let (first_event, mut until);
        // Where a statement of the log is looked up: at the server that sent it.
        let source;
        macro_rules! settle_fences {
            () => {
                if !std::mem::replace(&mut defaults_marked, true) {
                    let log = log_base_name(&position.file);
                    let marked = mark_table_defaults(
                        source.pool(),
                        &metadata,
                        database_id,
                        report,
                        &targets,
                        &blocked_targets,
                        stream_server.as_deref().map(|server| (server, log)),
                    );
                    // The marks can wait for another cycle; the stream is open.
                    if let Ok(marked) = tokio::time::timeout(ANSWERS_WITHIN, marked).await {
                        marked?;
                    }
                }
                if !(snapshot_fences.is_empty() && read_to.is_empty()) {
                    for (mark, marks) in [
                        (CopyMark::Holds, &mut snapshot_fences),
                        (CopyMark::ReadTo, &mut read_to),
                    ] {
                        recopy_where_the_fence_is_lost(
                            &metadata,
                            database_id,
                            &targets,
                            mark,
                            marks,
                            &mut blocked_targets,
                            |fence| fence.lost(position.kind, end_at_open.as_ref()),
                        )?;
                    }
                }
            };
        }
        // A source that accepts the connection and then answers nothing would
        // hold the open for good; past the stall bound it is a connection
        // failure like any other.
        let opens = tokio::time::Instant::now();
        let opened = tokio::time::timeout_at(
            opens + options.stream_stall,
            Box::pin(open_stream(
                (pool, &mut asked),
                &metadata,
                (database_id, &report.database),
                &position,
                server_id,
                options.blocking || follow_until.is_some(),
                (
                    !(snapshot_fences.is_empty() && read_to.is_empty()),
                    Opens {
                        looks_until: opens + PROVES_WITHIN.min(options.stream_stall / 2),
                        closes_within: options.stream_stall / 20,
                    },
                ),
            )),
        )
        .await
        .unwrap_or_else(|_| {
            STREAMS_STALLED.fetch_add(1, Ordering::Relaxed);
            Err(CdcError::Mysql(
                std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!(
                        "the source did not open the stream within {}ms",
                        options.stream_stall.as_millis()
                    ),
                )
                .into(),
            ))
        });
        let mut stream = match opened {
            Ok(None) => stand_still!(),
            Ok(Some((begun, server, end, from))) => {
                let stream = begun.stream;
                first_event = begun.first;
                until = begun.until;
                stood = durable.place.clone().map(Box::new);
                source = from;
                end_at_open = end;
                position.sent_by.clone_from(&server.name);
                position.ahead = begun.ahead;
                let look = match &begun.unproven {
                    Some(_) if begun.stays => Look::Failed,
                    Some(_) => Look::Late,
                    None if begun.looked => Look::Made,
                    None => Look::Unneeded,
                };
                note_the_look(database_id, look, begun.unproven.as_ref());
                let stays = begun.unproven.is_some() && begun.stays;
                position.unproven = position.gtid_set.clone().filter(|_| stays);
                if begun.unproven.is_some() && !begun.stays {
                    durable.place = None;
                }
                position.files.clear();
                stream_server = server.name;
                stream_server_id = server.id;
                stream_called = server.called;
                server_names = server.names;
                if observed.answered_at.is_none() || reconnecting_since.is_some() {
                    observed.answered_at = Some(Instant::now());
                }
                if let Some(since) = reconnecting_since.take() {
                    pintail_log::Report::recovered("cdc.reconnect", since.elapsed())
                        .hashed("database", database_id)
                        .field("attempts", reconnect_attempts)
                        .emit(&format!(
                            "cdc reconnect db={database_id} recovered after {}ms",
                            since.elapsed().as_millis()
                        ));
                }
                stream
            }
            Err(error @ CdcError::NeedsResync { .. }) => {
                position = recover!(error);
                pending = PendingTransaction::default();
                reconnect_attempts = 0;
                continue;
            }
            Err(CdcError::Mysql(error)) => {
                reconnecting_since.get_or_insert_with(std::time::Instant::now);
                let reconnect = reconnect_from_checkpoint(
                    &metadata,
                    database_id,
                    report.server.flavor,
                    &options,
                    &mut reconnect_attempts,
                    error,
                )
                .await;
                position = match reconnect {
                    Ok(position) => position,
                    Err(error @ CdcError::NeedsResync { .. }) => {
                        reconnect_attempts = 0;
                        recover!(error)
                    }
                    Err(error) => return Err(error),
                };
                pending = PendingTransaction::default();
                continue;
            }
            Err(error) => return Err(error),
        };
        let mirrored = Database::new(&report.database, server_names);
        let mut stream_error = None;
        let mut other_log = None;
        let mut log_known = false;
        // MariaDB writes end_log_pos 0 on every event inside a transaction -
        // table maps and row events included - so those events take the last
        // real position read, which is the transaction's own GTID event. The
        // raw zero made every transaction's row versions identical: rows of a
        // keyless table, keyed by version, overwrote one another, and a row
        // event compared against a snapshot fence always fell below it.
        let mut logged_position = position.pos;
        // What the stream handed over while a batch was being stored and
        // the read-ahead left for the loop below to act on.
        let mut held_back = first_event;
        // Ends the catch-up where it stands: the stream is between
        // transactions and everything closed has been stored.
        macro_rules! end_catch_up {
            () => {
                close_stream(stream, database_id, options.stream_stall).await?;
                close_source(source, options.stream_stall).await;
                // An operator who asked for the slot is not made to wait for
                // an answer from the source.
                if follow_until.is_some()
                    && !options.stop.as_ref().is_some_and(CycleStop::requested)
                {
                    observed.end =
                        source_log_end(pool, database_id, options.stream_stall, &position).await;
                }
                pintail_log::log_debug!(
                    "cdc cycle done db={database_id} events={events_read} commits={commits} \
                     mutations={mutations} pos={}:{} {phases}",
                    position.file,
                    position.pos
                );
                settle_paused_skips(&metadata, database_id, &targets, &paused_skipped)?;
                return finish_result(
                    commits,
                    mutations,
                    &position,
                    observed.outcome(&position, logged_position.max(position.pos)),
                    targets,
                    options.stop.as_ref(),
                    // Cut short by its budget or a stop: the source may
                    // hold more.
                    false,
                    &blocked_targets,
                    (resnapshot_attempted, handed_over),
                );
            };
        }
        // Stores the batch where nothing needs the stores at once. A large
        // batch is written on another thread while this one goes on reading
        // the stream: it decodes the row events that follow and closes
        // their transactions into the next batch, so decoding and storing
        // overlap instead of taking turns. Only what touches neither the
        // stores nor the control plane is read that way - the rows of a
        // table being streamed normally, and the events around them. The
        // first event that needs more is held back until the batch is
        // stored, and the loop then handles it as it always has. The order
        // of everything durable is unchanged: one batch is stored and
        // checkpointed at a time, and the next is not started before it.
        macro_rules! store {
            () => {
                if read_ahead && batch.mutations >= read_ahead_rows && batch.staged.is_empty() {
                    let mut writer = match away_metadata.take() {
                        Some(writer) => writer,
                        None => MetaStore::open(metadata_path)?,
                    };
                    let sources = targets
                        .iter()
                        .map(|target| target.source.clone())
                        .collect::<Vec<_>>();
                    let mut storing = std::mem::take(&mut batch);
                    batch.cascade_watchers.clone_from(&storing.cascade_watchers);
                    let stored_position = position.clone();
                    let mut away = std::mem::take(&mut targets);
                    let mut point = std::mem::take(&mut durable);
                    let owner = database_id.to_owned();
                    let store_task = tokio::task::spawn_blocking(move || {
                        let mut spent = PhaseTimes::default();
                        let outcome = flush_batch(
                            &mut away,
                            &mut writer,
                            &owner,
                            &stored_position,
                            &mut storing,
                            &mut point,
                            &mut spent,
                        );
                        (away, writer, point, spent, outcome)
                    });
                    tokio::pin!(store_task);
                    let mut yielding = false;
                    let landed = loop {
                        if !held_back.is_empty()
                            || yielding
                            || batch.bytes >= BATCH_BYTES
                            || batch.transactions >= BATCH_TRANSACTIONS
                        {
                            break (&mut store_task).await;
                        }
                        let next = tokio::select! {
                            biased;
                            landed = &mut store_task => break landed,
                            next = stream.next() => next,
                        };
                        let closed_ahead = batch.transactions;
                        let consumed = 'ahead: {
                            let Some(Ok(event)) = &next else {
                                break 'ahead false;
                            };
                            let event_type = event.header().event_type_raw();
                            let logged = u64::from(event.header().log_pos());
                            let event_position = if logged > 0 { logged } else { logged_position };
                            if logged > 0 {
                                position.event_time = event.header().timestamp();
                            }
                            if let Some(data) = self::event::decode_event(event)? {
                                if opens_transaction(&data) {
                                    position.open = true;
                                }
                                match data {
                                    EventData::GtidEvent(gtid) => {
                                        position.pending_gtid = Some(GtidIdentity {
                                            sid: gtid.sid(),
                                            tag: gtid.tag().map(ToString::to_string),
                                            sequence: gtid.gno(),
                                        });
                                        pending.ordinal = 0;
                                        pending.read = 0;
                                        position.touched = false;
                                    }
                                    EventData::RowsEvent(rows_event) => {
                                        let Some(table_map) = stream.get_tme(rows_event.table_id())
                                        else {
                                            break 'ahead false;
                                        };
                                        let of_the_mirror = mirrored.is(&table_map.database_name());
                                        position.touched |= of_the_mirror;
                                        let target_index = of_the_mirror
                                            .then(|| {
                                                target_indexes
                                                    .get(&in_any_case(&table_map.table_name()))
                                                    .copied()
                                                    .filter(|&index| {
                                                        mirrored.same(
                                                            &sources[index].name,
                                                            &table_map.table_name(),
                                                        )
                                                    })
                                            })
                                            .flatten();
                                        if let Some(target_index) = target_index {
                                            let source = &sources[target_index];
                                            if blocked_targets.contains(&target_index)
                                                || paused_targets.contains(&target_index)
                                                || snapshot_fences.contains_key(&target_index)
                                                || source.engine.as_deref().is_some_and(|engine| {
                                                    !engine.eq_ignore_ascii_case("InnoDB")
                                                })
                                            {
                                                break 'ahead false;
                                            }
                                            let Ok(alignment) = RowAlignment::resolve(
                                                source,
                                                table_map,
                                                UnknownColumn::Reject,
                                            ) else {
                                                break 'ahead false;
                                            };
                                            let read_before = pending.read;
                                            let decoding = Instant::now();
                                            let context = RowsEventContext {
                                                rows_event: &rows_event,
                                                table_map,
                                                source,
                                                alignment: &alignment,
                                                target_index,
                                                position: &position,
                                                event_position,
                                                event_type,
                                                database_id,
                                                metadata: &metadata,
                                                maximum_bytes: options.max_transaction_bytes,
                                            };
                                            let failed = match planned_rows(
                                                &mut row_plans,
                                                &rows_event,
                                                table_map,
                                                source,
                                                &alignment,
                                                target_index,
                                            ) {
                                                Some(plan) => read_rows_event(
                                                    &context,
                                                    plan,
                                                    &mut pending,
                                                    &mut key_image,
                                                )?,
                                                None => decode_rows_event(&context, &mut pending)?,
                                            };
                                            phases.decode += decoding.elapsed();
                                            if failed {
                                                blocked_targets.insert(target_index);
                                                pending.read = read_before
                                                    + mutations_read(&rows_event, table_map);
                                            }
                                            position.pos = event_position;
                                        } else if of_the_mirror {
                                            pass_over(
                                                &mut position,
                                                &mut pending,
                                                mutations_read(&rows_event, table_map),
                                            );
                                        }
                                    }
                                    EventData::XidEvent(_) => {
                                        if pending.spill.is_some() {
                                            break 'ahead false;
                                        }
                                        position.pos = event_position;
                                        seal_transaction(
                                            &mut position,
                                            &mut pending,
                                            &mut batch,
                                            &mut TablesAway(&sources),
                                            STAGE_BYTES,
                                        )?;
                                    }
                                    EventData::QueryEvent(query) => {
                                        // Passed over only as the main loop
                                        // passes it over: BEGIN, or a text that
                                        // is nothing but comments.
                                        let statement = query.query();
                                        let statement = statement.trim();
                                        if !statement.eq_ignore_ascii_case("BEGIN")
                                            && !(statement.starts_with('#')
                                                && ddl::readable_ddl(statement).trim().is_empty())
                                        {
                                            break 'ahead false;
                                        }
                                    }
                                    EventData::RotateEvent(_)
                                    | EventData::FormatDescriptionEvent(_) => {
                                        break 'ahead false;
                                    }
                                    _ => {
                                        if event_position > 0 {
                                            position.pos = event_position;
                                        }
                                    }
                                }
                            }
                            events_read += 1;
                            if logged > 0
                                && !matches!(event_type, ROTATE_EVENT | FORMAT_DESCRIPTION_EVENT)
                            {
                                logged_position = logged;
                                position.has_come_to(logged);
                            }
                            true
                        };
                        if !consumed {
                            held_back.push_back(next);
                            continue;
                        }
                        reconnect_attempts = 0;
                        yielding = batch.transactions > closed_ahead
                            && !options.blocking
                            && (options.stop.as_ref().is_some_and(CycleStop::requested)
                                || options
                                    .max_duration
                                    .is_some_and(|maximum| cycle_started.elapsed() >= maximum));
                    };
                    let (home, writer, point, spent, outcome) = landed.map_err(|error| {
                        CdcError::Store(StoreError::Io {
                            action: "storing a batch off the stream".to_owned(),
                            source: std::io::Error::other(error),
                        })
                    })?;
                    targets = home;
                    away_metadata = Some(writer);
                    durable = point;
                    phases.absorb(&spent);
                    phases.read_ahead += 1;
                    BATCHES_READ_AHEAD.fetch_add(1, Ordering::Relaxed);
                    account!(outcome?);
                    if yielding {
                        come_to_rest!();
                        end_catch_up!();
                    }
                    true
                } else {
                    flush!();
                    false
                }
            };
        }
        loop {
            // A stream with nothing more to hand over right now is the end
            // of the batch: the transactions already closed are written out
            // before the wait, so a quiet source is mirrored as each
            // transaction arrives and only a busy one is batched.
            let mut waiting = Instant::now();
            let ready = if !held_back.is_empty() {
                held_back.pop_front()
            } else if batch.is_empty() {
                None
            } else {
                stream.next().now_or_never()
            };
            let next = if let Some(next) = ready {
                next
            } else {
                if store!() {
                    // The stream moved on while the batch was stored.
                    continue;
                }
                waiting = Instant::now();
                // A followed stream never ends by itself. Its catch-up ends
                // here, where nothing is waiting to be stored and no
                // transaction is open, so the position is a whole
                // transaction's end exactly as it is at the end of a log.
                let quiet =
                    !pending.has_mutations() && position.pending_gtid.is_none() && !position.open;
                // How far the stream has read: the end of the last event it
                // handed over.
                let read_to = logged_position.max(position.pos);
                // A catch-up that returned at the end of the log told its
                // caller there that the mirror was whole again, and a
                // failure an earlier cycle had written onto every table was
                // lifted with it. A followed one stays on the stream for its
                // whole window, so it lifts the failure itself, once it has
                // applied everything the source held when it looked:
                // otherwise tables that are current keep reading as failed
                // until the window ends. A quiet stream is not that proof by
                // itself - it is quiet before its first event too - so the
                // end of the source's log is read once and waited for.
                if quiet && follow_until.is_some() {
                    if !failure_checked {
                        failure_checked = true;
                        if metadata
                            .cycle_failure_recorded(database_id)
                            .unwrap_or(false)
                        {
                            lift_failure_at =
                                source_log_end(pool, database_id, options.stream_stall, &position)
                                    .await;
                        }
                    }
                    if lift_failure_at.as_ref().is_some_and(|end| {
                        end.standing(&position, position.pos) == Watermark::Reached
                    }) {
                        lift_failure_at = None;
                        observed.reached_at = Some(Instant::now());
                        match metadata.set_database_replication_state(
                            database_id,
                            "cdc",
                            &Utc::now().to_rfc3339(),
                        ) {
                            Ok(()) => pintail_log::log_info!(
                                "cdc db={database_id} caught up at {}:{}; the earlier \
                                 cycle's failure is lifted",
                                position.file,
                                position.pos
                            ),
                            // Only the report is late: the cycle's end
                            // writes the same state.
                            Err(error) => pintail_log::log_error!(
                                database = database_id;
                                "cdc db={database_id} could not lift the earlier cycle's \
                                 failure: {error:#}"
                            ),
                        }
                    }
                }
                let owed = |end: &SourceLogEnd| {
                    matches!(end.standing(&position, read_to), Watermark::Behind { .. })
                };
                let arrived = match follow_until {
                    // The window closed while the source held more than the
                    // stream had handed over. The catch-up stays until it has
                    // read that far, as one that returns at the end of the log
                    // would have: ending on the clock alone left a cycle whose
                    // window closed before a large event finished arriving
                    // with nothing applied, and the next cycle, starting from
                    // the same checkpoint with the same window, did the same,
                    // so the mirror stopped while every cycle succeeded.
                    Some(_) if quiet && follow_drain.as_ref().is_some_and(owed) => {
                        tokio::select! {
                            biased;
                            next = stream.next() => Some(next),
                            () = stop_raised(options.stop.as_ref()) => None,
                            () = tokio::time::sleep(options.stream_stall) => {
                                STREAMS_STALLED.fetch_add(1, Ordering::Relaxed);
                                pintail_log::log_warn!(
                                    "cdc db={database_id} followed stream stopped short at \
                                     {}:{read_to} of the source's {}:{} after {}ms with \
                                     nothing arriving; the next cycle resumes from the \
                                     checkpoint",
                                    position.file,
                                    follow_drain.as_ref().map_or("", |end| end.file.as_str()),
                                    follow_drain.as_ref().map_or(0, |end| end.pos),
                                    options.stream_stall.as_millis()
                                );
                                None
                            }
                        }
                    }
                    Some(_) if quiet && follow_drain.is_some() => None,
                    Some(until) if quiet => {
                        let ended = tokio::select! {
                            biased;
                            next = stream.next() => Some(next),
                            () = follow_ended(until, options.stop.as_ref()) => None,
                        };
                        if ended.is_none()
                            && !options.stop.as_ref().is_some_and(CycleStop::requested)
                            && let Some(end) =
                                source_log_end(pool, database_id, options.stream_stall, &position)
                                    .await
                        {
                            observed.end = Some(end.clone());
                            if owed(&end) {
                                FOLLOWS_EXTENDED.fetch_add(1, Ordering::Relaxed);
                                pintail_log::log_debug!(
                                    "cdc db={database_id} window closed at {}:{read_to} with \
                                     the source at {}:{}; reading on to it",
                                    position.file,
                                    end.file,
                                    end.pos
                                );
                                follow_drain = Some(end);
                                phases.read += waiting.elapsed();
                                continue;
                            }
                        }
                        ended
                    }
                    // A blocking stream between transactions waits for as
                    // long as the source is quiet. Every other wait is owed
                    // an event - the rest of an open transaction, or the
                    // next event or the end of a finite stream - and a source
                    // that sends nothing for a whole stall bound has stopped:
                    // the wait ends as a stream error, which reconnects a
                    // blocking stream and ends a finite catch-up with the
                    // reason, to start again from the checkpoint.
                    _ if options.blocking && quiet => Some(stream.next().await),
                    _ => {
                        if let Ok(next) =
                            tokio::time::timeout(options.stream_stall, stream.next()).await
                        {
                            Some(next)
                        } else {
                            STREAMS_STALLED.fetch_add(1, Ordering::Relaxed);
                            let reason = format!(
                                "the source sent nothing for {}ms at {}:{read_to}{}",
                                options.stream_stall.as_millis(),
                                position.file,
                                if quiet { "" } else { " inside a transaction" }
                            );
                            pintail_log::log_warn!("cdc db={database_id} {reason}");
                            Some(Some(Err(std::io::Error::new(
                                std::io::ErrorKind::TimedOut,
                                reason,
                            )
                            .into())))
                        }
                    }
                };
                let Some(next) = arrived else {
                    phases.read += waiting.elapsed();
                    come_to_rest!();
                    close_stream(stream, database_id, options.stream_stall).await?;
                    close_source(source, options.stream_stall).await;
                    pintail_log::log_debug!(
                        "cdc cycle done db={database_id} events={events_read} commits={commits} \
                         mutations={mutations} pos={}:{} {phases} followed=true",
                        position.file,
                        position.pos
                    );
                    settle_paused_skips(&metadata, database_id, &targets, &paused_skipped)?;
                    return finish_result(
                        commits,
                        mutations,
                        &position,
                        observed.outcome(&position, read_to),
                        targets,
                        options.stop.as_ref(),
                        true,
                        &blocked_targets,
                        (resnapshot_attempted, handed_over),
                    );
                };
                next
            };
            phases.read += waiting.elapsed();
            let Some(event) = next else {
                break;
            };
            let closed_before = commits + batch.transactions;
            let event = match event {
                Ok(event) => {
                    reconnect_attempts = 0;
                    events_read += 1;
                    event
                }
                Err(error) => {
                    stream_error = Some(self::event::stream_error(error)?);
                    break;
                }
            };
            let event_type = event.header().event_type_raw();
            let logged = u64::from(event.header().log_pos());
            // The connection preamble's rotate and format description describe
            // the file, not the stream's progress.
            if logged > 0 && !matches!(event_type, ROTATE_EVENT | FORMAT_DESCRIPTION_EVENT) {
                logged_position = logged;
                position.has_come_to(logged);
                position.event_time = event.header().timestamp();
            }
            let event_position = if logged > 0 { logged } else { logged_position };
            let Some(data) = self::event::decode_event(&event)? else {
                continue;
            };
            if opens_transaction(&data) {
                position.open = true;
            }
            match data {
                EventData::GtidEvent(gtid) => {
                    position.pending_gtid = Some(GtidIdentity {
                        sid: gtid.sid(),
                        tag: gtid.tag().map(ToString::to_string),
                        sequence: gtid.gno(),
                    });
                    pending.ordinal = 0;
                    pending.read = 0;
                    position.touched = false;
                }
                EventData::RotateEvent(rotate) => {
                    // The artificial rotate that opens a stream is not a
                    // rotation. MySQL sends it with position zero; MariaDB
                    // sends it with the requested position, and before the
                    // format description arrives its checksum bytes are still
                    // on the name - printable ones became part of the file
                    // name. The header flag names it on both servers.
                    let artificial = event
                        .header()
                        .flags()
                        .contains(EventFlags::LOG_EVENT_ARTIFICIAL_F);
                    // Made up by the server that sends the stream, where the
                    // events after it carry the number of the one that wrote
                    // them. Another than the one that answered was never
                    // asked who it is, and nothing it sends is applied.
                    let sends = event.header().server_id();
                    if artificial
                        && let Some(answers) = stream_server_id
                        && answers != sends
                    {
                        return Err(CdcError::SplitSource { answers, sends });
                    }
                    if artificial && stream_server_id.is_none() {
                        stream_server = None;
                        stream_called = None;
                    }
                    if !rotate.is_fake() && !artificial {
                        position.file = sanitize_binlog_filename(&rotate.name())?;
                        position.pos = rotate.position();
                        // Offsets count from the start of the new file.
                        logged_position = position.pos;
                    } else if log_known
                        && matches!(position.kind, PositionKind::FilePosition)
                        && !rotate.name().is_empty()
                    {
                        // Not the one that opens the stream: the server goes
                        // on to its next file. One that ended with the server
                        // - it stopped, or was killed - names no other, and
                        // what follows has its offsets in the next.
                        let next = sanitize_binlog_filename(&rotate.name())?;
                        if next != position.file {
                            position.file = next;
                            position.pos = rotate.position().max(4);
                            logged_position = position.pos;
                        }
                    } else if matches!(position.kind, PositionKind::MysqlGtid)
                        && !rotate.name().is_empty()
                    {
                        // A GTID resume names no file; the source picks one,
                        // and this preamble is the only place it says which.
                        // MySQL's carries a clean name.
                        if position.goes_on_in(sanitize_binlog_filename(&rotate.name())?) {
                            logged_position = position.pos;
                        }
                    }
                }
                EventData::RowsEvent(rows_event) => {
                    let table_map = stream.get_tme(rows_event.table_id()).ok_or_else(|| {
                        CdcError::Decode(format!(
                            "row event references unknown table-map ID {}",
                            rows_event.table_id()
                        ))
                    })?;
                    if !mirrored.is(&table_map.database_name()) {
                        continue;
                    }
                    position.touched = true;
                    let table_name = table_map.table_name().into_owned();
                    let Some(target_index) =
                        open_index(&target_indexes, &targets, mirrored, &table_name)
                    else {
                        pass_over(
                            &mut position,
                            &mut pending,
                            mutations_read(&rows_event, table_map),
                        );
                        continue;
                    };
                    let non_transactional = targets[target_index]
                        .source
                        .engine
                        .as_deref()
                        .is_some_and(|engine| !engine.eq_ignore_ascii_case("InnoDB"));
                    let fenced = snapshot_fences
                        .get(&target_index)
                        .is_some_and(|fence| fence.holds(&position.place(event_position)));
                    // Placing the row image against the tracked schema is what
                    // detects a missed schema change: it succeeds for every
                    // row a caught-up stream sees, and the ways it fails are
                    // the ways DDL can reach the table without reaching this
                    // stream. Re-probe on that failure rather than on a width
                    // comparison - once several ALTERs have landed the widths
                    // disagree even on rows that place perfectly well.
                    let live = !fenced && !blocked_targets.contains(&target_index);
                    if !fenced
                        && paused_targets.contains(&target_index)
                        && paused_skipped.insert(target_index)
                    {
                        // The first change passed over for a paused table
                        // is what turns its resume into a recopy.
                        metadata.mark_table_paused_skipped(
                            database_id,
                            &targets[target_index].source.name,
                        )?;
                    }
                    let alignment = live.then(|| {
                        RowAlignment::resolve(
                            &targets[target_index].source,
                            table_map,
                            UnknownColumn::Reject,
                        )
                    });
                    if matches!(alignment, Some(Err(_))) {
                        let row_columns =
                            usize::try_from(table_map.columns_count()).unwrap_or(usize::MAX);
                        // One report per table per row width: a source that
                        // keeps sending the width says so once.
                        if drift_heals.insert((target_index, row_columns)) {
                            decline_schema_drift(database_id, &targets[target_index], table_map);
                        }
                    }
                    let read_before = pending.read;
                    if !matches!(alignment, Some(Ok(_))) {
                        pass_over(
                            &mut position,
                            &mut pending,
                            mutations_read(&rows_event, table_map),
                        );
                    }
                    match alignment {
                        Some(Ok(alignment)) => {
                            let decoding = Instant::now();
                            let source = &targets[target_index].source;
                            let event = RowsEventContext {
                                rows_event: &rows_event,
                                table_map,
                                source,
                                alignment: &alignment,
                                target_index,
                                position: &position,
                                event_position,
                                event_type,
                                database_id,
                                metadata: &metadata,
                                maximum_bytes: options.max_transaction_bytes,
                            };
                            let failed = match planned_rows(
                                &mut row_plans,
                                &rows_event,
                                table_map,
                                source,
                                &alignment,
                                target_index,
                            ) {
                                Some(plan) => {
                                    read_rows_event(&event, plan, &mut pending, &mut key_image)?
                                }
                                None => decode_rows_event(&event, &mut pending)?,
                            };
                            phases.decode += decoding.elapsed();
                            if failed {
                                blocked_targets.insert(target_index);
                                pending.read = read_before + mutations_read(&rows_event, table_map);
                            }
                        }
                        Some(Err(error)) => {
                            // The row cannot be placed even against a freshly
                            // probed schema. Resync is the honest outcome, and
                            // the reason travels with it: under MINIMAL
                            // metadata this is where a stream that fell more
                            // than one schema change behind ends up, and the
                            // operator needs to see that rather than a bare
                            // "needs resync".
                            let reason = error.to_string();
                            // Said once above, as the warning of a copy the
                            // mirror makes by itself; here at debug, with the
                            // place, for one who follows a single row.
                            pintail_log::log_debug!(
                                "cdc drift db={database_id} table={} at {}:{}: {reason}",
                                targets[target_index].source.name,
                                position.file,
                                event_position
                            );
                            record_dlq(
                                &metadata,
                                database_id,
                                &targets[target_index].source.name,
                                &position,
                                EventLocation {
                                    position: event_position,
                                    event_type,
                                    row_index: 0,
                                },
                                &reason,
                            )?;
                            metadata.mark_table_needs_resync(
                                database_id,
                                &targets[target_index].source.name,
                                &reason,
                            )?;
                            blocked_targets.insert(target_index);
                        }
                        None => {}
                    }
                    position.pos = event_position;
                    if non_transactional && rows_event.flags().contains(RowsEventFlags::STMT_END) {
                        seal!();
                    }
                }
                EventData::XidEvent(_) => {
                    position.pos = event_position;
                    seal!();
                }
                EventData::QueryEvent(query) => {
                    // MariaDB's SET STATEMENT ... FOR runs the statement after
                    // it with some variables set: everything below reads that.
                    let statement = ddl::without_set_statement(&query.query());
                    let normalized = statement.trim().to_ascii_uppercase();
                    // MariaDB replaces each event a replica cannot read - the
                    // statement annotation before every row event, among
                    // others - with a query event holding only a comment,
                    // inside the transaction. It is not a statement, and
                    // treating it as one committed the open transaction
                    // statement by statement.
                    // A comment that leads a statement is not such an event:
                    // the statement after it is read.
                    if normalized == "BEGIN"
                        || normalized.starts_with('#')
                            && ddl::readable_ddl(&statement).trim().is_empty()
                    {
                        continue;
                    }
                    if normalized == "ROLLBACK" {
                        pending = PendingTransaction::default();
                    }
                    // A statement nobody can parse must not stop the
                    // database. Returning here aborts the pass, and the next
                    // pass resumes at the same offset and fails the same way:
                    // one unreadable DDL and that database never replicates
                    // again, which is how a source running ANSI_QUOTES took
                    // eighty-seven tables offline until an operator noticed.
                    //
                    // Skipping it outright would be worse in the other
                    // direction, because a schema change this missed leaves
                    // the replica quietly disagreeing with its source. So
                    // every tracked table the statement NAMES is quarantined
                    // for resync - a DDL that alters a table cannot avoid
                    // naming it, so this misses none, and over-quarantining
                    // costs a resync rather than a wrong answer - and the
                    // stream moves on.
                    let parsed = ddl::parse_ddl_in(&statement, mirrored, &query.schema());
                    position.touched |= mirrored.is(&query.schema())
                        || parsed.as_ref().is_ok_and(|parsed| {
                            !parsed.actions.is_empty() || parsed.names_tracked_schema
                        })
                        || parsed.is_err();
                    let parsed = match parsed {
                        Ok(parsed) => parsed,
                        Err(error) => {
                            pintail_log::log_error!(
                                database = database_id;
                                "cdc unreadable ddl db={database_id} \
                                 quarantining the tables it names: {error}"
                            );
                            // The transactions before the statement are
                            // stored before anything it names is set aside.
                            flush!();
                            // Only tables the stream still follows: one a DROP took
                            // out stays in `targets`, and quarantining it as live
                            // hid that a CREATE of the same name makes a new table.
                            // A table statement names its tables in its
                            // head - a CREATE only the one it makes; for any
                            // other kind they are looked for in its text.
                            let named_in_head =
                                ddl::tables_named(&statement, mirrored, &query.schema());
                            let named = targets
                                .iter()
                                .enumerate()
                                .filter(|(index, target)| {
                                    target_indexes.get(&in_any_case(&target.source.name))
                                        == Some(index)
                                        && named_in_head.as_ref().map_or_else(
                                            || {
                                                statement_names_table(
                                                    &statement,
                                                    mirrored,
                                                    &target.source.name,
                                                )
                                            },
                                            |names| {
                                                names.iter().any(|name| {
                                                    mirrored.same(name, &target.source.name)
                                                })
                                            },
                                        )
                                })
                                .map(|(index, _)| index)
                                .collect::<Vec<_>>();
                            let named_any = !named.is_empty();
                            for index in named {
                                quarantine_schema_change(
                                    &mut metadata,
                                    database_id,
                                    &targets[index],
                                    index,
                                    &mut blocked_targets,
                                    &statement,
                                    None,
                                )?;
                            }
                            // A CREATE of a table the stream does not track names
                            // nothing to quarantine, and skipping it left the new
                            // table uncopied for good. It is recorded as awaiting
                            // its first copy instead, as a copy that failed is,
                            // and the repair copies it from a fresh probe - which
                            // reads the source's own catalogue, not this text.
                            if !named_any
                                && let Some((table, if_not_exists)) =
                                    created_table(&statement, mirrored, &query.schema())
                                && !given_to_a_table_not_followed(
                                    &metadata,
                                    database_id,
                                    mirrored,
                                    &targets,
                                    (&table, if_not_exists),
                                    &options,
                                    &statement,
                                )?
                            {
                                if !if_not_exists {
                                    handed_over.given.insert(in_any_case(&table));
                                }
                                // A dropped table of the same name gives it up, as
                                // it does to a readable CREATE: left in place, the
                                // copy became readable but was never followed.
                                if let Some(root) = targets.iter().find_map(|target| {
                                    target.store.directory().parent().map(Path::to_path_buf)
                                }) {
                                    supersede_generation(
                                        &metadata,
                                        database_id,
                                        &root,
                                        &mut targets,
                                        &target_indexes,
                                        &table,
                                        true,
                                    )?;
                                }
                                metadata.upsert_snapshot_table(database_id, &table, None, None)?;
                                metadata.fail_table_copy(
                                    database_id,
                                    &table,
                                    &format!("its CREATE could not be read: {error}"),
                                    true,
                                )?;
                                pintail_log::log_error!(
                                    database = database_id, table = &table;
                                    "table awaits its first copy db={database_id} table={table}: \
                                     its CREATE could not be read"
                                );
                            }
                            // Past it, as a readable DDL moves past itself:
                            // the rows before it commit, and the checkpoint
                            // names the statement's own position. Leaving
                            // both behind re-read the statement on every
                            // later pass - quarantining the same tables
                            // again - and held those rows until some other
                            // event arrived, which for the last event in the
                            // log is never.
                            position.pos = event_position;
                            seal!();
                            flush!();
                            continue;
                        }
                    };
                    // Session schema is the default routing; an explicit
                    // qualifier on the statement overrides it in both
                    // directions - `other_db.t` from a tracked session was
                    // already dropped during classification, and `tracked.t`
                    // from a foreign session is still this schema's DDL.
                    let tracks_schema = !parsed.actions.is_empty()
                        && (query.schema().is_empty()
                            || mirrored.is(&query.schema())
                            || parsed.names_tracked_schema);
                    // A statement at or before a table's copy position is
                    // already in the copy: the copy read the table after the
                    // source had run it. Applied again, a TRUNCATE emptied
                    // the fresh copy and the rows after it were skipped as
                    // copied; a DROP and ADD of a column replaced the copied
                    // values with the added column's fill; a DROP set aside
                    // the table created after it. A rename concerns two
                    // names, and is told apart where it is applied.
                    let actions = parsed
                        .actions
                        .into_iter()
                        .filter(|action| {
                            let (DdlAction::Truncate { table }
                            | DdlAction::Drop { table }
                            | DdlAction::Alter {
                                table,
                                kind:
                                    AlterKind::AddOrDropColumns { .. }
                                    | AlterKind::RenameColumns(_)
                                    | AlterKind::ModifyColumns(_)
                                    | AlterKind::RenameAndModifyColumns(_)
                                    | AlterKind::IndexOnly
                                    | AlterKind::RequiresResnapshot,
                            }) = action
                            else {
                                return true;
                            };
                            let copied = open_index(&target_indexes, &targets, mirrored, table)
                                .and_then(|index| snapshot_fences.get(&index))
                                .is_some_and(|fence| fence.holds(&position.place(event_position)));
                            if copied {
                                pintail_log::log_info!(
                                    "cdc schema change already in the table's copy \
                                     db={database_id} table={table}: {statement}"
                                );
                            }
                            !copied
                        })
                        .collect::<Vec<_>>();
                    let renames = actions.iter().any(renames_a_table);
                    for action in &actions {
                        note_new_lives(action, &metadata, database_id, &mut handed_over.given)?;
                    }
                    // Sealing takes the transaction's name with it.
                    let gtid = position.pending_gtid.clone();
                    if tracks_schema && pending.has_mutations() {
                        seal!();
                    }
                    if tracks_schema {
                        // A schema change is a batch boundary: every
                        // transaction before it is stored and checkpointed
                        // under the schema it was written with.
                        flush!();
                        let clock = added_fill::statement_clock(
                            event.header().timestamp(),
                            query.status_vars(),
                        );
                        // Boxed: a statement's handling holds a probe and a
                        // catalogue read, more than the stream's own state.
                        let before = target_indexes.clone();
                        let opened_from = targets.len();
                        Box::pin(apply_ddl_actions(
                            source.pool(),
                            metadata_path,
                            database_id,
                            report,
                            mirrored,
                            &mut targets,
                            &mut target_indexes,
                            &mut blocked_targets,
                            &mut snapshot_fences,
                            &mut read_to,
                            &mut metadata,
                            &options,
                            &statement,
                            &EventPlace {
                                kind: position.kind,
                                gtid: gtid.as_ref(),
                                file: &position.file,
                                pos: event_position,
                            },
                            stream_server.as_deref(),
                            &clock,
                            actions,
                            &mut batch.settings,
                        ))
                        .await?;
                        handed_over.changed |= before != target_indexes;
                        // A table made anew under the name of a paused one is
                        // paused from its copy on, not from the next run.
                        if targets.len() > opened_from {
                            for name in metadata.paused_tables(database_id)? {
                                let index = open_index(&target_indexes, &targets, by_probe, &name);
                                if let Some(index) = index.filter(|index| *index >= opened_from) {
                                    paused_targets.insert(index);
                                    blocked_targets.insert(index);
                                }
                            }
                        }
                        recovery_point("cdc.ddl.before_checkpoint")?;
                    }
                    position.pos = event_position;
                    seal!();
                    if tracks_schema {
                        // And the change itself is checkpointed before the
                        // next transaction is read, so a restart never
                        // applies it twice.
                        flush!();
                        if renames {
                            metadata.forget_table_renames(database_id)?;
                        }
                    }
                }
                // A connection replays its preamble before any replication
                // progress: a fake rotate, then the format description at the
                // head of the file. Their log_pos describes the FILE, not how
                // far this stream has read, so adopting it rewinds the resume
                // point to the beginning - observed as
                // "cdc cycle done ... events=2 commits=0 pos=mysql-bin.000003:127"
                // on every idle cycle. Nothing persists today because those
                // cycles commit nothing, but the safety rests on "a commit
                // cannot follow a preamble-only read", which nothing states
                // or tests. A checkpoint at 127 replays the whole binlog, and
                // on an append-keyed table that duplicates every row.
                EventData::FormatDescriptionEvent(_) => {
                    let head = lineage::LogHead {
                        file: position.file.clone(),
                        begun: event.header().timestamp(),
                        server: event.header().server_id(),
                        sent_by: stream_server.clone(),
                    };
                    let tells = head.tells();
                    let read = head.clone();
                    let doubted_here = stood
                        .take()
                        .and_then(|place| place::is_denied(&place, &head));
                    if let Some(applied) = &position.gtid_set {
                        // Before anything is kept of it. An account that is at the
                        // limit of its connections goes on as without a place.
                        if let Some(doubted) = &doubted_here {
                            let server = (stream_called.as_deref(), stream_server.as_deref());
                            let asked = guard::where_there_is_room(async || {
                                guard::is_another_history(source.pool(), server, applied, doubted)
                                    .await
                            });
                            let judged = Box::pin(in_time(asked)).await?;
                            if let Some(guard::Judged::Another(why, for_good)) = judged {
                                other_log = Some((why, for_good));
                                break;
                            }
                        }
                        // It keeps the file where nothing is to be asked.
                        let said = lineage::log_opened_by_name(
                            &metadata,
                            database_id,
                            head.clone(),
                            !log_known,
                        )?;
                        if let Some(doubted) = said {
                            // Of the server that sends this log, whichever
                            // else answers at its address.
                            let server = (stream_called.as_deref(), stream_server.as_deref());
                            let judged = Box::pin(in_time(guard::is_another_history(
                                source.pool(),
                                server,
                                applied,
                                &doubted,
                            )))
                            .await?;
                            if let guard::Judged::Another(why, for_good) = judged {
                                other_log = Some((why, for_good));
                                break;
                            }
                            guard::is_known_by(&metadata, database_id, &doubted, &judged, head)?;
                        }
                    } else if let Some(why) = lineage::log_opened(&metadata, database_id, head)? {
                        other_log = Some((why, false));
                        break;
                    }
                    if tells || position.gtid_set.is_some() {
                        guard::passed(&metadata, database_id, stream_called.as_deref())?;
                    }
                    let first = !log_known;
                    let before = durable.place.as_ref().filter(|_| first);
                    if position.opened(read, before, first) {
                        logged_position = position.pos;
                    }
                    pay_what_is_owed(&metadata, database_id, &mut position, &mut until)?;
                    // Only now is it known whose log this is.
                    if !std::mem::replace(&mut log_known, true) {
                        settle_fences!();
                    }
                }
                _ => {
                    if event_position > 0 {
                        position.pos = event_position;
                    }
                }
            }
            // Asked to stop, or out of time: honoured only on the event that
            // closed a transaction, so the position handed back never splits
            // one. The batch is written out there and then, whatever its
            // size, so whoever asked waits for one transaction and one
            // flush, not for a batch to fill.
            let closed = commits + batch.transactions;
            let yielding = closed > closed_before
                && !options.blocking
                && (options.stop.as_ref().is_some_and(CycleStop::requested)
                    || options
                        .max_duration
                        .is_some_and(|maximum| cycle_started.elapsed() >= maximum));
            let spent = options.max_commits.is_some_and(|maximum| closed >= maximum);
            if yielding || spent {
                come_to_rest!();
                end_catch_up!();
            }
            if batch.is_due(options.max_commits) {
                store!();
            }
        }
        // However the stream ended, the transactions it closed are stored
        // before anything rebuilds the position from the checkpoint.
        if other_log.is_none() && !pending.has_mutations() {
            come_to_rest!();
        } else {
            flush!();
        }
        // It has such a transaction, whoever answers next.
        let refused = stream_error.as_ref().is_some_and(is_of_a_nameless);
        let unnamed = if refused {
            if let Some(server) = &position.sent_by {
                metadata.owe_for_server(database_id, server)?;
            }
            names_are_missing(source.pool()).await
        } else {
            Ok(false)
        };
        close_source(source, options.stream_stall).await;
        if let Some(why) = other_log {
            guard::doubt_by_log(&metadata, database_id, stream_called.as_deref(), why)?;
            drop(stream);
            stand_still!();
        }
        if let Some(error) = stream_error {
            // A copy would not be the last one while the source writes such.
            // The next look finds the mode, and waits for it.
            if unnamed? {
                let checkpoint = metadata.snapshot_checkpoint(database_id)?;
                let checkpoint = checkpoint.ok_or_else(|| {
                    CdcError::InvalidCheckpoint("CDC position disappeared".to_owned())
                })?;
                position = StreamPosition::from_checkpoint(checkpoint, report.server.flavor)?;
                pending = PendingTransaction::default();
                continue;
            }
            let lost_at = std::time::Instant::now();
            let reconnect = reconnect_from_checkpoint(
                &metadata,
                database_id,
                report.server.flavor,
                &options,
                &mut reconnect_attempts,
                error,
            )
            .await;
            position = match reconnect {
                Ok(position) => {
                    // The reopened stream reports the end of what was just
                    // reported as an interruption.
                    reconnecting_since.get_or_insert(lost_at);
                    position
                }
                Err(error @ CdcError::NeedsResync { .. }) => {
                    reconnect_attempts = 0;
                    recover!(error)
                }
                Err(error) => return Err(error),
            };
            pending = PendingTransaction::default();
            continue;
        }
        if options.blocking {
            let error = std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "blocking binlog stream ended",
            )
            .into();
            let lost_at = std::time::Instant::now();
            position = reconnect_from_checkpoint(
                &metadata,
                database_id,
                report.server.flavor,
                &options,
                &mut reconnect_attempts,
                error,
            )
            .await?;
            reconnecting_since.get_or_insert(lost_at);
            pending = PendingTransaction::default();
            continue;
        }
        if pending.has_mutations() {
            return Err(CdcError::Decode(
                "binlog stream ended inside a source transaction".to_owned(),
            ));
        }
        // The one line that separates "the stream delivered nothing" from
        // "the stream delivered events this cycle declined to act on" - the
        // two are indistinguishable from outside, and a cycle that reads
        // zero events while the binlog is growing is a wedge that otherwise
        // logs nothing at all.
        pintail_log::log_debug!(
            "cdc cycle done db={database_id} events={events_read} commits={commits} \
             mutations={mutations} pos={}:{} {phases}",
            position.file,
            position.pos
        );
        settle_paused_skips(&metadata, database_id, &targets, &paused_skipped)?;
        return finish_result(
            commits,
            mutations,
            &position,
            observed.outcome(&position, logged_position.max(position.pos)),
            targets,
            options.stop.as_ref(),
            true,
            &blocked_targets,
            (resnapshot_attempted, handed_over),
        );
    }
}

struct AutoResnapshotContext<'a> {
    metadata_path: &'a Path,
    database_id: &'a str,
    report: &'a ProbeReport,
    enabled: bool,
    snapshot_options: &'a SnapshotOptions,
}

impl AutoResnapshotContext<'_> {
    async fn recover(
        &self,
        (pool, error, position): (&Pool, CdcError, &StreamPosition),
        targets: &mut Vec<CdcTarget>,
        target_indexes: &mut BTreeMap<String, usize>,
        blocked_targets: &mut BTreeSet<usize>,
        paused_targets: &BTreeSet<usize>,
        (attempted, read_again): (&mut bool, &mut bool),
    ) -> Result<Option<StreamPosition>, CdcError> {
        let metadata = &MetaStore::open(self.metadata_path)?;
        // Before anything is marked, emptied or retired.
        let admission = Box::pin(in_time(admit(
            pool,
            self.metadata_path,
            self.database_id,
            &self.report.database,
            None,
            copy_connections(usize::MAX),
        )))
        .await?;
        let Admission::Passes(source) = admission else {
            return Ok(None);
        };
        if matches!(&error, CdcError::NeedsResync { reason } if guard::is_unreadable(reason))
            && Box::pin(can_be_opened(
                &source,
                position,
                std::mem::replace(read_again, true),
            ))
            .await?
        {
            let checkpoint = metadata.snapshot_checkpoint(self.database_id)?;
            return checkpoint
                .map(|at| StreamPosition::from_checkpoint(at, self.report.server.flavor))
                .transpose();
        }
        metadata.mark_database_needs_resync(self.database_id, &error.to_string())?;
        if !self.enabled || *attempted {
            return Err(error);
        }
        // An error, not a lifecycle note: the stream lost its place and every
        // table is about to be copied again. That is what an operator
        // needs paged about, whatever the source did to cause it.
        pintail_log::report!(
            pintail_log::ERROR,
            "cdc.resnapshot",
            database = self.database_id;
            "cdc.resnapshot db={} rebuilding after unavailable source position: {error}",
            self.database_id
        );
        // The copy hands the tables back by name, and everything here knows
        // them by index: one renamed or included since the stream opened
        // would answer to another table's rows.
        let order = targets
            .iter()
            .enumerate()
            .map(|(index, target)| (in_any_case(&target.source.name), index))
            .collect::<HashMap<_, _>>();
        let owned_targets = std::mem::take(targets);
        let gone;
        (*targets, gone) = resnapshot_targets(
            &source,
            self.metadata_path,
            self.database_id,
            self.report,
            owned_targets,
            self.snapshot_options.clone(),
        )
        .await?;
        targets.sort_by_key(|target| order.get(&in_any_case(&target.source.name)).copied());
        pintail_failpoint::hit("cdc.resnapshot.after_targets").map_err(|source| {
            StoreError::Io {
                action: "recovery failpoint".to_owned(),
                source,
            }
        })?;
        let checkpoint = MetaStore::open(self.metadata_path)?
            .snapshot_checkpoint(self.database_id)?
            .ok_or_else(|| {
                CdcError::InvalidCheckpoint(
                    "automatic resnapshot did not capture a source position".to_owned(),
                )
            })?;
        // The quarantines this recovery repaired are gone, but a pause is
        // an operator's decision and the recopy did not lift it: without
        // restoring it the stream would apply changes to a table the
        // operator holds still, and then flag it for a second recopy.
        blocked_targets.clear();
        blocked_targets.extend(paused_targets.iter().copied());
        // As after a DROP: a CREATE that reuses the name is another table.
        blocked_targets.extend(&gone);
        target_indexes.retain(|_, index| !gone.contains(index));
        *attempted = true;
        StreamPosition::from_checkpoint(checkpoint, self.report.server.flavor).map(Some)
    }
}

/// Retires the tables a copy of everything did not find, and stores what its
/// probe did find: the log before the copy is not read any more, and may have
/// made a table again that was retired earlier. See [`RetiredTables`].
fn store_recopys_probe(
    metadata: &MetaStore,
    database_id: &str,
    retired: &[CdcTarget],
    probed: &TakenProbe,
) -> Result<(), CdcError> {
    for target in retired {
        let (name, now) = (&target.source.name, Utc::now().to_rfc3339());
        metadata.mark_table_orphaned(database_id, name, SOURCE_LACKS_TABLE, &now)?;
        forget_missed_table(metadata, database_id, name)?;
        pintail_log::log_info!(
            "cdc.resnapshot db={database_id} table={name} is retired: {SOURCE_LACKS_TABLE}"
        );
    }
    store_live_probe(metadata, database_id, probed, Own::All)
}

/// Renames an open table, its rows and its files to what the source calls it
/// now, where that differs from before in its letters alone. A copy under the
/// new spelling would register a second row beside the first, which then
/// waits for a copy for good, and write into files nobody opens again.
fn take_the_sources_spelling(
    metadata: &MetaStore,
    database_id: &str,
    target: &mut CdcTarget,
    name: &str,
    probed: &TakenProbe,
) -> Result<(), CdcError> {
    let old = target.source.name.clone();
    if old == name {
        return Ok(());
    }
    let root = target.store.directory().parent().map(Path::to_path_buf);
    let root = root.ok_or_else(|| CdcError::Ddl("table directory has no parent".to_owned()))?;
    let directory = pintail_store::table_directory(&root, name);
    // Not where the file system has one name for both.
    let moves = std::fs::canonicalize(&directory).ok().as_deref() != Some(target.store.directory());
    // What another release left beside the row under other letters.
    for row in metadata.tables(database_id)? {
        if row.name != old && same_in_any_case(&row.name, name) {
            metadata.remove_table(database_id, &row.name)?;
        }
    }
    let inventory = || {
        let own = Own::None;
        Ok(live_probe_json(metadata, database_id, probed, own)?)
    };
    let standing = metadata.rename_table(
        database_id,
        &old,
        name,
        &TableRename {
            step: "",
            probe_json: &inventory,
            old_name_followed: false,
            // The one row left is told from the new name by its letters.
            tells_case_apart: true,
            now: &Utc::now().to_rfc3339(),
        },
    )?;
    if moves {
        remove_generation_files(&root, &mut [], &BTreeSet::new(), name)?;
        target.store.rename_directory(&directory)?;
    }
    metadata.finish_table_rename(database_id, name, &standing)?;
    // No statement did it, and the position of the last that did one is gone.
    metadata.forget_table_renames(database_id)?;
    Ok(())
}

/// Copies every target anew. Returns them in the order they came in, which
/// is what the stream finds them by, and which of them the source no longer
/// has: those are retired and keep their rows.
#[allow(clippy::too_many_lines)] // linear probe, reset, and copy sequence
async fn resnapshot_targets(
    source: &Source,
    metadata_path: &Path,
    database_id: &str,
    report: &ProbeReport,
    targets: Vec<CdcTarget>,
    snapshot_options: SnapshotOptions,
) -> Result<(Vec<CdcTarget>, BTreeSet<usize>), CdcError> {
    let pool = source.pool();
    let order = targets
        .iter()
        .enumerate()
        .map(|(index, target)| (in_any_case(&target.source.name), index))
        .collect::<HashMap<_, _>>();
    // The copy below rebuilds every target from the source as it IS, not as
    // it was when the stream started. The position was usually lost because
    // binlogs were purged, and purged binlogs may contain DDL this stream
    // never saw - copying with the remembered column list dies on the
    // source's own "Unknown column" error, and the recovery that exists to
    // unstick the stream becomes the thing that keeps it stuck.
    let begun = ProbeStart::now(&MetaStore::open(metadata_path)?, database_id)?;
    let probed = begun.found(probe_source(pool, &report.database).await?);
    let refreshed = &probed.report;
    if refreshed.tables.is_empty() {
        // Since it was asked: the next cycle finds it so.
        return Err(CdcError::NeedsResync {
            reason: "the source has no tables in this database any more".to_owned(),
        });
    }
    let mirrored = Database::new(&refreshed.database, refreshed.names());
    let mut metadata = MetaStore::open(metadata_path)?;
    // A table whose DROP was purged too. There is nothing to copy, and the
    // others must not fail for it.
    let (targets, retired): (Vec<_>, Vec<_>) = targets
        .into_iter()
        .partition(|target| find_source_table(refreshed, mirrored, &target.source.name).is_some());
    store_recopys_probe(&metadata, database_id, &retired, &probed)?;
    // Before a store is emptied: from here on no table reads as whole, and a
    // database that was paused meanwhile keeps all of its rows.
    metadata.begin_resnapshot(database_id, source.server(), &Utc::now().to_rfc3339())?;
    let mut snapshot_targets = Vec::with_capacity(targets.len());
    for mut target in targets {
        if let Some(fresh) = find_source_table(refreshed, mirrored, &target.source.name) {
            let fresh = pintail_probe::stabilize_source_table(&target.source, fresh.clone())
                .map_err(CdcError::Ddl)?;
            if fresh.columns != target.source.columns {
                let version = next_schema_version(target.store.schema().version())?;
                evolve_tracked_schema(
                    &mut metadata,
                    database_id,
                    &target.source.name,
                    &mut target.store,
                    &fresh.columns,
                    fresh.table_schema_with_version(version)?,
                    None,
                )??;
            }
            take_the_sources_spelling(&metadata, database_id, &mut target, &fresh.name, &probed)?;
            target.source = fresh;
        }
        target.store.reset_for_resnapshot()?;
        snapshot_targets.push(SnapshotTarget::new(target.source, target.store)?);
    }
    drop(metadata);
    let snapshot = match run_snapshot(
        pool,
        metadata_path,
        database_id,
        refreshed,
        snapshot_targets,
        snapshot_options,
    )
    .await
    {
        Ok(snapshot) => snapshot,
        Err(error) => {
            // The snapshot captured a new source position before copying.
            // If its connection then fails, a later CDC cycle can connect
            // at that position even though some stores were reset and never
            // refilled. Flag those copies now, while the process is alive;
            // the supervisor's boot-only sweep cannot repair this window.
            let metadata = MetaStore::open(metadata_path)?;
            let reason = format!("automatic resnapshot interrupted: {error}");
            for name in metadata.tables_without_complete_copy(database_id)? {
                metadata.mark_table_needs_resync(database_id, &name, &reason)?;
            }
            return Err(error.into());
        }
    };
    let mut metadata = MetaStore::open(metadata_path)?;
    let checkpoint = metadata.snapshot_checkpoint(database_id)?.ok_or_else(|| {
        CdcError::InvalidCheckpoint(
            "automatic resnapshot did not persist its handoff position".to_owned(),
        )
    })?;
    let table_names = snapshot
        .targets
        .iter()
        .map(|target| target.source().name.clone())
        .collect::<Vec<_>>();
    metadata.commit_cdc_checkpoint(
        database_id,
        &checkpoint,
        &table_names,
        &Utc::now().to_rfc3339(),
    )?;
    // The copies describe each table afresh, its default too; a mark from
    // before them, or one that could not be read now, must not count.
    for name in &table_names {
        metadata.forget_generation_marks(database_id, name)?;
        record_table_charset(pool, &metadata, database_id, &refreshed.database, name).await?;
    }
    metadata.follow_generation_marks(database_id)?;
    let place = |target: &CdcTarget| order.get(&in_any_case(&target.source.name)).copied();
    let gone = retired.iter().filter_map(place).collect();
    let mut targets = snapshot
        .targets
        .into_iter()
        .map(|target| {
            let source = target.source().clone();
            CdcTarget::new(source, target.into_store())
        })
        .chain(retired.into_iter().map(Ok))
        .collect::<Result<Vec<_>, _>>()?;
    targets.sort_by_key(place);
    Ok((targets, gone))
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn apply_ddl_actions(
    pool: &Pool,
    metadata_path: &Path,
    database_id: &str,
    report: &ProbeReport,
    mirrored: Database<'_>,
    targets: &mut Vec<CdcTarget>,
    target_indexes: &mut BTreeMap<String, usize>,
    blocked_targets: &mut BTreeSet<usize>,
    snapshot_fences: &mut Fences,
    read_to: &mut Fences,
    metadata: &mut MetaStore,
    options: &CdcOptions,
    statement: &str,
    place: &EventPlace<'_>,
    stream_server: Option<&str>,
    clock: &added_fill::StatementClock,
    actions: Vec<DdlAction>,
    deferred_settings: &mut Vec<(String, String)>,
) -> Result<(), CdcError> {
    let statement_position = &format!("{}:{}", place.file, place.pos);
    // Only the tables' shapes are wanted: an exact count would scan every
    // table on the source for each DDL statement, holding the stream with it.
    let looks = takes_a_look(
        metadata,
        database_id,
        mirrored,
        target_indexes,
        options,
        &actions,
    )?;
    let known = tables_beside(report, targets, target_indexes, blocked_targets, &actions);
    let begun = ProbeStart::now(metadata, database_id)?;
    let mut probed = if looks {
        let shapes = probe_shapes(pool, database_id, &report.database, known.clone()).await?;
        begun.found_beside(&known, shapes)
    } else {
        // Nobody asks it for a table. One who did would be told that there is
        // none, which costs a copy and adopts nothing.
        begun.found(ProbeReport {
            tables: Vec::new(),
            ..report.clone()
        })
    };
    let mut refreshed = probed.report.clone();
    // How often the copy of a new table was refused by this statement, as the
    // source had changed the table since the probe.
    let mut refused = BTreeMap::<String, usize>::new();
    // A MySQL source writes every column into its row images and the mirror
    // holds every one of them, so a statement applied to the tracked table
    // says exactly where each column sits. Elsewhere the mirror leaves some
    // generated columns out, and it does not.
    let every_column_tracked = matches!(report.server.flavor, SourceFlavor::Mysql);
    // A queue rather than a plain loop: renaming an untracked table into the
    // schema is handled as the creation of its new name, which runs after the
    // rename in the same statement's order.
    let mut queue = VecDeque::from(actions);
    // The names this statement gives to a table that is followed: they are
    // copied whatever the settings say of tables that are new. Only of this
    // run - each is a row as well before what it came from goes, so that the
    // statement read again, or one after it, finds it: see [`followed_row`].
    let mut owed = BTreeSet::new();
    // The rows of the names this statement took from tables that are not
    // open. They go last: until then the statement read again finds that the
    // tables were followed, wherever the run before it died.
    let mut left = Vec::new();
    // The renames of this statement a run that died before its checkpoint
    // had applied.
    let statement_name = place.name();
    let mut renames = 0_usize;
    let renames_done = metadata
        .last_table_rename(database_id)?
        .and_then(|step| {
            let (done, count) = step.rsplit_once('#')?;
            (done == statement_name)
                .then(|| count.parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    while let Some(action) = queue.pop_front() {
        match action {
            // Applied with the rename before it; a table the rename copied
            // anew holds what the statement left.
            DdlAction::Alter {
                kind: AlterKind::CopyAfterRename,
                ..
            } => {}
            // Each table the database held, under its own name, as a DROP
            // of it - but not one whose copy was made after the statement:
            // that copy holds the table made again since, as it would at a
            // DROP of the table alone.
            DdlAction::DropDatabase => {
                for &index in target_indexes.values() {
                    let table = &targets[index].source.name;
                    if snapshot_fences
                        .get(&index)
                        .is_some_and(|fence| fence.holds(place))
                    {
                        pintail_log::log_info!(
                            "cdc schema change already in the table's copy \
                             db={database_id} table={table}: {statement}"
                        );
                        continue;
                    }
                    queue.push_back(DdlAction::Drop {
                        table: table.clone(),
                    });
                }
                // And the followed ones that no table is open for.
                for row in metadata.tables(database_id)? {
                    if open_index(target_indexes, targets, mirrored, &row.name).is_none()
                        && is_followed(&row)
                    {
                        queue.push_back(DdlAction::Drop { table: row.name });
                    }
                }
            }
            DdlAction::Alter {
                table,
                kind: AlterKind::AddOrDropColumns { .. },
            } => {
                let Some(index) = open_index(target_indexes, targets, mirrored, &table) else {
                    continue;
                };
                let Some(source) = find_source_table(&refreshed, mirrored, &table).cloned() else {
                    quarantine_schema_change(
                        metadata,
                        database_id,
                        &targets[index],
                        index,
                        blocked_targets,
                        statement,
                        None,
                    )?;
                    continue;
                };
                if refuse_unless_statement_left(
                    pool,
                    &report.database,
                    metadata,
                    database_id,
                    targets,
                    index,
                    blocked_targets,
                    (statement, statement_position, stream_server),
                    &source,
                    every_column_tracked,
                )
                .await?
                {
                    continue;
                }
                let fills = said_in_time("what a default is", async {
                    let tracked = &targets[index].source;
                    let every = every_column_tracked;
                    Ok(added_fill_context(pool, tracked, &source, statement, clock, every).await)
                })
                .await?;
                apply_column_change(
                    metadata,
                    database_id,
                    targets,
                    index,
                    blocked_targets,
                    (statement, statement_position),
                    source,
                    &fills,
                )?;
            }
            DdlAction::Alter {
                table,
                kind: AlterKind::RenameTable { new_name },
            } => {
                renames += 1;
                // Followed until this statement, which gives its name to a
                // table renamed in: that one is followed too.
                let row = followed_row(metadata, database_id, mirrored, &table)?;
                let name_followed = made_later(&queue, mirrored, &table)
                    && (row.is_some()
                        || open_index(target_indexes, targets, mirrored, &table).is_some());
                if name_followed {
                    owed.insert(in_any_case(&table));
                }
                if renames <= renames_done {
                    // Applied already: a swap done twice is undone. The
                    // tables are opened from the stored probe, which names
                    // only what the whole statement left, so one that died
                    // half-way through a chain is copied under its last name.
                    // An old name whose turn to go had not come goes now.
                    if !name_followed
                        && open_index(target_indexes, targets, mirrored, &table).is_none()
                        && let Some(row) = named_row(metadata, database_id, mirrored, &table)?
                        && (is_followed(&row) || row.last_error.as_deref() == Some(RENAMED_AWAY))
                        && !copied_since(metadata, database_id, &row, place)?
                    {
                        left.push(row.name);
                    }
                    continue;
                }
                let holds = |index: usize| {
                    snapshot_fences
                        .get(&index)
                        .is_some_and(|fence| fence.holds(place))
                };
                let old = open_index(target_indexes, targets, mirrored, &table);
                // In whatever letters: a table the server tells apart from it takes
                // its place here all the same. Not the renamed one itself, though.
                let new = target_indexes
                    .get(&in_any_case(&new_name))
                    .copied()
                    .filter(|&index| Some(index) != old || !mirrored.tells_case_apart());
                let mut copied_as_new = new.is_some_and(|index| {
                    holds(index) && mirrored.same(&targets[index].source.name, &new_name)
                });
                // Or it is not open, and its copy says as much.
                let mut in_the_way = None;
                if new.is_none() {
                    let own = old.map(|index| targets[index].source.name.clone());
                    let rows = metadata.tables(database_id)?.into_iter();
                    in_the_way = rows
                        .filter(|row| {
                            row.orphaned_at.is_none()
                                && same_in_any_case(&row.name, &new_name)
                                && own.as_ref() != Some(&row.name)
                        })
                        .min_by_key(|row| row.name != new_name);
                    if let Some(row) = &in_the_way {
                        copied_as_new = mirrored.same(&row.name, &new_name)
                            && copied_since(metadata, database_id, row, place)?;
                    }
                }
                let old_moves = old.filter(|&index| !holds(index));
                // As the source's catalogue spells it, where it still has the
                // name: a server that keeps names in lower case logs them as
                // they were typed, and the files are found by the spelling.
                let new_name = find_source_table(&refreshed, mirrored, &new_name)
                    .map_or(new_name, |source| source.name.clone());
                // Children that knew the parent by its new name already: their
                // probe is from after this statement, and no change of the
                // parent before it was seen to concern them.
                let unseen = children_of(targets, &new_name);
                watch_renamed_parent(targets, &table, &new_name);
                // Read by name after the source had renamed it, though the
                // copy is of a moment before: the rows are those of whatever
                // took the name.
                if let Some(index) = old_moves
                    && read_to
                        .get(&index)
                        .is_some_and(|read_to| read_to.holds(place))
                {
                    owe_copy(
                        metadata,
                        database_id,
                        &targets[index].source.name,
                        index,
                        blocked_targets,
                        "it was renamed before its rows were read from the source by its name, \
                         which was another table's by then",
                    )?;
                }
                let mut seen = children_of(targets, &new_name);
                seen.retain(|child| !unseen.contains(child));
                metadata.queue_cascade_sweep(database_id, &new_name, seen)?;
                metadata.queue_cascade_compare(database_id, &new_name, unseen)?;
                match (old_moves, new) {
                    // The new name's copy was made after this statement, so
                    // it is the renamed table already. What the old name
                    // still holds is the same table from before.
                    (moved, taken) if copied_as_new => {
                        if let Some(taken) = taken {
                            owe_unfinished_copy(
                                metadata,
                                database_id,
                                targets,
                                taken,
                                blocked_targets,
                            )?;
                        } else {
                            // To open it.
                            queue.push_front(DdlAction::Create {
                                table: new_name,
                                if_not_exists: true,
                            });
                        }
                        if let Some(index) = moved {
                            retire_table(
                                metadata,
                                database_id,
                                mirrored,
                                targets,
                                target_indexes,
                                blocked_targets,
                                [&mut *snapshot_fences, &mut *read_to],
                                index,
                                name_followed,
                            )?;
                        } else if let (None, Some(row)) = (old, row)
                            && !copied_since(metadata, database_id, &row, place)?
                        {
                            let root = options.new_table_root.as_deref();
                            drop_table(
                                metadata,
                                database_id,
                                mirrored,
                                targets,
                                &row.name,
                                root,
                                name_followed,
                            )?;
                        }
                    }
                    // What the new name holds is not the table this
                    // statement gave it, and no statement said why.
                    (moved, Some(taken)) => {
                        for index in BTreeSet::from([moved.unwrap_or(taken), taken]) {
                            quarantine_schema_change(
                                metadata,
                                database_id,
                                &targets[index],
                                index,
                                blocked_targets,
                                &format!("{statement}; {new_name} is already tracked"),
                                None,
                            )?;
                        }
                    }
                    (Some(index), None) if in_the_way.is_some() => {
                        let reason = format!("{statement}; {new_name} is already tracked");
                        quarantine_schema_change(
                            metadata,
                            database_id,
                            &targets[index],
                            index,
                            blocked_targets,
                            &reason,
                            None,
                        )?;
                        if let Some(row) =
                            in_the_way.filter(|row| mirrored.same(&row.name, &new_name))
                        {
                            metadata.mark_table_needs_resync(database_id, &row.name, &reason)?;
                        }
                    }
                    (Some(index), None) => {
                        // A rename that did more than this follows: the table
                        // is owed its copy before it moves, so that a crash
                        // in between cannot leave the new name followed whole.
                        if matches!(
                            queue.front(),
                            Some(DdlAction::Alter {
                                table: copied,
                                kind: AlterKind::CopyAfterRename,
                            }) if mirrored.same(copied, &new_name)
                        ) {
                            owe_copy(
                                metadata,
                                database_id,
                                &targets[index].source.name,
                                index,
                                blocked_targets,
                                &format!("{statement}; it does more than rename the table"),
                            )?;
                        }
                        follow_rename(
                            metadata,
                            database_id,
                            mirrored,
                            targets,
                            target_indexes,
                            blocked_targets,
                            index,
                            &new_name,
                            statement,
                            &format!("{statement_name}#{renames}"),
                            &probed,
                            (statement_position, stream_server),
                            name_followed,
                        )?;
                    }
                    // The old name's copy is of a table that took the name
                    // later, or there is none: a table created and filled
                    // under a staging name and swapped in, or one whose own
                    // copy is still owed. The new name needs its own.
                    (None, None) => {
                        let handed_on = if name_followed {
                            true
                        } else {
                            owed.remove(&in_any_case(&table))
                        };
                        if old.is_some() || row.is_some() || handed_on {
                            let now = Utc::now().to_rfc3339();
                            // Not where the row moves there itself, in its
                            // new letters: that is one step, below.
                            let itself = match (old, &row) {
                                (None, Some(row)) if !name_followed => {
                                    same_in_any_case(&row.name, &new_name)
                                        && !copied_since(metadata, database_id, row, place)?
                                }
                                _ => false,
                            };
                            if !itself {
                                metadata.follow_name(database_id, &new_name, &now)?;
                                // Its row goes, and the pause is the table's.
                                if let (None, Some(row)) = (old, &row)
                                    && row.paused.is_some()
                                    && !copied_since(metadata, database_id, row, place)?
                                {
                                    metadata.pause_table(database_id, &new_name)?;
                                }
                            }
                            if let (None, Some(row)) = (old, row)
                                && !copied_since(metadata, database_id, &row, place)?
                            {
                                if name_followed {
                                    drop_table(
                                        metadata,
                                        database_id,
                                        mirrored,
                                        targets,
                                        &row.name,
                                        options.new_table_root.as_deref(),
                                        true,
                                    )?;
                                } else if same_in_any_case(&row.name, &new_name) {
                                    // The row is the renamed table's, in its
                                    // new letters, and owed the copy below.
                                    if let Some(root) = &options.new_table_root {
                                        let name = &row.name;
                                        remove_generation_files(
                                            root,
                                            targets,
                                            &BTreeSet::new(),
                                            name,
                                        )?;
                                    }
                                    metadata.supersede_table_generation(
                                        database_id,
                                        &new_name,
                                        false,
                                    )?;
                                } else {
                                    left.push(row.name);
                                }
                            }
                            owed.insert(in_any_case(&new_name));
                        }
                        queue.push_front(DdlAction::Create {
                            table: new_name,
                            if_not_exists: false,
                        });
                    }
                }
            }
            DdlAction::Alter {
                table,
                kind: AlterKind::RenameColumns(renames),
            } => {
                let Some(index) = open_index(target_indexes, targets, mirrored, &table) else {
                    continue;
                };
                let Some(source) = find_source_table(&refreshed, mirrored, &table).cloned() else {
                    quarantine_schema_change(
                        metadata,
                        database_id,
                        &targets[index],
                        index,
                        blocked_targets,
                        statement,
                        None,
                    )?;
                    continue;
                };
                // Apply the renames to the tracked source first so
                // name-matching carries each stable column ID to its new
                // spelling instead of treating the rename as drop-and-add.
                if let Some(reason) = renamed_key_column(&targets[index].source, &renames) {
                    quarantine_schema_change(
                        metadata,
                        database_id,
                        &targets[index],
                        index,
                        blocked_targets,
                        &format!("{statement}; {}: {reason}", pintail_probe::IN_PLACE_REFUSAL),
                        None,
                    )?;
                    continue;
                }
                if refuse_unless_statement_left(
                    pool,
                    &report.database,
                    metadata,
                    database_id,
                    targets,
                    index,
                    blocked_targets,
                    (statement, statement_position, stream_server),
                    &source,
                    every_column_tracked,
                )
                .await?
                {
                    continue;
                }
                // The probe is the table this statement left: the renames
                // carry each stable column ID to its new name.
                let previous = with_renamed_columns(&targets[index].source, &renames);
                let source = match pintail_probe::stabilize_source_table(&previous, source) {
                    Ok(source) => source,
                    Err(reason) => {
                        quarantine_schema_change(
                            metadata,
                            database_id,
                            &targets[index],
                            index,
                            blocked_targets,
                            &format!("{statement}; {reason}"),
                            None,
                        )?;
                        continue;
                    }
                };
                let version = next_schema_version(targets[index].store.schema().version())?;
                let schema = source.table_schema_with_version(version)?;
                let name = targets[index].source.name.clone();
                if let Err(error) = evolve_for_statement(
                    metadata,
                    database_id,
                    &name,
                    &mut targets[index].store,
                    &source.columns,
                    schema,
                    statement,
                    statement_position,
                )? {
                    quarantine_schema_change(
                        metadata,
                        database_id,
                        &targets[index],
                        index,
                        blocked_targets,
                        &format!("{statement}; {error}"),
                        Some(&source),
                    )?;
                    continue;
                }
                targets[index].source = source;
                store_keys_and_count(metadata, database_id, &targets[index].source)?;
            }
            DdlAction::Alter {
                table,
                kind: kind @ (AlterKind::ModifyColumns(_) | AlterKind::RenameAndModifyColumns(_)),
            } => {
                let Some(index) = open_index(target_indexes, targets, mirrored, &table) else {
                    continue;
                };
                let Some(source) = find_source_table(&refreshed, mirrored, &table).cloned() else {
                    quarantine_schema_change(
                        metadata,
                        database_id,
                        &targets[index],
                        index,
                        blocked_targets,
                        statement,
                        None,
                    )?;
                    continue;
                };
                let renames = match kind {
                    AlterKind::RenameAndModifyColumns(renames) => renames,
                    _ => Vec::new(),
                };
                // A `CHANGE` that renames a column keeps its stable ID: the
                // tracked table takes the new names first, so the probe's
                // columns match it by name and every redeclaration below is
                // judged against the column it really redeclares. Read as a
                // drop and an add, an ordinary rename recopied the table.
                if let Some(reason) = renamed_key_column(&targets[index].source, &renames) {
                    quarantine_schema_change(
                        metadata,
                        database_id,
                        &targets[index],
                        index,
                        blocked_targets,
                        &format!("{statement}; {}: {reason}", pintail_probe::IN_PLACE_REFUSAL),
                        None,
                    )?;
                    continue;
                }
                if refuse_unless_statement_left(
                    pool,
                    &report.database,
                    metadata,
                    database_id,
                    targets,
                    index,
                    blocked_targets,
                    (statement, statement_position, stream_server),
                    &source,
                    every_column_tracked,
                )
                .await?
                {
                    continue;
                }
                let tracked = with_renamed_columns(&targets[index].source, &renames);
                // Storage-compatible type changes evolve in place; anything
                // else fails stabilization (or the store's segment re-read)
                // and quarantines for resync exactly like before. A change
                // that rewrites only the values meeting a condition comes
                // back with the condition, for the rows to answer.
                let (source, proofs) =
                    match pintail_probe::stabilize_source_table_given_rows(&tracked, source) {
                        Ok(stabilized) => stabilized,
                        Err(reason) => {
                            quarantine_schema_change(
                                metadata,
                                database_id,
                                &targets[index],
                                index,
                                blocked_targets,
                                &format!("{statement}; {reason}"),
                                None,
                            )?;
                            continue;
                        }
                    };
                // A table being copied, or already set aside, does not hold
                // the rows as this statement found them.
                let rows_as_of_statement =
                    !blocked_targets.contains(&index) && !snapshot_fences.contains_key(&index);
                if let Err(reason) =
                    narrowing::decide(&targets[index].store, &proofs, rows_as_of_statement)
                {
                    quarantine_schema_change(
                        metadata,
                        database_id,
                        &targets[index],
                        index,
                        blocked_targets,
                        &format!("{statement}; {}: {reason}", pintail_probe::IN_PLACE_REFUSAL),
                        None,
                    )?;
                    continue;
                }
                let version = next_schema_version(targets[index].store.schema().version())?;
                let schema = source.table_schema_with_version(version)?;
                let name = targets[index].source.name.clone();
                if let Err(error) = evolve_for_statement(
                    metadata,
                    database_id,
                    &name,
                    &mut targets[index].store,
                    &source.columns,
                    schema,
                    statement,
                    statement_position,
                )? {
                    quarantine_schema_change(
                        metadata,
                        database_id,
                        &targets[index],
                        index,
                        blocked_targets,
                        &format!("{statement}; {error}"),
                        Some(&source),
                    )?;
                    continue;
                }
                // The line that tells an operator the table was not
                // recopied, and on what evidence.
                for proof in &proofs {
                    pintail_log::log_info!(
                        "cdc column change adopted in place db={database_id} table={name} \
                         column={}: no stored value is one the change rewrites ({})",
                        proof.column,
                        proof.reason
                    );
                }
                targets[index].source = source;
                store_keys_and_count(metadata, database_id, &targets[index].source)?;
            }
            DdlAction::Alter {
                table,
                kind: AlterKind::IndexOnly,
            } => {
                let Some(index) = open_index(target_indexes, targets, mirrored, &table) else {
                    continue;
                };
                let Some(source) = find_source_table(&refreshed, mirrored, &table).cloned() else {
                    quarantine_schema_change(
                        metadata,
                        database_id,
                        &targets[index],
                        index,
                        blocked_targets,
                        statement,
                        None,
                    )?;
                    continue;
                };
                // A DROP INDEX is checked as the ALTER it is.
                let as_alter = ddl::index_drop_as_alter(statement);
                if refuse_unless_statement_left(
                    pool,
                    &report.database,
                    metadata,
                    database_id,
                    targets,
                    index,
                    blocked_targets,
                    (
                        as_alter.as_deref().unwrap_or(statement),
                        statement_position,
                        stream_server,
                    ),
                    &source,
                    every_column_tracked,
                )
                .await?
                {
                    continue;
                }
                // Indexes have no storage representation here; adopt the
                // refreshed key metadata (unique keys, reconciliation flag).
                // A changed key strategy fails stabilization and quarantines
                // like any other reshape.
                match pintail_probe::stabilize_source_table(&targets[index].source, source) {
                    Ok(source) => {
                        // A conversion re-describes text columns: their
                        // character set, collation and type. That is a new
                        // generation of the table, recorded as any other, or
                        // the next open reads the history's old description
                        // and decodes the new bytes with it.
                        let changed_columns = source.columns != targets[index].source.columns;
                        if changed_columns {
                            let version =
                                next_schema_version(targets[index].store.schema().version())?;
                            let schema = source.table_schema_with_version(version)?;
                            let name = targets[index].source.name.clone();
                            if let Err(error) = evolve_for_statement(
                                metadata,
                                database_id,
                                &name,
                                &mut targets[index].store,
                                &source.columns,
                                schema,
                                statement,
                                statement_position,
                            )? {
                                quarantine_schema_change(
                                    metadata,
                                    database_id,
                                    &targets[index],
                                    index,
                                    blocked_targets,
                                    &format!("{statement}; {error}"),
                                    Some(&source),
                                )?;
                                continue;
                            }
                        }
                        targets[index].source = source;
                        // A new table default with no column change writes
                        // no generation; the one there takes the new value,
                        // with the checkpoint that passes this statement. A
                        // crash before it leaves the old value, which the
                        // statement, read again, replaces.
                        if !changed_columns {
                            defer_table_default(
                                metadata,
                                database_id,
                                &targets[index].source.name,
                                statement,
                                deferred_settings,
                            )?;
                        }
                        let own = Own::Table(&targets[index].source);
                        store_live_probe(metadata, database_id, &probed, own)?;
                    }
                    Err(reason) => {
                        quarantine_schema_change(
                            metadata,
                            database_id,
                            &targets[index],
                            index,
                            blocked_targets,
                            &format!("{statement}; {reason}"),
                            None,
                        )?;
                    }
                }
            }
            DdlAction::Alter {
                table,
                kind: AlterKind::RequiresResnapshot,
            } => {
                if let Some(index) = open_index(target_indexes, targets, mirrored, &table) {
                    let source = find_source_table(&refreshed, mirrored, &table);
                    quarantine_schema_change(
                        metadata,
                        database_id,
                        &targets[index],
                        index,
                        blocked_targets,
                        &format!(
                            "{statement}; {}: the statement combines changes that are not \
                             adopted one by one",
                            pintail_probe::IN_PLACE_REFUSAL
                        ),
                        source,
                    )?;
                }
            }
            DdlAction::Truncate { table } => {
                let Some(index) = open_index(target_indexes, targets, mirrored, &table) else {
                    continue;
                };
                truncate_target(metadata, database_id, &mut targets[index], statement)?;
            }
            DdlAction::Drop { table } => {
                let Some(index) = open_index(target_indexes, targets, mirrored, &table) else {
                    let row = named_row(metadata, database_id, mirrored, &table)?;
                    // Set aside by this very statement in a run that died
                    // before the table made under its name was copied: that
                    // one is owed still.
                    let set_aside_here = row.as_ref().is_some_and(|row| {
                        row.orphaned_at.is_some() && row.last_error.as_deref() == Some(statement)
                    });
                    let followed = row.filter(is_followed);
                    if let Some(row) = &followed
                        && copied_since(metadata, database_id, row, place)?
                    {
                        continue;
                    }
                    if made_later(&queue, mirrored, &table) {
                        if set_aside_here || followed.is_some() {
                            owed.insert(in_any_case(&table));
                        }
                        // Set aside as an open one is, for the table that has
                        // the name next. One that waits is that already.
                        if let Some(row) = followed.filter(|row| row.orphaned_at.is_none()) {
                            retire_row(metadata, database_id, mirrored, &row.name, statement)?;
                            forget_missed_table(metadata, database_id, &row.name)?;
                        }
                    } else if let Some(row) = followed {
                        let root = options.new_table_root.as_deref();
                        forget_followed_name(
                            metadata,
                            database_id,
                            mirrored,
                            targets,
                            &row,
                            root,
                            statement,
                        )?;
                        forget_missed_table(metadata, database_id, &row.name)?;
                    }
                    continue;
                };
                let version = next_schema_version(targets[index].store.schema().version())?;
                record_target_schema(metadata, database_id, &targets[index], version, statement)?;
                let name = &targets[index].source.name;
                retire_row(metadata, database_id, mirrored, name, statement)?;
                forget_missed_table(metadata, database_id, &table)?;
                blocked_targets.insert(index);
                // The retained rows stay readable, but the name no longer
                // belongs to them: a CREATE or RENAME that reuses it later in
                // this run is a different table.
                target_indexes.remove(&in_any_case(&table));
                snapshot_fences.remove(&index);
                read_to.remove(&index);
                // Followed until this statement, which gives the name to
                // another table: that one is followed too.
                if made_later(&queue, mirrored, &table) {
                    owed.insert(in_any_case(&table));
                }
            }
            DdlAction::Create {
                table,
                if_not_exists,
            } => {
                if let Some(&index) = target_indexes.get(&in_any_case(&table)) {
                    // Or of a table in other letters: only one of the two can
                    // be mirrored, and it is the one that is.
                    if mirrored.same(&targets[index].source.name, &table) {
                        owe_unfinished_copy(
                            metadata,
                            database_id,
                            targets,
                            index,
                            blocked_targets,
                        )?;
                    }
                    continue;
                }
                if mirrored.tells_case_apart()
                    && metadata.tables(database_id)?.iter().any(|row| {
                        row.orphaned_at.is_none()
                            && row.name != table
                            && same_in_any_case(&row.name, &table)
                    })
                {
                    continue;
                }
                let row = named_row(metadata, database_id, mirrored, &table)?;
                if let Some(row) = row.filter(|row| row.orphaned_at.is_none()) {
                    if row.copy_complete && copied_since(metadata, database_id, &row, place)? {
                        // Copied after this statement: these are the rows the
                        // table has. What is behind the copy passes it, and
                        // what comes after it is taken in from here on.
                        let source = find_source_table(&refreshed, mirrored, &table);
                        if let Some(source) = source {
                            let root = new_table_root(options, targets)?;
                            open_copied_table(
                                metadata,
                                (metadata_path, &root),
                                database_id,
                                source,
                                targets,
                                target_indexes,
                                [&mut *snapshot_fences, &mut *read_to],
                                place.kind,
                                &probed,
                            )?;
                        }
                        continue;
                    }
                    // It may be the table that is there already, and that is
                    // copied in its own time.
                    if if_not_exists {
                        continue;
                    }
                }
                if !owed.contains(&in_any_case(&table))
                    && given_to_a_table_not_followed(
                        metadata,
                        database_id,
                        mirrored,
                        targets,
                        (&table, if_not_exists),
                        options,
                        statement,
                    )?
                {
                    continue;
                }
                // The probe reads the source as it is now, not as it was at
                // this event. A table created and then dropped or renamed
                // before this cycle replayed its CREATE is absent, and there
                // is nothing to mirror under this name: its row events are
                // for an untracked table, and a later rename reaches this arm
                // again under the name that does exist. Failing here instead
                // left the checkpoint before the CREATE, so every cycle
                // replayed it and failed the same way.
                let Some(source) = find_source_table(&refreshed, mirrored, &table).cloned() else {
                    // Followed all the same, whatever it is called by now:
                    // the RENAME still to be read looks for the row, and a
                    // DROP removes it. A row that is there already is of a
                    // copy that was refused, by this run or by one that ended
                    // there. Nor need there be such a statement: the source
                    // shows no table of a name another one is replacing just
                    // then. A later probe that shows it brings it in by its
                    // row.
                    let now = Utc::now().to_rfc3339();
                    let row = followed_row(metadata, database_id, mirrored, &table)?;
                    if let Some(row) = row {
                        if row.orphaned_at.is_none() && !row.copy_complete {
                            retire_row(
                                metadata,
                                database_id,
                                mirrored,
                                &row.name,
                                SOURCE_LACKS_TABLE,
                            )?;
                        }
                    } else {
                        metadata.follow_name(database_id, &table, &now)?;
                    }
                    continue;
                };
                let table = source.name.clone();
                let root = new_table_root(options, targets)?;
                supersede_generation(
                    metadata,
                    database_id,
                    &root,
                    targets,
                    target_indexes,
                    &table,
                    true,
                )?;
                let directory = new_table_directory(&root, &table);
                let mut store = match TableStore::open(
                    &directory,
                    source.table_schema()?,
                    StoreOptions::default(),
                ) {
                    Ok(store) => store,
                    // Files under the name that cannot take the new table's
                    // shape belong to a generation nothing marked as dropped
                    // - a table dropped while it was being recopied, whose
                    // DROP no stream saw. The CREATE is proof they are stale.
                    Err(error) if superseded_layout(&error) => {
                        supersede_generation(
                            metadata,
                            database_id,
                            &root,
                            targets,
                            target_indexes,
                            &table,
                            false,
                        )?;
                        TableStore::open(
                            directory,
                            source.table_schema()?,
                            StoreOptions::default(),
                        )?
                    }
                    Err(error) => return Err(error.into()),
                };
                // A cycle cancelled, or a process killed, during this copy
                // left rows and a journal of them, and this CREATE is read
                // again. Going on from those would keep every row the source
                // has changed since under a fence that hides the changes.
                store.reset_for_resnapshot()?;
                metadata.upsert_snapshot_table(database_id, &source.name, None, None)?;
                metadata.begin_table_resnapshot(database_id, &source.name)?;
                let snapshot_target = SnapshotTarget::new(source.clone(), store)?;
                let snapshot = match run_snapshot(
                    pool,
                    metadata_path,
                    database_id,
                    &refreshed,
                    vec![snapshot_target],
                    SnapshotOptions {
                        completed_by_caller: true,
                        ..options.resnapshot_options.clone()
                    },
                )
                .await
                {
                    Ok(snapshot) => snapshot,
                    // Changed between the probe and the copy, as when a
                    // migration makes a table and alters it at once. Copied
                    // again from what it is now, by this same arm; the
                    // statement still ahead is behind that copy's fence. Not
                    // for ever: the stream waits here.
                    Err(SnapshotError::EveryTableFailed { changed: true, .. })
                        if refused.get(&in_any_case(&table)).copied().unwrap_or(0) + 1
                            < COPIES_OF_A_NEW_TABLE =>
                    {
                        *refused.entry(in_any_case(&table)).or_default() += 1;
                        let tracked = target_indexes.values().copied().collect();
                        remove_generation_files(&root, targets, &tracked, &table)?;
                        // All of them, though the stream waits for it: another
                        // table can have gained a foreign key to this one, and
                        // the rows a cascade took there before the new copy
                        // are looked for by the keys known from here.
                        let begun = ProbeStart::now(metadata, database_id)?;
                        let shapes =
                            probe_shapes(pool, database_id, &report.database, known.clone())
                                .await?;
                        probed = begun.found_beside(&known, shapes);
                        refreshed = probed.report.clone();
                        queue.push_front(DdlAction::Create {
                            table,
                            if_not_exists,
                        });
                        continue;
                    }
                    // A lock the copy could not take, or a source busy enough
                    // to refuse it, belongs to this table alone. Returning it
                    // left the checkpoint before the CREATE, so every cycle
                    // re-ran the copy and failed every table with it. The
                    // table is recorded as awaiting its copy instead, and the
                    // stream moves past the CREATE: its row events are
                    // skipped until the repair copies it.
                    Err(error) => {
                        let reason = format!("its first copy failed: {error}");
                        let key_json = serde_json::to_string(&source.key.columns)
                            .map_err(|error| CdcError::Ddl(error.to_string()))?;
                        metadata.upsert_snapshot_table(
                            database_id,
                            &source.name,
                            Some(&key_json),
                            Some(&key_json),
                        )?;
                        metadata.fail_table_copy(database_id, &source.name, &reason, true)?;
                        store_live_probe(metadata, database_id, &probed, Own::Table(&source))?;
                        pintail_log::report!(
                            pintail_log::ERROR,
                            "schema.quarantine",
                            database = database_id, table = &source.name;
                            "table quarantined db={database_id} table={}: {reason}",
                            source.name
                        );
                        continue;
                    }
                };
                let target = snapshot.targets.into_iter().next().ok_or_else(|| {
                    CdcError::Ddl("new-table snapshot returned no target".to_owned())
                })?;
                let source = target.source().clone();
                let target = CdcTarget::new(source, target.into_store())?;
                let index = targets.len();
                targets.push(target);
                target_indexes.insert(in_any_case(&table), index);
                // Stored by the copy itself, before it read a row. The stream
                // has yet to read what the source did meanwhile.
                load_copy_marks(
                    metadata,
                    database_id,
                    &table,
                    index,
                    place.kind,
                    [&mut *snapshot_fences, &mut *read_to],
                )?;
                recovery_point("cdc.create.after_copy")?;
                // The children of a new table can be older than it, and what
                // it deleted before this copy is behind the fence.
                pintail_poll::settle_cascades(
                    metadata,
                    database_id,
                    &refreshed,
                    &[targets[index].source.name.clone()],
                    copy_place(&snapshot.captured_position).as_deref(),
                )
                .map_err(|error| CdcError::Ddl(error.to_string()))?;
                record_target_schema(metadata, database_id, &targets[index], 1, statement)?;
                // Its default, read after the copy, carries the log end read
                // with it, as every copy's does; a mark left by a table of
                // the same name before it does not describe this one.
                metadata.forget_generation_marks(database_id, &table)?;
                record_table_charset(pool, metadata, database_id, &refreshed.database, &table)
                    .await?;
                // Whole once it is fenced and described, and listed only
                // then: a run that dies before the list below reads the
                // CREATE again and copies the table anew, where one listed
                // unfinished would be followed as it is.
                metadata.finish_table_resnapshot(
                    database_id,
                    &targets[index].source.name,
                    "streaming",
                )?;
                // The stored probe report is the table inventory for both the
                // supervisor's next cycle and the query engine's catalog;
                // without this refresh the auto-included table vanishes from
                // both once this runner invocation ends.
                let own = Own::Table(&targets[index].source);
                store_live_probe(metadata, database_id, &probed, own)?;
                // Parents the source deleted before the copy are not in it,
                // and their deletes lie behind its fence.
                let children = children_of(targets, &table);
                metadata.queue_cascade_sweep(database_id, &table, children)?;
            }
        }
    }
    if !left.is_empty() {
        // Every new name has its row, and its copy or the note that it owes
        // one. Read again from here on, the renames are done.
        metadata.note_table_rename(database_id, &format!("{statement_name}#{renames}"))?;
        recovery_point("cdc.rename.before_the_old_names_go")?;
    }
    for name in left {
        let root = options.new_table_root.as_deref();
        drop_table(metadata, database_id, mirrored, targets, &name, root, false)?;
    }
    Ok(())
}

/// Whether a statement needs to know what the source's tables look like. The
/// stream waits for the answer, and what empties or drops a table, concerns
/// one that is not mirrored, or creates one that is there already does not.
fn takes_a_look(
    metadata: &MetaStore,
    database_id: &str,
    mirrored: Database<'_>,
    target_indexes: &BTreeMap<String, usize>,
    options: &CdcOptions,
    actions: &[DdlAction],
) -> Result<bool, CdcError> {
    // A statement with more than one part can open, drop or rename what
    // another part of it is about.
    let alone = actions.len() == 1;
    for action in actions {
        let looks = match action {
            DdlAction::Truncate { .. }
            | DdlAction::Drop { .. }
            | DdlAction::DropDatabase
            | DdlAction::Alter {
                kind: AlterKind::RequiresResnapshot | AlterKind::CopyAfterRename,
                ..
            } => false,
            DdlAction::Alter {
                kind: AlterKind::RenameTable { .. },
                ..
            } => true,
            DdlAction::Alter { table, .. } => {
                !alone || target_indexes.contains_key(&in_any_case(table))
            }
            DdlAction::Create { table, .. } => {
                let taken_in = options.auto_include_new_tables && new_table_matches(table, options);
                !alone
                    || !target_indexes.contains_key(&in_any_case(table))
                        && (taken_in
                            || named_row(metadata, database_id, mirrored, table)?.is_some())
            }
        };
        if looks {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The followed tables a statement is not about, as the stored probe `report`
/// has them. Their columns and keys are not read again for it: only their own
/// statements change those, and the stream reads each. What a probe shows of
/// one is even too new where such a statement is still ahead.
///
/// Not one that is held or waits for a copy, and not one whose statement the
/// report does not know yet.
fn tables_beside(
    report: &ProbeReport,
    targets: &[CdcTarget],
    target_indexes: &BTreeMap<String, usize>,
    blocked_targets: &BTreeSet<usize>,
    actions: &[DdlAction],
) -> Vec<SourceTable> {
    let mut named = BTreeSet::new();
    for action in actions {
        match action {
            DdlAction::Alter { table, kind } => {
                named.insert(in_any_case(table));
                if let AlterKind::RenameTable { new_name } = kind {
                    named.insert(in_any_case(new_name));
                }
            }
            DdlAction::Truncate { table }
            | DdlAction::Drop { table }
            | DdlAction::Create { table, .. } => {
                named.insert(in_any_case(table));
            }
            DdlAction::DropDatabase => return Vec::new(),
        }
    }
    let beside = report.tables.iter().filter(|shown| {
        let name = in_any_case(&shown.name);
        let open = target_indexes.get(&name);
        open.is_some_and(|index| {
            let open = &targets[*index].source;
            !named.contains(&name)
                && !blocked_targets.contains(index)
                && shown.name == open.name
                && inventory::is_as_shown(shown, open)
        })
    });
    beside.cloned().collect()
}

const fn renames_a_table(action: &DdlAction) -> bool {
    matches!(
        action,
        DdlAction::Alter {
            kind: AlterKind::RenameTable { .. },
            ..
        }
    )
}

/// Moves the tracked table `index` to `new_name`: its rows in the control
/// plane, then its files.
#[allow(clippy::too_many_arguments)]
fn follow_rename(
    metadata: &mut MetaStore,
    database_id: &str,
    mirrored: Database<'_>,
    targets: &mut [CdcTarget],
    target_indexes: &mut BTreeMap<String, usize>,
    blocked_targets: &mut BTreeSet<usize>,
    index: usize,
    new_name: &str,
    statement: &str,
    step: &str,
    probed: &TakenProbe,
    (statement_position, stream_server): (&str, Option<&str>),
    old_name_followed: bool,
) -> Result<(), CdcError> {
    // A default read under today's names, before this rename was read, may
    // be the other table's: it moves with the table only if it counts here.
    let old = &targets[index].source.name;
    if let Some(mark) = metadata.generation_mark(database_id, old, GenerationMark::TableCharset)?
        && table_default_as_of(&mark, statement_position, stream_server).is_none()
    {
        metadata.delete_setting(&GenerationMark::TableCharset.key(database_id, old))?;
    }
    let root = targets[index]
        .store
        .directory()
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| CdcError::Ddl("table directory has no parent".to_owned()))?;
    // A dropped table still holding the new name gives it up: its files, then
    // everything the control plane has of it at once. It is still marked as
    // dropped if the process dies in between, and found again. A name that
    // only waits for its table has neither: the rename below takes its row.
    // Whatever its letters: only one table of the name can be followed.
    let tracked = target_indexes.values().copied().collect();
    clear_retired(
        metadata,
        database_id,
        &root,
        targets,
        &tracked,
        new_name,
        |row| mirrored.same(&row.name, new_name) && waits_for_its_table(row) && !row.copy_complete,
    )?;
    let old_name = std::mem::replace(&mut targets[index].source.name, new_name.to_owned());
    target_indexes.remove(&in_any_case(&old_name));
    target_indexes.insert(in_any_case(new_name), index);
    let renamed = &targets[index].source;
    let inventory = || {
        Ok(inventory::probe_json_after_rename(
            metadata,
            database_id,
            probed,
            &old_name,
            renamed,
        )?)
    };
    // The rows first, then the directory. Until it has moved the table is
    // set aside: a crash between the two leaves files under a name nobody
    // looks at, and the new name would open empty.
    let standing = metadata.rename_table(
        database_id,
        &old_name,
        new_name,
        &TableRename {
            step,
            probe_json: &inventory,
            old_name_followed,
            tells_case_apart: mirrored.tells_case_apart(),
            now: &Utc::now().to_rfc3339(),
        },
    )?;
    recovery_point("cdc.rename.after_metadata")?;
    let directory = pintail_store::table_directory(&root, new_name);
    if let Err(error) = targets[index].store.rename_directory(&directory) {
        return quarantine_schema_change(
            metadata,
            database_id,
            &targets[index],
            index,
            blocked_targets,
            &format!("{statement}; {error}"),
            None,
        );
    }
    metadata.finish_table_rename(database_id, new_name, &standing)?;
    recovery_point("cdc.rename.after_directory")
}

/// Removes a table whose name the source gave away, and whose rows another
/// name's copy already holds.
#[allow(clippy::too_many_arguments)]
fn retire_table(
    metadata: &MetaStore,
    database_id: &str,
    mirrored: Database<'_>,
    targets: &mut [CdcTarget],
    target_indexes: &mut BTreeMap<String, usize>,
    blocked_targets: &mut BTreeSet<usize>,
    [snapshot_fences, read_to]: [&mut Fences; 2],
    index: usize,
    name_followed: bool,
) -> Result<(), CdcError> {
    let name = targets[index].source.name.clone();
    blocked_targets.insert(index);
    target_indexes.remove(&in_any_case(&name));
    snapshot_fences.remove(&index);
    read_to.remove(&index);
    drop_table(
        metadata,
        database_id,
        mirrored,
        targets,
        &name,
        None,
        name_followed,
    )?;
    // Gone from the stored probe as well, as a table a DROP took is.
    forget_missed_table(metadata, database_id, &name)
}

/// Whether a later action of the statement puts a table under `name`: one
/// it makes or renames in from another database, or one of this database it
/// renames onto the name, as an online schema change's swap does.
fn made_later(queue: &VecDeque<DdlAction>, mirrored: Database<'_>, name: &str) -> bool {
    queue.iter().any(|next| match next {
        DdlAction::Create { table, .. } => mirrored.same(table, name),
        DdlAction::Alter {
            kind: AlterKind::RenameTable { new_name },
            ..
        } => mirrored.same(new_name, name),
        _ => false,
    })
}

/// The row of the table `name`: the one spelled so, or else, on a server
/// where it is the same table, in whatever letters.
fn named_row(
    metadata: &MetaStore,
    database_id: &str,
    mirrored: Database<'_>,
    name: &str,
) -> Result<Option<TableRecord>, CdcError> {
    Ok(metadata
        .tables(database_id)?
        .into_iter()
        .filter(|row| mirrored.same(&row.name, name))
        .min_by_key(|row| row.name != name))
}

/// The row that says `name` is followed: whatever table has the name at this
/// place in the log is mirrored, and goes on being so under the names it is
/// given, whatever the settings say of tables that are new.
///
/// It is a live one - of a table that is mirrored, or owed a copy - or one
/// that waits for its table. Nothing else remembers it. So a statement that
/// moves a followed table notes the new name before it gives up the old one,
/// one that puts another table under a followed name leaves a row that waits.
/// It ends with the `DROP` of the table, or where the log gives the name to a
/// table that is not followed: whatever waited under it was gone before.
fn followed_row(
    metadata: &MetaStore,
    database_id: &str,
    mirrored: Database<'_>,
    name: &str,
) -> Result<Option<TableRecord>, CdcError> {
    Ok(named_row(metadata, database_id, mirrored, name)?.filter(is_followed))
}

/// See [`followed_row`].
fn is_followed(row: &TableRecord) -> bool {
    waits_for_its_table(row) || row.orphaned_at.is_none()
}

/// Whether the table of this row, which is not open, had its copy begun after
/// the statement at `place`: it is whatever had the name by then, and the
/// statement says nothing of it. The copy need not be whole. One that is still
/// owed is of that later table as well.
fn copied_since(
    metadata: &MetaStore,
    database_id: &str,
    row: &TableRecord,
    place: &EventPlace<'_>,
) -> Result<bool, CdcError> {
    Ok(row.orphaned_at.is_none()
        && metadata
            .copy_mark(CopyMark::Holds, database_id, &row.name)?
            .is_some_and(|mark| Fence::new(mark, place.kind).holds(place)))
}

/// Whether the source did not have the table of this followed name when it
/// was asked: it is called otherwise by then, or gone, and a statement still
/// to be read says which.
fn waits_for_its_table(row: &TableRecord) -> bool {
    row.orphaned_at.is_some() && row.last_error.as_deref() == Some(SOURCE_LACKS_TABLE)
}

/// Marks the row `name` as retired, with the reason: that row alone where the
/// server tells names in other letters apart.
fn retire_row(
    metadata: &MetaStore,
    database_id: &str,
    mirrored: Database<'_>,
    name: &str,
    reason: &str,
) -> Result<(), CdcError> {
    let now = Utc::now().to_rfc3339();
    if mirrored.tells_case_apart() {
        metadata.mark_table_orphaned_as_spelled(database_id, name, reason, &now)?;
    } else {
        metadata.mark_table_orphaned(database_id, name, reason, &now)?;
    }
    Ok(())
}

/// Where the tables lie that the stream makes.
fn new_table_root(options: &CdcOptions, targets: &[CdcTarget]) -> Result<PathBuf, CdcError> {
    options
        .new_table_root
        .clone()
        .or_else(|| {
            targets
                .first()
                .and_then(|target| target.store.directory().parent())
                .map(Path::to_path_buf)
        })
        .ok_or_else(|| {
            CdcError::Ddl("auto-including a table requires a target storage root".to_owned())
        })
}

/// Takes the marks of a table's copy as those of the open table `index`.
fn load_copy_marks(
    metadata: &MetaStore,
    database_id: &str,
    table: &str,
    index: usize,
    kind: PositionKind,
    [snapshot_fences, read_to]: [&mut Fences; 2],
) -> Result<(), CdcError> {
    for (mark, marks) in [
        (CopyMark::Holds, snapshot_fences),
        (CopyMark::ReadTo, read_to),
    ] {
        if let Some(stored) = metadata.copy_mark(mark, database_id, table)? {
            marks.insert(index, Fence::new(stored, kind));
        }
    }
    Ok(())
}

/// Opens a table that has a whole copy and that this run did not open, and
/// lists it. One whose files do not open is owed a copy.
#[allow(clippy::too_many_arguments)]
fn open_copied_table(
    metadata: &MetaStore,
    (metadata_path, root): (&Path, &Path),
    database_id: &str,
    source: &SourceTable,
    targets: &mut Vec<CdcTarget>,
    target_indexes: &mut BTreeMap<String, usize>,
    marks: [&mut Fences; 2],
    kind: PositionKind,
    probed: &TakenProbe,
) -> Result<(), CdcError> {
    let name = &source.name;
    let opened = CdcTarget::open_tracked(
        metadata_path,
        database_id,
        source.clone(),
        new_table_directory(root, name),
        StoreOptions::default(),
    );
    let target = match opened {
        Ok(target) => target,
        Err(CdcError::Store(error)) if superseded_layout(&error) => {
            let reason = format!("its stored files no longer match its schema: {error}");
            metadata.mark_table_needs_resync(database_id, name, &reason)?;
            return Ok(());
        }
        Err(CdcError::InvalidConfiguration(reason)) => {
            metadata.mark_table_needs_resync(database_id, name, &reason)?;
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let index = targets.len();
    targets.push(target);
    target_indexes.insert(in_any_case(name), index);
    load_copy_marks(metadata, database_id, name, index, kind, marks)?;
    let own = Own::Table(&targets[index].source);
    store_live_probe(metadata, database_id, probed, own)
}

/// Whether a statement gives the name to a new table that is not mirrored: the
/// settings do not take it in, and no row that is live says it is followed.
///
/// The name was free then. A table that waited under it is gone, by a statement
/// this stream did not read: a copy of the whole database, or a log that was
/// purged, passed it. What is kept of it stays, and its name says nothing of
/// the new table. Not so an `IF NOT EXISTS`, which can have found it there.
fn given_to_a_table_not_followed(
    metadata: &MetaStore,
    database_id: &str,
    mirrored: Database<'_>,
    targets: &[CdcTarget],
    (table, if_not_exists): (&str, bool),
    options: &CdcOptions,
    statement: &str,
) -> Result<bool, CdcError> {
    if options.auto_include_new_tables && new_table_matches(table, options) {
        return Ok(false);
    }
    let row = named_row(metadata, database_id, mirrored, table)?;
    if row.as_ref().is_some_and(|row| row.orphaned_at.is_none()) {
        return Ok(false);
    }
    if let Some(row) = row.filter(waits_for_its_table)
        && !if_not_exists
    {
        let root = options.new_table_root.as_deref();
        forget_followed_name(
            metadata,
            database_id,
            mirrored,
            targets,
            &row,
            root,
            statement,
        )?;
    }
    Ok(true)
}

/// Ends the following of a name whose table was dropped. The row goes if the
/// table was gone before it could be copied. One that has files keeps both,
/// as a dropped table does: its rows are there to be read.
fn forget_followed_name(
    metadata: &MetaStore,
    database_id: &str,
    mirrored: Database<'_>,
    targets: &[CdcTarget],
    row: &TableRecord,
    root: Option<&Path>,
    statement: &str,
) -> Result<(), CdcError> {
    let root = root.or_else(|| {
        targets
            .first()
            .and_then(|target| target.store.directory().parent())
    });
    let no_files = root.is_some_and(|root| !new_table_directory(root, &row.name).exists());
    if no_files && !row.copy_complete {
        metadata.remove_table(database_id, &row.name)?;
    } else {
        retire_row(metadata, database_id, mirrored, &row.name, statement)?;
    }
    Ok(())
}

/// Why a row is retired that is removed next, its name having gone to a table
/// that is mirrored under another.
const RENAMED_AWAY: &str = "the source renamed this table";

/// Removes a table's files, then everything the control plane holds of it.
/// Marked as dropped before that, so a crash in between leaves a dropped
/// table, never a live one without its files. With `name_followed` the name
/// goes on being followed, for the table that has it next.
fn drop_table(
    metadata: &MetaStore,
    database_id: &str,
    mirrored: Database<'_>,
    targets: &mut [CdcTarget],
    name: &str,
    root: Option<&Path>,
    name_followed: bool,
) -> Result<(), CdcError> {
    // Where an open table lies, or else where the stream makes new ones. A
    // stream with neither has no files of the table to remove: failing here
    // failed every cycle at the same statement, for good.
    let root = targets
        .iter()
        .find_map(|target| target.store.directory().parent().map(Path::to_path_buf))
        .or_else(|| root.map(Path::to_path_buf));
    let now = Utc::now().to_rfc3339();
    let reason = if name_followed {
        SOURCE_LACKS_TABLE
    } else {
        RENAMED_AWAY
    };
    retire_row(metadata, database_id, mirrored, name, reason)?;
    if let Some(root) = root {
        remove_generation_files(&root, targets, &BTreeSet::new(), name)?;
    } else {
        // No open table and no root for new ones says where the data
        // directory keeps tables: its files stay, and the line says under
        // which name there.
        pintail_log::log_info!(
            "cdc table dropped db={database_id} table={name}: no open table says where the \
             tables are kept, so its files stay in the tables directory under {}",
            pintail_store::table_directory(Path::new(""), name).display()
        );
    }
    if name_followed {
        metadata.remove_table_following_its_name(database_id, name, &now)?;
    } else {
        metadata.remove_table(database_id, name)?;
    }
    Ok(())
}

/// Children of `table` watch it under `new_name` too. At the source the
/// foreign key itself moves, but what is known of it here comes from a probe
/// that can be from after the statement, or from between two of its renames
/// when it is read again: moved once more, it would name the wrong parent. A
/// name too many costs nothing: the pass over a child looks only for the
/// parents its foreign keys name.
fn watch_renamed_parent(targets: &mut [CdcTarget], table: &str, new_name: &str) {
    for target in targets {
        let renamed = target
            .source
            .foreign_keys
            .iter()
            .filter(|key| same_in_any_case(&key.referenced_table, table))
            .map(|key| pintail_probe::SourceForeignKey {
                referenced_table: new_name.to_owned(),
                ..key.clone()
            })
            .collect::<Vec<_>>();
        for key in renamed {
            if !target.source.foreign_keys.contains(&key) {
                target.source.foreign_keys.push(key);
            }
        }
    }
}

/// The other tables whose rows cascade from `parent`, as far as is known.
fn children_of(targets: &[CdcTarget], parent: &str) -> Vec<String> {
    targets
        .iter()
        .map(|target| &target.source)
        .filter(|child| !same_in_any_case(&child.name, parent) && cascades_from(child, parent))
        .map(|child| child.name.clone())
        .collect()
}

/// Sets a table aside until it is copied again, and answers nobody from it
/// until then: what it holds is not an older state of the table, but no
/// state of it.
fn owe_copy(
    metadata: &MetaStore,
    database_id: &str,
    name: &str,
    index: usize,
    blocked_targets: &mut BTreeSet<usize>,
    reason: &str,
) -> Result<(), CdcError> {
    metadata.fail_table_copy(database_id, name, reason, true)?;
    blocked_targets.insert(index);
    pintail_log::report!(
        pintail_log::ERROR,
        "schema.quarantine",
        database = database_id, table = name;
        "table quarantined db={database_id} table={name}: {reason}"
    );
    Ok(())
}

/// Sets a table aside that is followed though the copy the stream made of it
/// was cut short: a probe stored since lists it. Its fence stands from the
/// first row, so the half would pass over the rows it does not have.
fn owe_unfinished_copy(
    metadata: &MetaStore,
    database_id: &str,
    targets: &[CdcTarget],
    index: usize,
    blocked_targets: &mut BTreeSet<usize>,
) -> Result<(), CdcError> {
    let name = &targets[index].source.name;
    if blocked_targets.contains(&index)
        || !metadata
            .tables_without_complete_copy(database_id)?
            .contains(name)
    {
        return Ok(());
    }
    let reason = "its first copy was cut short";
    owe_copy(metadata, database_id, name, index, blocked_targets, reason)
}

/// Flags the tables whose fence cannot be placed in the source's log, for
/// the reason `lost` gives. A copy whose place is not known neither takes
/// the stream's changes nor passes them over: it is made again.
fn recopy_where_the_fence_is_lost(
    metadata: &MetaStore,
    database_id: &str,
    targets: &[CdcTarget],
    mark: CopyMark,
    fences: &mut Fences,
    blocked_targets: &mut BTreeSet<usize>,
    lost: impl Fn(&Fence) -> Option<String>,
) -> Result<(), CdcError> {
    let reasons = fences
        .iter()
        .filter_map(|(&index, fence)| lost(fence).map(|reason| (index, reason)))
        .collect::<Vec<_>>();
    for (index, reason) in reasons {
        let name = &targets[index].source.name;
        owe_copy(metadata, database_id, name, index, blocked_targets, &reason)?;
        metadata.clear_copy_mark(mark, database_id, name)?;
        fences.remove(&index);
    }
    Ok(())
}

/// Settings key persisting a mid-stream snapshot fence across runner cycles.
///
/// Public because a single-table resnapshot is performed outside this crate
/// and must record its fence under the same key the stream reads, or the
/// events it just copied replay over it.
#[must_use]
pub fn snapshot_fence_key(database_id: &str, table: &str) -> String {
    format!("cdc_snapshot_fence:{database_id}:{table}")
}

/// The open table `name`. Of two whose names differ only in case at most one
/// is open, and where the server tells them apart a statement about the other
/// is not about it.
fn open_index(
    target_indexes: &BTreeMap<String, usize>,
    targets: &[CdcTarget],
    mirrored: Database<'_>,
    name: &str,
) -> Option<usize> {
    let index = *target_indexes.get(&in_any_case(name))?;
    mirrored
        .same(&targets[index].source.name, name)
        .then_some(index)
}

fn find_source_table<'a>(
    report: &'a ProbeReport,
    mirrored: Database<'_>,
    table: &str,
) -> Option<&'a SourceTable> {
    report
        .tables
        .iter()
        .filter(|source| mirrored.same(&source.name, table))
        .min_by_key(|source| source.name != table)
}

/// Whether a statement names a table, ignoring case and any quoting around
/// it.
///
/// Used only when a statement could not be parsed, to decide which tracked
/// tables to quarantine. It errs toward saying yes: a name appearing in a
/// comment or a value quarantines a table that did not change, which costs a
/// resync, where missing one would leave the replica disagreeing with its
/// source and nobody the wiser.
/// The table a `CREATE TABLE` statement creates in `database`, read from the
/// statement's head without parsing the rest - for a CREATE the parser
/// rejects. `None` for any other statement, a temporary table (which row
/// events never carry), or a table in another schema. And whether it is an
/// `IF NOT EXISTS`.
fn created_table(statement: &str, database: Database<'_>, session: &str) -> Option<(String, bool)> {
    let tokens = head::Tokens::of(statement);
    if let Some(statement) = tokens.after_set_statement(statement) {
        return created_table(statement, database, session);
    }
    let head = tokens.head();
    if head.verb != "CREATE" || head.object != "TABLE" || head.temporary {
        return None;
    }
    head.names
        .first()
        .filter(|name| name.in_database(database, session) && !name.table.is_empty())
        .map(|name| (name.table.clone(), head.if_not_exists))
}

fn statement_names_table(statement: &str, mirrored: Database<'_>, table: &str) -> bool {
    !table.is_empty() && head::Tokens::of(statement).mentions(mirrored, table)
}

/// The tracked table with each `(old name, new name)` pair applied to its
/// columns and its key: the schema as a rename statement left it.
fn with_renamed_columns(source: &SourceTable, renames: &[(String, String)]) -> SourceTable {
    // The renames of one statement happen at once: `a TO b, b TO a` swaps
    // the two names, so each column is matched by the name it had before
    // the statement, never by one an earlier pair just gave it.
    let new_name_of = |name: &str| {
        renames
            .iter()
            .find(|(old_name, _)| old_name.eq_ignore_ascii_case(name))
            .map(|(_, new_name)| new_name.clone())
    };
    let mut table = source.clone();
    for column in &mut table.columns {
        if let Some(new_name) = new_name_of(&column.name) {
            column.name = new_name;
        }
    }
    for key in &mut table.key.columns {
        if let Some(new_name) = new_name_of(key) {
            *key = new_name;
        }
    }
    table
}

/// Why renaming these columns in place is refused because one of them
/// identifies rows or is indexed: the stored description of the table
/// names its keys, unique keys, indexes and foreign keys by column, and a
/// rename adopted here would leave those names behind. The table is copied
/// again instead, which describes it afresh.
fn renamed_key_column(tracked: &SourceTable, renames: &[(String, String)]) -> Option<String> {
    let named = |columns: &[String], name: &str| {
        columns
            .iter()
            .any(|column| column.eq_ignore_ascii_case(name))
    };
    renames.iter().find_map(|(old_name, _)| {
        let indexed = named(&tracked.key.columns, old_name)
            || tracked.unique_keys.iter().any(|key| named(key, old_name))
            || tracked
                .foreign_keys
                .iter()
                .any(|key| named(&key.columns, old_name))
            || tracked
                .secondary_indexes
                .iter()
                .any(|index| named(&index.columns, old_name));
        indexed.then(|| {
            format!(
                "column {old_name} is part of a key or an index, whose recorded description \
                 would keep its old name"
            )
        })
    })
}

/// The table default a statement sets without writing a schema
/// generation, as a setting for the checkpoint that passes the statement.
/// A crash before that checkpoint leaves the old value, which the statement,
/// read again, replaces; nothing reads a default no checkpoint reached.
fn defer_table_default(
    metadata: &MetaStore,
    database_id: &str,
    table: &str,
    statement: &str,
    deferred_settings: &mut Vec<(String, String)>,
) -> Result<(), CdcError> {
    match ddl::table_default_charset(statement) {
        ddl::TableDefault::Unchanged => {}
        // No generation yet - the hand-over after a first copy: a default
        // the copy staged no longer holds. The stream marks the table again
        // once it has a generation.
        _ if metadata.schema_history(database_id, table)?.is_empty() => {
            metadata.delete_setting(&first_generation_charset_key(database_id, table))?;
        }
        ddl::TableDefault::Set(charset) => {
            if let Some(entry) = metadata.stamped_generation_mark(
                database_id,
                table,
                GenerationMark::TableCharset,
                &charset,
            )? {
                deferred_settings.push(entry);
            }
        }
        // A default set in a way not read here: the mark goes, as of the
        // same checkpoint, and the next text column declared without a set
        // is copied rather than judged.
        ddl::TableDefault::Unknown => deferred_settings.push((
            GenerationMark::TableCharset.key(database_id, table),
            "unread".to_owned(),
        )),
    }
    Ok(())
}

/// Records a copied table's default character set at the source with its
/// latest schema generation. A path that copies a table calls it once the
/// copy and its generation are recorded; until then the table's text
/// redeclarations are copied rather than judged.
///
/// The default is read after the copy, so it may already reflect a
/// statement the stream has yet to read. The end of the source's log, read
/// after it, bounds such statements: the mark counts only for statements
/// past that end (see [`table_default_as_of`]), and none at all when the end
/// cannot be read.
///
/// # Errors
///
/// Returns an error when the mark cannot be written.
pub async fn record_table_charset(
    pool: &Pool,
    metadata: &MetaStore,
    database_id: &str,
    database: &str,
    table: &str,
) -> Result<(), CdcError> {
    // The default, the server and its log end, on one connection: behind
    // one address with several servers, three reads could reach three.
    let asked = async {
        let mut connection = pintail_probe::connect(pool).await.ok()?;
        let charset = table_charset_on(&mut connection, database, table).await?;
        Some((charset, mark_end_on(&mut connection).await?))
    };
    // One that says nothing for this long is as one that cannot say.
    let said = tokio::time::timeout(ANSWERS_WITHIN, asked).await;
    let Some((charset, end)) = said.ok().flatten() else {
        return Ok(());
    };
    // A mark counts only beside the record that the marks follow the
    // stream; written first, so that it never vouches for older ones.
    metadata.follow_generation_marks(database_id)?;
    record_copied_table_charset(
        metadata,
        database_id,
        table,
        &format!("{charset}{READ_BEFORE}{end}"),
    )
}

/// The end of the source's log as a mark carries it: the server that wrote
/// it, then the position, both read on `connection`. `None` when either
/// cannot be read.
async fn mark_end_on(connection: &mut mysql_async::Conn) -> Option<String> {
    let server = connection_identity(connection).await?;
    let end = log_end_on(connection).await?;
    Some(format!("{server} {}:{}", end.file, end.pos))
}

/// The server a log position belongs to: its UUID, or its server ID where
/// it has none (`MariaDB`). `None` when the source does not say.
async fn connection_identity(connection: &mut mysql_async::Conn) -> Option<String> {
    server_identity(connection).await.name
}

/// The server a connection reached.
#[derive(Clone, Debug, Default)]
struct SourceServer {
    /// As [`connection_identity`] gives it.
    name: Option<String>,
    /// Its number.
    id: Option<u32>,
    /// What tells it from any other: its UUID, or, where it has none, where it
    /// runs and its number.
    called: Option<String>,
    /// How it tells the names of its tables apart.
    names: TableNames,
}

/// What the server says of itself, asked in one query so that all of it is
/// one server's.
async fn server_identity(connection: &mut mysql_async::Conn) -> SourceServer {
    if let Ok(Some((uuid, id, case))) = connection
        .query_first::<(Option<String>, u32, u8), _>(
            "SELECT @@server_uuid, @@server_id, @@lower_case_table_names",
        )
        .await
    {
        let uuid = uuid.filter(|uuid| !uuid.is_empty());
        let called = match &uuid {
            Some(uuid) => Some(uuid.clone()),
            None => pintail_snapshot::server_name(connection).await,
        };
        return SourceServer {
            name: Some(uuid.unwrap_or_else(|| format!("server_id={id}"))),
            called,
            id: Some(id),
            names: TableNames::new(case == 0),
        };
    }
    // A server without UUIDs (MariaDB) refuses the first query.
    let called = pintail_snapshot::server_name(connection).await;
    match connection
        .query_first::<(u32, u8), _>("SELECT @@server_id, @@lower_case_table_names")
        .await
    {
        Ok(Some((id, case))) => SourceServer {
            name: Some(format!("server_id={id}")),
            called,
            id: Some(id),
            names: TableNames::new(case == 0),
        },
        _ => SourceServer::default(),
    }
}

/// The server and the log a mark's end was read from.
fn mark_end_source(mark: &str) -> Option<(&str, &str)> {
    let (_, end) = mark.split_once(READ_BEFORE)?;
    let (server, position) = end.split_once(' ')?;
    let (file, _) = position.rsplit_once(':')?;
    Some((server, log_base_name(file)))
}

/// The base name of the log a `file:pos` position is in.
fn position_log(position: &str) -> Option<&str> {
    position
        .rsplit_once(':')
        .map(|(file, _)| log_base_name(file))
}

fn log_base_name(file: &str) -> &str {
    file.rsplit_once('.').map_or(file, |(base, _)| base)
}

/// Marks the default of every table that has a generation and no mark - a
/// directory written by an older release, or a default set in a way not
/// read - as a copy does: one read of the defaults, then the log end, and the
/// marks carry it. Statements up to that end, which the stream has yet to
/// read, are copied rather than judged; the stream reads every default
/// change past the checkpoint, so past the end the mark holds. A table
/// without a complete copy is left to the copy, which records its own.
///
/// `read` is the server the stream reads and the base name of its log. Only a
/// table without a mark has the source asked for more.
async fn mark_table_defaults(
    pool: &Pool,
    metadata: &MetaStore,
    database_id: &str,
    report: &ProbeReport,
    targets: &[CdcTarget],
    blocked: &BTreeSet<usize>,
    read: Option<(&str, &str)>,
) -> Result<(), CdcError> {
    let incomplete = metadata.tables_without_complete_copy(database_id)?;
    let mut unmarked = Vec::new();
    for (index, target) in targets.iter().enumerate() {
        let name = &target.source.name;
        // Every table's end is checked, a paused or blocked one's too: the
        // stream still judges its statements.
        let mark = metadata.generation_mark(database_id, name, GenerationMark::TableCharset)?;
        let mut marked = mark.is_some();
        if let Some(mark) = mark.filter(|mark| mark.contains(READ_BEFORE)) {
            // An end another server wrote, or another log, cannot be
            // ordered against what this pass reads: the mark goes.
            let end = mark_end_source(&mark);
            if end.is_none() || end != read {
                metadata.delete_setting(&GenerationMark::TableCharset.key(database_id, name))?;
                marked = false;
            }
        }
        // Only a new mark waits for a table the stream follows whole.
        if !marked
            && !blocked.contains(&index)
            && !incomplete.iter().any(|table| same_in_any_case(table, name))
            && !metadata.schema_history(database_id, name)?.is_empty()
        {
            unmarked.push(name.as_str());
        }
    }
    if unmarked.is_empty() {
        return Ok(());
    }
    let Ok(mut connection) = pintail_probe::connect(pool).await else {
        return Ok(());
    };
    let Ok(rows) = connection
        .exec::<(String, Option<String>), _, _>(
            "SELECT TABLE_NAME, TABLE_COLLATION FROM information_schema.TABLES \
             WHERE TABLE_SCHEMA = ?",
            (report.database.as_str(),),
        )
        .await
    else {
        return Ok(());
    };
    // The server and its end on the connection the defaults came from.
    let Some(end) = mark_end_on(&mut connection).await else {
        return Ok(());
    };
    drop(connection);
    for (table, collation) in rows {
        let Some(name) = unmarked
            .iter()
            .find(|name| report.names().same(name, &table))
        else {
            continue;
        };
        if let Some(charset) = collation.as_deref().and_then(|c| c.split('_').next()) {
            let mark = format!("{charset}{READ_BEFORE}{end}");
            record_copied_table_charset(metadata, database_id, name, &mark)?;
        }
    }
    metadata.follow_generation_marks(database_id)?;
    Ok(())
}

/// Drops the default of every table whose copy lies past it. This release
/// reads a copied table's default after the copy, with a log end past the
/// copy; a copy without one was made by a release that wrote no default, and
/// a statement the copy holds - one the stream will pass over - may have
/// changed it.
fn drop_defaults_behind_copies(
    metadata: &MetaStore,
    database_id: &str,
    targets: &[CdcTarget],
    fences: &Fences,
) -> Result<(), CdcError> {
    for (&index, fence) in fences {
        let name = &targets[index].source.name;
        let Some(mark) =
            metadata.generation_mark(database_id, name, GenerationMark::TableCharset)?
        else {
            continue;
        };
        let end = mark
            .split_once(READ_BEFORE)
            .and_then(|(_, end)| end.split_once(' '))
            .map(|(_, position)| position);
        if end.is_none_or(|end| fence.beyond(end)) {
            metadata.delete_setting(&GenerationMark::TableCharset.key(database_id, name))?;
        }
    }
    Ok(())
}

/// Separates a default read after a copy from the log end read after it.
const READ_BEFORE: &str = " read before ";

/// The table default a mark gives a statement at `statement_position`. A
/// default read after a copy may come from a statement between the copy and
/// the log end read with it, so it counts only past that end; positions in
/// logs that cannot be ordered against it - renumbered ones - do not count.
fn table_default_as_of(
    mark: &str,
    statement_position: &str,
    stream_server: Option<&str>,
) -> Option<String> {
    let Some((charset, end)) = mark.split_once(READ_BEFORE) else {
        return Some(mark.to_owned());
    };
    // Only on the server the stream reads and in the log the end was read
    // from: positions of another server or log cannot be ordered against
    // it. A server not known counts as another.
    let (writer, end) = end.split_once(' ')?;
    if stream_server != Some(writer) || position_log(statement_position)? != position_log(end)? {
        return None;
    }
    let order = |position: &str| {
        let (file, pos) = position.rsplit_once(':')?;
        Some((file.len(), file.to_owned(), pos.parse::<u64>().ok()?))
    };
    let (statement, end) = (order(statement_position)?, order(end)?);
    (statement > end).then(|| charset.to_owned())
}

/// The table's default character set as the source shows it, which a text
/// column a statement declares without one takes. `None` when it cannot be
/// read; such a column is then not adopted in place.
async fn table_charset(pool: &Pool, database: &str, table: &str) -> Option<String> {
    let mut connection = pintail_probe::connect(pool).await.ok()?;
    table_charset_on(&mut connection, database, table).await
}

/// [`table_charset`] on a connection already open.
async fn table_charset_on(
    connection: &mut mysql_async::Conn,
    database: &str,
    table: &str,
) -> Option<String> {
    let collation = connection
        .exec_first::<Option<String>, _, _>(
            "SELECT TABLE_COLLATION FROM information_schema.TABLES \
             WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?",
            (database, table),
        )
        .await
        .ok()??;
    collation?.split('_').next().map(str::to_owned)
}

/// Quarantines the table unless the source shows exactly the table
/// `statement` leaves of the tracked one - see [`shape`] - or the statement
/// is one already applied and read again. `true` when the caller has
/// nothing more to do.
#[allow(clippy::too_many_arguments)]
async fn refuse_unless_statement_left(
    pool: &Pool,
    database: &str,
    metadata: &mut MetaStore,
    database_id: &str,
    targets: &[CdcTarget],
    index: usize,
    blocked_targets: &mut BTreeSet<usize>,
    (statement, statement_position, stream_server): (&str, &str, Option<&str>),
    probed: &SourceTable,
    every_column_tracked: bool,
) -> Result<bool, CdcError> {
    let name = targets[index].source.name.clone();
    // The table's default character set as of this statement: its own, or
    // the one recorded with the generation it is read against. Without
    // either, the source's current default stands in, which a later
    // statement may already have changed.
    let known = match ddl::table_default_charset(statement) {
        ddl::TableDefault::Set(charset) => Some(charset),
        ddl::TableDefault::Unchanged => metadata
            .generation_mark(database_id, &name, GenerationMark::TableCharset)?
            .and_then(|mark| table_default_as_of(&mark, statement_position, stream_server)),
        ddl::TableDefault::Unknown => None,
    };
    let default_known = known.is_some();
    let charset = if default_known {
        known
    } else {
        let asked = async { Ok(table_charset(pool, database, &probed.name).await) };
        said_in_time("which character set a table has", asked).await?
    };
    let context = shape::Context {
        every_column_tracked,
        table_charset: charset.as_deref(),
        default_known,
    };
    // A restart between a change and its checkpoint reads the statement
    // again with the change already recorded. Asked first: a statement that
    // leaves the shape it found - two columns exchanging names in place -
    // would pass the comparison below and be applied a second time. The generation names the
    // source position of the statement that made it: the same position is
    // the same statement, where the same text can be a new one.
    let replayed = metadata
        .generation_mark(database_id, &name, GenerationMark::StatementPosition)?
        .is_some_and(|position| position == statement_position);
    let reason = if replayed {
        // Never judged by what it leaves: applied to a table that already
        // has it, a swap leaves what a later change made of the source.
        if shape::same_table(&targets[index].source, probed, &context).is_ok() {
            pintail_log::log_info!(
                "cdc schema change already applied db={database_id} table={}: {statement}",
                targets[index].source.name
            );
            return Ok(true);
        }
        "it was applied before a restart, and the source has changed since".to_owned()
    } else {
        let Err(reason) =
            shape::statement_left(&targets[index].source, probed, statement, &context)
        else {
            return Ok(false);
        };
        reason
    };
    quarantine_schema_change(
        metadata,
        database_id,
        &targets[index],
        index,
        blocked_targets,
        &format!("{statement}; {}: {reason}", pintail_probe::IN_PLACE_REFUSAL),
        None,
    )?;
    Ok(true)
}

fn quarantine_schema_change(
    metadata: &mut MetaStore,
    database_id: &str,
    target: &CdcTarget,
    target_index: usize,
    blocked_targets: &mut BTreeSet<usize>,
    statement: &str,
    _refreshed: Option<&SourceTable>,
) -> Result<(), CdcError> {
    let version = next_schema_version(target.store.schema().version())?;
    let columns = target.source.columns.as_slice();
    let columns_json =
        serde_json::to_string(columns).map_err(|error| CdcError::Ddl(error.to_string()))?;
    metadata.record_schema_history(
        database_id,
        &target.source.name,
        version,
        Some(statement),
        &columns_json,
        &Utc::now().to_rfc3339(),
    )?;
    metadata.mark_table_needs_resync(database_id, &target.source.name, statement)?;
    // The only line that says why this table is about to be copied again.
    pintail_log::report!(
        pintail_log::ERROR,
        "schema.quarantine",
        database = database_id, table = &target.source.name;
        "table quarantined db={database_id} table={}: schema change needs a recopy: {statement}",
        target.source.name
    );
    blocked_targets.insert(target_index);
    Ok(())
}

/// Records a table's first generation - the shape its store was just opened
/// with - when schema history has none.
///
/// Without that row the shape of an unaltered table was read from the stored
/// probe on every open, and several paths rewrite the probe with the
/// source's CURRENT shape: a re-probe, a forced snapshot, a sibling table's
/// resync. A source ALTER not yet streamed then redefined version 1 under a
/// store still holding the old columns, and the store refused to open with
/// a fingerprint mismatch. Frozen here, version 1 stays what is on disk, and
/// the ALTER, when it streams, evolves it like any other.
///
/// # Errors
///
/// Returns an error when the columns cannot be serialized or the history row
/// cannot be written.
pub fn freeze_first_generation(
    metadata: &mut MetaStore,
    database_id: &str,
    source: &SourceTable,
) -> Result<(), CdcError> {
    let columns_json =
        serde_json::to_string(&source.columns).map_err(|error| CdcError::Ddl(error.to_string()))?;
    metadata.record_first_schema_generation(
        database_id,
        &source.name,
        &columns_json,
        &Utc::now().to_rfc3339(),
    )?;
    // A copy made before the table was registered could not mark a
    // generation; its default waits here for the first one.
    let staged = first_generation_charset_key(database_id, &source.name);
    if let Some(charset) = metadata.setting(&staged)? {
        let history = metadata.schema_history(database_id, &source.name)?;
        if history.len() == 1 {
            metadata.set_generation_mark(
                database_id,
                &source.name,
                GenerationMark::TableCharset,
                &charset,
            )?;
        }
        metadata.delete_setting(&staged)?;
    }
    Ok(())
}

/// Keeps the stored probe's count of the table's source columns with a
/// change the stream adopted in place. A server whose row images leave some
/// columns out places the others by that count, and the next cycle opens
/// the table from the stored probe: with the count from before the change,
/// it could place no row and copied the table.
///
/// And its keys: a column that is dropped goes from the indexes it was in. The
/// mirror says from the stored ones which a table has. The columns are not
/// written, which the recorded history has.
fn store_keys_and_count(
    metadata: &MetaStore,
    database_id: &str,
    source: &SourceTable,
) -> Result<(), CdcError> {
    edit_stored_probe(metadata, database_id, |report| {
        let names = report.names();
        let mut tables = report.tables.iter_mut();
        let Some(table) = tables.find(|table| names.same(&table.name, &source.name)) else {
            return false;
        };
        let now = SourceTable {
            name: table.name.clone(),
            engine: table.engine.clone(),
            estimated_rows: table.estimated_rows,
            rows_are_exact: table.rows_are_exact,
            columns: table.columns.clone(),
            warnings: table.warnings.clone(),
            ..source.clone()
        };
        let changed = now != *table;
        *table = now;
        changed
    })
}

fn first_generation_charset_key(database_id: &str, table: &str) -> String {
    format!(
        "schema_table_charset_first:{database_id}:{}",
        in_any_case(table)
    )
}

/// Records a copied table's default character set at the source with its
/// latest schema generation; a table whose copy has no generation yet keeps
/// it for the first one [`freeze_first_generation`] records.
///
/// # Errors
///
/// Returns an error when the history or the settings cannot be accessed.
pub fn record_copied_table_charset(
    metadata: &MetaStore,
    database_id: &str,
    table: &str,
    charset: &str,
) -> Result<(), CdcError> {
    if metadata.schema_history(database_id, table)?.is_empty() {
        metadata.set_setting(&first_generation_charset_key(database_id, table), charset)?;
    } else {
        metadata.set_generation_mark(database_id, table, GenerationMark::TableCharset, charset)?;
    }
    Ok(())
}

/// Evolves a tracked table's storage to `schema`, recording the generation in
/// its schema history first.
///
/// The order is the crash contract. A tracked table reopens with its latest
/// recorded schema; an open with a schema newer than the store's manifest
/// upgrades in place, and one older than the manifest cannot open at all.
/// Recording first means a death between the two steps leaves the history one
/// generation ahead, which the next open rolls forward. The other order left
/// storage a generation ahead of any schema that says how to read it, and the
/// table could not be opened again. A store that refuses the schema takes the
/// record back, so the history never names a generation no store took.
///
/// The outer error is metadata failing; the inner one is the store refusing
/// the schema, which callers quarantine.
///
/// # Errors
///
/// Returns an error when the history cannot be written or taken back.
pub fn evolve_tracked_schema(
    metadata: &mut MetaStore,
    database_id: &str,
    table_name: &str,
    store: &mut TableStore,
    columns: &[pintail_probe::SourceColumn],
    schema: pintail_types::TableSchema,
    statement: Option<&str>,
) -> Result<Result<(), StoreError>, CdcError> {
    evolve_tracked_schema_marked(
        metadata,
        database_id,
        table_name,
        store,
        columns,
        schema,
        statement,
        &[],
    )
}

/// [`evolve_tracked_schema`] with marks recorded beside the generation in
/// the same transaction: what made it and what the table's default
/// character set is as of it.
///
/// # Errors
///
/// As [`evolve_tracked_schema`].
#[allow(clippy::too_many_arguments)]
pub fn evolve_tracked_schema_marked(
    metadata: &mut MetaStore,
    database_id: &str,
    table_name: &str,
    store: &mut TableStore,
    columns: &[pintail_probe::SourceColumn],
    schema: pintail_types::TableSchema,
    statement: Option<&str>,
    marks: &[(GenerationMark, &str)],
) -> Result<Result<(), StoreError>, CdcError> {
    let version = schema.version();
    let columns_json =
        serde_json::to_string(columns).map_err(|error| CdcError::Ddl(error.to_string()))?;
    metadata.record_schema_history_marked(
        database_id,
        table_name,
        version,
        statement,
        &columns_json,
        &Utc::now().to_rfc3339(),
        marks,
    )?;
    recovery_point("cdc.ddl.after_history")?;
    if let Err(error) = store.evolve_schema(schema) {
        metadata.forget_schema_version(database_id, table_name, version)?;
        return Ok(Err(error));
    }
    recovery_point("cdc.ddl.after_evolve")?;
    Ok(Ok(()))
}

/// [`evolve_tracked_schema_marked`] for a generation one schema statement
/// made: marked with the statement's source position, so a restart that
/// reads it again knows it for applied, and with the table's default
/// character set as of it - the statement's own, or the one recorded with
/// the generation before. The marks are read before the new generation
/// replaces the one they belong to.
#[allow(clippy::too_many_arguments)]
fn evolve_for_statement(
    metadata: &mut MetaStore,
    database_id: &str,
    table_name: &str,
    store: &mut TableStore,
    columns: &[pintail_probe::SourceColumn],
    schema: pintail_types::TableSchema,
    statement: &str,
    statement_position: &str,
) -> Result<Result<(), StoreError>, CdcError> {
    let charset = match ddl::table_default_charset(statement) {
        ddl::TableDefault::Set(charset) => Some(charset),
        ddl::TableDefault::Unchanged => {
            metadata.generation_mark(database_id, table_name, GenerationMark::TableCharset)?
        }
        ddl::TableDefault::Unknown => None,
    };
    let mut marks = vec![(GenerationMark::StatementPosition, statement_position)];
    if let Some(charset) = charset.as_deref() {
        marks.push((GenerationMark::TableCharset, charset));
    }
    evolve_tracked_schema_marked(
        metadata,
        database_id,
        table_name,
        store,
        columns,
        schema,
        Some(statement),
        &marks,
    )
}

/// What the columns `statement` adds to `tracked` are filled from: the
/// statement's own declarations and clock, and the times the source has to
/// convert through the statement's session time zone. The source converts
/// them because its time zone tables are the ones the statement used; one
/// it cannot convert leaves the reason, and the table is recopied.
async fn added_fill_context(
    pool: &Pool,
    tracked: &SourceTable,
    probed: &SourceTable,
    statement: &str,
    clock: &added_fill::StatementClock,
    mysql_catalogue: bool,
) -> added_fill::FillContext {
    let mut context = added_fill::FillContext {
        mysql_catalogue,
        declared: added_fill::declared_columns(statement),
        clock: Some(clock.clone()),
        converted: BTreeMap::new(),
    };
    for column in &probed.columns {
        if tracked
            .columns
            .iter()
            .any(|known| known.name.eq_ignore_ascii_case(&column.name))
        {
            continue;
        }
        let Some((sql, parameters)) = added_fill::source_conversion(column, &context) else {
            continue;
        };
        let converted = match pintail_probe::connect(pool).await {
            Ok(mut connection) => connection
                .exec_first::<MysqlValue, _, _>(sql, parameters)
                .await
                .map(|value| value.unwrap_or(MysqlValue::NULL))
                .map_err(|error| format!("the source could not convert its default: {error}")),
            Err(error) => Err(format!("the source could not convert its default: {error}")),
        };
        context
            .converted
            .insert(column.name.to_ascii_lowercase(), converted);
    }
    context
}

/// Adopts a column-level schema change for one tracked table, given the
/// table as the source now declares it. A shape the tracked table cannot
/// take without a copy quarantines the table instead.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn apply_column_change(
    metadata: &mut MetaStore,
    database_id: &str,
    targets: &mut [CdcTarget],
    index: usize,
    blocked_targets: &mut BTreeSet<usize>,
    (statement, statement_position): (&str, &str),
    source: SourceTable,
    fills: &added_fill::FillContext,
) -> Result<(), CdcError> {
    // The caller has established that the probe is exactly the table this
    // statement left, so the probe is what is adopted.
    let source = match pintail_probe::stabilize_source_table(&targets[index].source, source) {
        Ok(source) => source,
        Err(reason) => {
            return quarantine_schema_change(
                metadata,
                database_id,
                &targets[index],
                index,
                blocked_targets,
                &format!("{statement}; {reason}"),
                None,
            );
        }
    };
    let mut source =
        renumber_readded_columns(metadata, database_id, &targets[index].source, source)?;
    let fills = match added_fill::resolve_added_fills(&targets[index].source, &mut source, fills) {
        Ok(fills) => fills,
        Err(reason) => {
            return quarantine_schema_change(
                metadata,
                database_id,
                &targets[index],
                index,
                blocked_targets,
                &format!("{statement}; {reason}"),
                Some(&source),
            );
        }
    };
    let version = next_schema_version(targets[index].store.schema().version())?;
    let schema = source.table_schema_with_version(version)?;
    let name = targets[index].source.name.clone();
    if let Err(error) = evolve_for_statement(
        metadata,
        database_id,
        &name,
        &mut targets[index].store,
        &source.columns,
        schema,
        statement,
        statement_position,
    )? {
        return quarantine_schema_change(
            metadata,
            database_id,
            &targets[index],
            index,
            blocked_targets,
            &format!("{statement}; {error}"),
            Some(&source),
        );
    }
    log_added_fills(database_id, &name, &fills);
    targets[index].source = source;
    store_keys_and_count(metadata, database_id, &targets[index].source)?;
    Ok(())
}

/// Empties a tracked table for a TRUNCATE: a new schema generation with the
/// same columns, then a reset of its storage.
fn truncate_target(
    metadata: &mut MetaStore,
    database_id: &str,
    target: &mut CdcTarget,
    statement: &str,
) -> Result<(), CdcError> {
    let version = next_schema_version(target.store.schema().version())?;
    let schema = target.source.table_schema_with_version(version)?;
    // Emptying the table changes nothing of its default character set,
    // which the new generation carries on.
    let charset = metadata.generation_mark(
        database_id,
        &target.source.name,
        GenerationMark::TableCharset,
    )?;
    let marks = charset
        .as_deref()
        .map(|charset| (GenerationMark::TableCharset, charset))
        .into_iter()
        .collect::<Vec<_>>();
    evolve_tracked_schema_marked(
        metadata,
        database_id,
        &target.source.name,
        &mut target.store,
        &target.source.columns,
        schema,
        Some(statement),
        &marks,
    )?
    .and_then(|()| target.store.reset_for_resnapshot())
    .map_err(|error| CdcError::from(error).for_table(&target.source.name))
}

fn record_target_schema(
    metadata: &mut MetaStore,
    database_id: &str,
    target: &CdcTarget,
    version: u32,
    statement: &str,
) -> Result<(), CdcError> {
    let columns_json = serde_json::to_string(&target.source.columns)
        .map_err(|error| CdcError::Ddl(error.to_string()))?;
    metadata.record_schema_history(
        database_id,
        &target.source.name,
        version,
        Some(statement),
        &columns_json,
        &Utc::now().to_rfc3339(),
    )?;
    Ok(())
}

fn next_schema_version(version: u32) -> Result<u32, CdcError> {
    version
        .checked_add(1)
        .ok_or_else(|| CdcError::Ddl("table schema version exceeds UInt32".to_owned()))
}

/// Makes room for a source table under a dropped table's name.
///
/// Dropped tables keep serving their last rows until the name is reused.
/// Every identity in the mirror - the table row, its schema history, its
/// fence and its directory - is keyed by the name, so a new table under it
/// was either skipped in favour of the old rows, which then answered queries
/// as if they were the new table, or opened over the old generation's files
/// and refused, which stopped the whole database. The orphan's metadata and
/// files are removed first; a store still open from a drop earlier in this
/// run is moved aside before its files go, so no handle outlives its
/// directory under the reused name. With `orphaned_only` unset the files go
/// whether or not a row marks them dropped. Returns the table row's stored
/// name when one was reset.
///
/// The files go first and the metadata commit last, and that order is the
/// crash contract. Committed first, a crash in between leaves a table row
/// that is live again beside the old generation's files: the next cycle
/// opens them against the new table's shape, is refused, and change capture
/// stops for every table in the database, with nothing to retry it. This
/// way a crash leaves the row still marked dropped and the files gone - the
/// retained rows of an already-dropped table, which the replayed CREATE
/// supersedes again on the next pass.
fn supersede_generation(
    metadata: &MetaStore,
    database_id: &str,
    root: &Path,
    targets: &mut [CdcTarget],
    target_indexes: &BTreeMap<String, usize>,
    table: &str,
    orphaned_only: bool,
) -> Result<Option<String>, CdcError> {
    let stored_name = metadata.superseded_table_name(database_id, table, orphaned_only)?;
    if orphaned_only && stored_name.is_none() {
        return Ok(None);
    }
    let tracked = target_indexes.values().copied().collect::<BTreeSet<_>>();
    remove_generation_files(
        root,
        targets,
        &tracked,
        stored_name.as_deref().unwrap_or(table),
    )?;
    let reset = metadata.supersede_table_generation(database_id, table, orphaned_only)?;
    clear_retired(
        metadata,
        database_id,
        root,
        targets,
        &tracked,
        table,
        |row| row.name == table,
    )?;
    Ok(reset)
}

/// Removes the retired tables whose name is `name` in whatever letters, but
/// for the rows that `stays` names: the files first, then the row, as
/// [`supersede_generation`] does.
fn clear_retired(
    metadata: &MetaStore,
    database_id: &str,
    root: &Path,
    targets: &mut [CdcTarget],
    tracked: &BTreeSet<usize>,
    name: &str,
    stays: impl Fn(&TableRecord) -> bool,
) -> Result<(), CdcError> {
    for row in metadata.tables(database_id)? {
        if row.orphaned_at.is_some() && same_in_any_case(&row.name, name) && !stays(&row) {
            remove_generation_files(root, targets, tracked, &row.name)?;
            metadata.remove_table(database_id, &row.name)?;
        }
    }
    Ok(())
}

/// Has the rows and the files of `name`'s table under other spellings give
/// way before the table is copied under that one. They are of the same table,
/// which the source writes otherwise since it was made again; or of a retired
/// one, where the source tells the two apart and only one of them can be
/// followed. The copy would register a second row beside them otherwise, and
/// leave one of the two waiting for a copy for good.
///
/// # Errors
///
/// Returns an error when the control plane or the files cannot be changed.
pub fn take_the_spelling(
    metadata: &MetaStore,
    database_id: &str,
    root: &Path,
    name: &str,
) -> Result<(), CdcError> {
    let own = metadata.table(database_id, name)?.map(|row| row.name);
    let retired_only = own.is_none();
    let spelled = metadata.superseded_table_name(database_id, name, retired_only)?;
    if let Some(spelled) = spelled.filter(|spelled| spelled != name) {
        remove_generation_files(root, &mut [], &BTreeSet::new(), &spelled)?;
        metadata.supersede_table_generation(database_id, name, retired_only)?;
    }
    clear_retired(
        metadata,
        database_id,
        root,
        &mut [],
        &BTreeSet::new(),
        name,
        |row| row.name == name,
    )
}

/// Removes the files stored under a table's name. A store still open on them
/// is moved aside first, unless it is `tracked`.
fn remove_generation_files(
    root: &Path,
    targets: &mut [CdcTarget],
    tracked: &BTreeSet<usize>,
    table: &str,
) -> Result<(), CdcError> {
    let directory = new_table_directory(root, table);
    let canonical = std::fs::canonicalize(&directory).ok();
    for (index, target) in targets.iter_mut().enumerate() {
        if tracked.contains(&index) || Some(target.store.directory()) != canonical.as_deref() {
            continue;
        }
        let retired = root.join(format!(
            ".superseded-{}-{}",
            index,
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        target.store.rename_directory(&retired)?;
        std::fs::remove_dir_all(&retired).map_err(|source| StoreError::Io {
            action: "remove a superseded table directory".to_owned(),
            source,
        })?;
        pintail_store::publish_changes_under(&retired);
    }
    if directory.exists() {
        pintail_store::stop_merges_under(&directory);
        std::fs::remove_dir_all(&directory).map_err(|source| StoreError::Io {
            action: "remove a superseded table directory".to_owned(),
            source,
        })?;
    }
    pintail_store::publish_changes_under(&directory);
    // The removals have to outlive a power loss, not only a process crash,
    // or the metadata commit below can be the only half that survives.
    if root.exists() {
        pintail_store::sync_directory(root)?;
    }
    Ok(())
}

/// Whether a store refused to open because its files were written for a
/// different table shape, rather than because they are damaged.
fn superseded_layout(error: &StoreError) -> bool {
    matches!(
        error,
        StoreError::SchemaMismatch { .. }
            | StoreError::SchemaFingerprintMismatch { .. }
            | StoreError::IncompatibleSchema(_)
    )
}

fn new_table_directory(root: &Path, table: &str) -> PathBuf {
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
    let mut hasher = DefaultHasher::new();
    in_any_case(table).hash(&mut hasher);
    root.join(format!("table-{safe}-{:016x}", hasher.finish()))
}

fn new_table_matches(table: &str, options: &CdcOptions) -> bool {
    let included = options.new_table_includes.is_empty()
        || options
            .new_table_includes
            .iter()
            .any(|candidate| same_in_any_case(candidate, table));
    let excluded = options
        .new_table_excludes
        .iter()
        .any(|candidate| same_in_any_case(candidate, table));
    included && !excluded
}

/// The highest row version `targets` have applied. Of the tables the stream
/// follows: one that was dropped keeps its rows, which no transaction will
/// meet.
///
/// Not the highest one stored: a delete that a merge dropped is stored nowhere,
/// and a table takes no row at or below its version for a new one.
fn stored_version_floor<'a>(targets: impl IntoIterator<Item = &'a CdcTarget>) -> u64 {
    targets
        .into_iter()
        .map(|target| target.store.applied_version())
        .max()
        .unwrap_or(0)
}

/// Closes a stream the catch-up is done with. Closing writes to the source,
/// and a source that has stopped reading would hold that write: past
/// `within` the connection is dropped instead, which closes its socket.
async fn close_stream(
    stream: BinlogStream,
    database_id: &str,
    within: Duration,
) -> Result<(), CdcError> {
    if let Ok(closed) = tokio::time::timeout(within, stream.close()).await {
        closed.map_err(CdcError::Mysql)
    } else {
        pintail_log::log_warn!(
            "cdc db={database_id} the stream did not close within {}ms; its connection \
             was dropped",
            within.as_millis()
        );
        Ok(())
    }
}

/// Closes what was opened beside a stream. A connection that is only dropped
/// counts at the source as aborted; one that does not close in time is.
async fn close_source(source: Source, within: Duration) {
    let _ = tokio::time::timeout(within, source.disconnect()).await;
}

/// Whether the event is the first of a source transaction: its GTID, named
/// or anonymous, or the BEGIN a source without GTID events opens it with.
fn opens_transaction(data: &EventData<'_>) -> bool {
    match data {
        EventData::GtidEvent(_) | EventData::AnonymousGtidEvent(_) => true,
        EventData::QueryEvent(query) => query.query().trim().eq_ignore_ascii_case("BEGIN"),
        _ => false,
    }
}

/// Resolves once `stop` is raised; never without one.
async fn stop_raised(stop: Option<&CycleStop>) {
    match stop {
        Some(stop) => stop.raised().await,
        None => std::future::pending().await,
    }
}

/// Resolves when a followed catch-up should end: at `until`, or as soon as
/// `stop` is raised.
async fn follow_ended(until: Instant, stop: Option<&CycleStop>) {
    let deadline = tokio::time::sleep_until(until.into());
    match stop {
        Some(stop) => {
            tokio::select! {
                () = deadline => {}
                () = stop.raised() => {}
            }
        }
        None => deadline.await,
    }
}

/// The end of the source's log right now, as a replica at `position` finds
/// it. `None` when the source does not say, or does not answer within
/// `within`: a cycle on its stream waits on this, and a source that has
/// stopped answering must not hold it there.
async fn source_log_end(
    pool: &Pool,
    database_id: &str,
    within: Duration,
    position: &StreamPosition,
) -> Option<SourceLogEnd> {
    let ask = async {
        let end = read_source_log_end(pool).await?.seen_from(position);
        if !end.diverged {
            return Some(end);
        }
        // A source streams a transaction a moment before it counts it as
        // executed. One that still does not name it is another server.
        Some(read_source_log_end(pool).await?.seen_from(position))
    };
    if let Ok(end) = tokio::time::timeout(within, ask).await {
        end
    } else {
        LOG_END_UNANSWERED.fetch_add(1, Ordering::Relaxed);
        pintail_log::log_warn!(
            "cdc db={database_id} the source did not report the end of its log within {}ms",
            within.as_millis()
        );
        None
    }
}

async fn read_source_log_end(pool: &Pool) -> Option<SourceLogEnd> {
    let mut connection = pintail_probe::connect(pool).await.ok()?;
    log_end_on(&mut connection).await
}

/// [`read_source_log_end`] on a connection already open.
async fn log_end_on(connection: &mut mysql_async::Conn) -> Option<SourceLogEnd> {
    for query in ["SHOW BINARY LOG STATUS", "SHOW MASTER STATUS"] {
        if let Ok(Some(row)) = connection.query_first::<mysql_async::Row, _>(query).await {
            let file = row.get::<String, _>(0)?;
            let pos = row.get::<u64, _>(1)?;
            let gtid_set = row
                .get::<Option<String>, _>(4)
                .flatten()
                .and_then(|set| MysqlGtidSet::parse(&set).ok())
                .filter(|set| !set.is_empty());
            let clock_offset_ms = connection
                .query_first::<i64, _>("SELECT CAST(UNIX_TIMESTAMP(NOW(3)) * 1000 AS SIGNED)")
                .await
                .ok()
                .flatten()
                .map(|source| source - Utc::now().timestamp_millis());
            return Some(SourceLogEnd {
                file,
                pos,
                gtid_set,
                clock_offset_ms,
                diverged: false,
            });
        }
    }
    None
}

/// A stream, the server that sends it, where its log ended before that, and
/// the way to ask that server more.
type OpenedStream = (Begun, SourceServer, Option<SourceLogEnd>, Source);

/// A stream that was opened.
struct Begun {
    stream: BinlogStream,
    first: ReadAlready,
    /// From where on it is not known what the server passed over.
    unproven: Option<LogPlace>,
    /// The place stays for as long as nothing is applied: see
    /// [`StreamPosition::unproven`]. Otherwise the log does not have it any more, and
    /// the next one is where this stream comes to, from its first file on.
    stays: bool,
    /// That was looked for, on a connection beside this one.
    looked: bool,
    /// What follows once a file is reached.
    until: Option<Until>,
    /// See [`LogPlace::ahead`].
    ahead: MysqlGtidSet,
    /// The look found another history, for this reason.
    other: Option<(String, bool)>,
    /// It begins in the file of the place, and says of that when it was begun: as the
    /// place has it, or at another time.
    confirms: Option<bool>,
}

/// The last file of a log when the server was asked about it: see
/// [`pay_what_is_owed`].
struct Until {
    file: String,
    /// Whether a debt to the server is paid there: see [`place`].
    owed: bool,
    /// What it had executed by then, which is in that file or before it.
    executed: MysqlGtidSet,
}

impl Begun {
    /// Closes the stream, which nobody reads because of `error`. One that is dropped
    /// goes back to the pool, and what is on its way in it with it.
    async fn given_up(self, error: CdcError, within: Duration) -> CdcError {
        self.closes(within).await;
        error
    }

    async fn closes(self, within: Duration) {
        let _ended = tokio::time::timeout(within, self.stream.close()).await;
    }

    /// The file the stream begins in, by its first event. `None` where it
    /// fails before it says so, and an error where another server sends it than
    /// `answers`: its files say nothing of the log of that one.
    async fn begins_in(&mut self, answers: Option<u32>) -> Result<Option<String>, CdcError> {
        let first = self.stream.next().await;
        if let Some(Ok(event)) = &first
            && event.header().event_type_raw() == ROTATE_EVENT
            && let sends = event.header().server_id()
            && let Some(answers) = answers.filter(|answers| *answers != sends)
        {
            return Err(CdcError::SplitSource { answers, sends });
        }
        let begins = match &first {
            Some(Ok(event)) => place::begins_in(event)?,
            _ => None,
        };
        self.first.push_back(first);
        Ok(begins)
    }

    /// Whether the first events of a stream that begins in the file of `place` say
    /// anything against that: it is another file, or is not dated, or is refused. Not where another server sends them than
    /// `answers`, which ends the stream, or where it fails for another reason.
    async fn is_against(&mut self, place: &LogPlace, answers: Option<u32>) -> bool {
        // Up to the one that begins the file, after the one that names it.
        let mut opened = false;
        while !opened {
            let next = self.stream.next().await;
            let mut split = false;
            let lost = match &next {
                Some(Ok(event)) if event.header().event_type_raw() == FORMAT_DESCRIPTION_EVENT => {
                    opened = true;
                    let begun = place::dated_by(event);
                    self.confirms = begun.map(|begun| begun == place.begun);
                    place::another_file(place, begun)
                }
                Some(Ok(event)) => {
                    let sends = event.header().server_id();
                    split = answers.is_some_and(|answers| answers != sends);
                    None
                }
                Some(Err(error)) => place::refused(error),
                None => None,
            };
            let failed = !matches!(next, Some(Ok(_)));
            self.first.push_back(next);
            if lost.is_some() || failed || split {
                return lost.is_some();
            }
        }
        false
    }
}

/// What a stream sent, as far as that was read already.
type ReadAlready = VecDeque<Option<Result<mysql_async::binlog::events::Event, MysqlError>>>;

/// How long a server may take to answer the guard inside a cycle, or a
/// question about one table that a schema statement waits for. One that takes
/// the connection and says nothing would hold the job's slot for good.
const ANSWERS_WITHIN: Duration = Duration::from_secs(30);

/// What the source answers, or that it did not in time.
async fn in_time<T>(asked: impl Future<Output = Result<T, CdcError>>) -> Result<T, CdcError> {
    said_in_time("which server it is", asked).await
}

/// The same for the question `what`.
async fn said_in_time<T>(
    what: &str,
    asked: impl Future<Output = Result<T, CdcError>>,
) -> Result<T, CdcError> {
    tokio::time::timeout(ANSWERS_WITHIN, asked)
        .await
        .unwrap_or_else(|_| {
            let why = format!("the source did not say in time {what}");
            let error = std::io::Error::new(std::io::ErrorKind::TimedOut, why);
            Err(CdcError::Mysql(error.into()))
        })
}

/// Opens the log at `position` on a server that passes the guard; `None`
/// where it does not. With `end`, says where that log ends. That server is
/// `asked` from there on, whatever comes of it.
async fn open_stream(
    (pool, asked): (&Pool, &mut Option<Source>),
    metadata: &MetaStore,
    (database_id, database): (&str, &str),
    position: &StreamPosition,
    server_id: u32,
    blocking: bool,
    (end, opens): (bool, Opens),
) -> Result<Option<OpenedStream>, CdcError> {
    let mut connection = pintail_probe::connect(pool).await?;
    // The server this stream reads, asked on its own connection before the
    // dump starts: an end a mark carries counts only against it.
    // The server's number as well: the dump's first event carries the number
    // of the server that sends it, which may be another behind a proxy.
    let known = guard::Known::of(metadata, database_id)?;
    let purpose = guard::Purpose::Stream;
    let (said, answer) = guard::ask(&mut connection, &known, database, purpose).await?;
    guard::note(metadata, database_id, &known, &said, &answer)?;
    let source = guard::bound(connection.opts(), said.server.called.clone());
    *asked = Some(source.again());
    // Whatever else it is waited for: what it writes in that mode has no name.
    if let Some(server) = said.without_names() {
        metadata.owe_for_server(database_id, server)?;
    }
    match answer {
        guard::Answer::Stands(_) => return Ok(None),
        guard::Answer::Passes { retained: true } => {}
        guard::Answer::Passes { retained: false } => {
            let reason = format!(
                "binlog checkpoint {}:{} is no longer retained by the source",
                position.file, position.pos
            );
            return Err(CdcError::NeedsResync { reason });
        }
    }
    let by_name = matches!(position.kind, PositionKind::MysqlGtid);
    let stand = match said.server.name.as_deref().filter(|_| by_name) {
        Some(server) => Some(place::Stand::of(
            metadata,
            database_id,
            server,
            &position.file,
        )?),
        None => None,
    };
    let Some(stand) = stand else {
        // By file and offset, or of a server that has no name of its own.
        let end = if end {
            let end = log_end_on(&mut connection).await;
            end.map(|end| end.seen_from(position))
        } else {
            None
        };
        let begun = Begun {
            stream: dump(connection, position.request(server_id, blocking)?).await?,
            first: ReadAlready::new(),
            unproven: None,
            stays: false,
            looked: false,
            until: None,
            ahead: MysqlGtidSet::default(),
            other: None,
            confirms: None,
        };
        return Ok(Some((begun, said.server, end, source)));
    };
    let (mut begun, end) = Box::pin(open_by_name(
        (connection, &source),
        &said,
        &stand,
        (position, server_id, blocking),
        (end, opens),
    ))
    .await?;
    if let Some(why) = begun.other.take() {
        guard::doubt_by_log(metadata, database_id, said.server.called.as_deref(), why)?;
        begun.closes(opens.closes_within).await;
        return Ok(None);
    }
    Ok(Some((begun, said.server, end, source)))
}

/// The times of an opening, within the one that it has as a whole: where that ends
/// it, a stream that was opened is given back to the pool as it is.
#[derive(Clone, Copy)]
struct Opens {
    /// See [`PROVES_WITHIN`]. A server that has not said by then in which file it
    /// begins is waited for where the stream is read, for as long as any event is.
    looks_until: tokio::time::Instant,
    closes_within: Duration,
}

/// So long after the opening began it is asked at most whether something was passed
/// over: a server gives up a stream that waits. It is no more than half of the time
/// that the opening may take, so that what is asked never ends that.
const PROVES_WITHIN: Duration = Duration::from_secs(15);

/// Whether a server that begins in a later file passed over something.
enum Proof {
    /// Nothing, and the log ended in its `last` file, where that is known.
    /// `looked` where that took a connection.
    Whole { last: Option<String>, looked: bool },
    /// The server does not send it, as a transaction that has no name.
    Refused(MysqlError),
    /// The log is not to be read as it is, and not to be copied for either.
    Waits(CdcError),
    /// The log does not have that any more, and no later look finds it. A server
    /// that was seen without `gtid_mode = ON` since is copied for it instead.
    Gone,
    /// The server was reset, for this reason, or is another one: see
    /// [`guard::Judged::Another`].
    Another(String, bool),
    /// It cannot be told by this look.
    Missing,
}

/// Looks beside the stream that goes by the names, which `begins` in a file or was
/// `refused` there, for what that does not show. [`CdcError::NeedsResync`] where
/// the log is not the one that the mirror has a place in.
async fn prove(
    source: &Source,
    server: &SourceServer,
    stand: &place::Stand,
    (position, applied, ends): (&StreamPosition, &MysqlGtidSet, Option<&SourceLogEnd>),
    (begins, refused, confirms): (&str, bool, Option<bool>),
    asks: bool,
) -> Result<Proof, CdcError> {
    let mut looked = false;
    if let Some(place) = stand.place() {
        // Where the end is not told, a file that ends before the place shows only
        // there.
        let is_shorter = |ends: &SourceLogEnd| ends.file == place.file && ends.pos < place.position;
        looked = place.file != begins || refused || ends.is_none_or(is_shorter);
        if looked && let Some(why) = place::look(source, server, place).await? {
            let end = ends.map(|ends| ends.file.clone());
            if is_the_last(source, server, (place, why), end).await? {
                return Ok(Proof::Waits(cannot_open_the_last(&place.file)));
            }
            // The stream has that very file. It is another server that lacks it.
            if confirms == Some(true) && why != place::UNREADABLE_THERE {
                return Ok(Proof::Missing);
            }
            // An ordinary source does that between any two streams.
            if why == place::GONE {
                match guard::judged_where_it_is_gone(source, server, applied, place).await? {
                    guard::Judged::Another(why, for_good) => {
                        return Ok(Proof::Another(why, for_good));
                    }
                    guard::Judged::Goes if !stand.owes() => return Ok(Proof::Gone),
                    // The log does not go on after it, so it is another one.
                    guard::Judged::Goes | guard::Judged::NewLog => {}
                }
            }
            return Err(CdcError::NeedsResync {
                reason: place::is_lost(place, why, Some(begins)),
            });
        }
    }
    if let Some(from) = stand.passed_over(begins, applied) {
        looked = true;
        match place::scan(source, server, &from, (position, begins)).await? {
            place::Scan::Nothing => {}
            place::Scan::Refused(error) => return Ok(Proof::Refused(error)),
            place::Scan::Gone if stand.owes() => {
                return Err(CdcError::NeedsResync {
                    reason: place::is_lost(&from, place::GONE, Some(begins)),
                });
            }
            place::Scan::Gone => return Ok(Proof::Gone),
            place::Scan::Ends => return Ok(Proof::Missing),
        }
    }
    let last = match ends {
        Some(ends) => Some(ends.file.clone()),
        None if asks => {
            looked = true;
            place::last_file(source, server, begins).await?
        }
        None => None,
    };
    Ok(Proof::Whole { last, looked })
}

/// What became of the looks beside the streams of a database, since the last one
/// that was made.
#[derive(Default)]
struct Looks {
    /// When it was said last that the mirror goes on without.
    said: Option<Instant>,
    /// And that a file was purged before the look.
    said_of_a_purge: Option<Instant>,
}

/// How a stream was opened.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Look {
    Unneeded,
    Made,
    /// The file is gone, which a server that purges at once does all the time.
    Late,
    Failed,
}

impl Looks {
    /// Whether something is to be said: as the mirror begins to go on without,
    /// once an hour while that lasts, and as it ends. Of a purge once a day: that is
    /// how some servers are run, and one that was seen without `gtid_mode = ON` since
    /// is copied from instead.
    fn is_worth_a_word(&mut self, look: Look, now: Instant) -> bool {
        const HOUR: Duration = Duration::from_hours(1);
        const DAY: Duration = Duration::from_hours(24);
        let is_due = |said: &mut Option<Instant>, after: Duration| {
            let is_due = said.is_none_or(|last| now.duration_since(last) >= after);
            if is_due {
                *said = Some(now);
            }
            is_due
        };
        match look {
            Look::Unneeded => false,
            Look::Made => self.said.take().is_some(),
            Look::Late => is_due(&mut self.said_of_a_purge, DAY),
            Look::Failed => is_due(&mut self.said, HOUR),
        }
    }
}

/// Notes how a stream was opened, and says where the mirror goes on without the look
/// beyond `place`, or can make it again.
fn note_the_look(database_id: &str, look: Look, place: Option<&LogPlace>) {
    static LOOKS: Mutex<BTreeMap<String, Looks>> = Mutex::new(BTreeMap::new());
    let Ok(mut looks) = LOOKS.lock() else {
        return;
    };
    let looks = looks.entry(database_id.to_owned()).or_default();
    if !looks.is_worth_a_word(look, Instant::now()) {
        return;
    }
    match place {
        Some(place) if look == Look::Late => pintail_log::log_warn!(
            "cdc db={database_id} goes on by GTIDs after {}, which the source purged before it was \
             looked through for transactions without one. If gtid_mode was not ON lately, take a \
             forced snapshot",
            place.file
        ),
        Some(place) => pintail_log::log_warn!(
            "cdc db={database_id} goes on by GTIDs, and could not look for transactions without \
             one after {}:{} in the log of the source: that takes a second connection, and time. \
             If gtid_mode was not ON lately, take a forced snapshot",
            place.file,
            place.position
        ),
        None => pintail_log::log_info!(
            "cdc db={database_id} looks for transactions without a GTID in the log of the source \
             again"
        ),
    }
}

/// The same by the names of the transactions, from where the mirror has a
/// `stand` in the log of that server. [`CdcError::NeedsResync`] where it cannot
/// go on from there.
async fn open_by_name(
    (mut connection, source): (mysql_async::Conn, &Source),
    said: &guard::Said,
    stand: &place::Stand,
    (position, server_id, blocking): (&StreamPosition, u32, bool),
    (end, opens): (bool, Opens),
) -> Result<(Begun, Option<SourceLogEnd>), CdcError> {
    if let Some(reason) = stand.owed_elsewhere() {
        return Err(CdcError::NeedsResync { reason });
    }
    let applied = position.gtid_set.clone().unwrap_or_default();
    let executed = said.executed.clone().unwrap_or_default();
    let ahead = match stand.place() {
        Some(place) => MysqlGtidSet::parse(&place.ahead)?,
        None => applied.clone(),
    };
    let owes = stand.owes();
    // The log ends in the last of its files, or goes on: either way all that is
    // executed by now is in none after that.
    let asks = owes || ahead.minus(&executed) != ahead;
    let ends = log_end_on(&mut connection).await;
    let ends = ends.map(|ends| ends.seen_from(position));
    // By the names alone: from the last file on before which nothing that has one
    // is missing here, and all of that file. The place is a proof only. At the
    // place the server would pass over what is missing before it.
    let mut begun = Begun {
        stream: dump_that_waits(connection, position.request(server_id, blocking)?).await?,
        first: ReadAlready::new(),
        unproven: None,
        stays: false,
        looked: false,
        until: None,
        ahead,
        other: None,
        confirms: None,
    };
    let mut refused = false;
    let begins = async {
        let begins = begun.begins_in(said.server.id).await?;
        // The place's own file is read from its beginning, and says when that was.
        let place = stand.place();
        if let Some(place) = place.filter(|place| begins.as_ref() == Some(&place.file)) {
            refused = begun.is_against(place, said.server.id).await;
        }
        Ok(begins)
    };
    let Ok(begins) = tokio::time::timeout_at(opens.looks_until, begins).await else {
        begun.unproven = stand.place().cloned();
        begun.stays = true;
        return Ok((begun, ends.filter(|_| end)));
    };
    let begins = match begins {
        Ok(Some(begins)) => begins,
        // Nothing follows from a stream that fails before it begins.
        Ok(None) => return Ok((begun, ends.filter(|_| end))),
        Err(error) => return Err(begun.given_up(error, opens.closes_within).await),
    };
    let looked = guard::where_there_is_room(async || {
        let known = (position, &applied, ends.as_ref());
        let sent = (begins.as_str(), refused, begun.confirms);
        prove(source, &said.server, stand, known, sent, asks).await
    });
    let looked = async {
        // Not even begun where the opening has taken all of the time.
        if tokio::time::Instant::now() >= opens.looks_until {
            return Ok(None);
        }
        let looked = tokio::time::timeout_at(opens.looks_until, Box::pin(looked)).await;
        looked.unwrap_or(Ok(None))
    };
    let looked = looked.await;
    begun.stays = !matches!(looked, Ok(Some(Proof::Gone)));
    match looked {
        // What the stream says of its own file stands against it.
        Ok(Some(Proof::Whole { last, looked })) if begun.confirms != Some(false) => {
            begun.looked = looked;
            // The mode is ON by now, so it was before that file ends.
            begun.until = last.filter(|_| asks).map(|file| Until {
                file,
                owed: owes,
                executed,
            });
        }
        Ok(Some(Proof::Another(why, for_good))) => begun.other = Some((why, for_good)),
        // As if this stream had come to it.
        Ok(Some(Proof::Refused(error))) => {
            begun.first.clear();
            begun.first.push_back(Some(Err(error)));
        }
        // It goes on by the names alone, and so does all that follows: also where
        // the other connection fails, which releases without a place do not open.
        Ok(None | Some(Proof::Whole { .. } | Proof::Gone | Proof::Missing))
        | Err(CdcError::Mysql(_) | CdcError::SplitSource { .. }) => {
            let from = stand.passed_over(&begins, &applied);
            begun.unproven = stand.place().cloned().or(from);
        }
        Ok(Some(Proof::Waits(error))) | Err(error) => {
            return Err(begun.given_up(error, opens.closes_within).await);
        }
    }
    Ok((begun, ends.filter(|_| end)))
}

/// The source could not open a file of its log for a stream at `position`. Says
/// whether the stream only has to be opened again, which it was not `yet`.
/// Otherwise another file than the last is lost, and everything is copied.
///
/// An error where it is the last file: a copy would stand in the same one, and
/// be of no more use. So it is where the account may not ask which file is the
/// last, and it is not known which one was refused.
async fn can_be_opened(
    source: &Source,
    position: &StreamPosition,
    yet: bool,
) -> Result<bool, CdcError> {
    let asked = Box::pin(opens_by_now(source, position, yet));
    said_in_time("whether it can open its log", asked).await
}

async fn opens_by_now(
    source: &Source,
    position: &StreamPosition,
    yet: bool,
) -> Result<bool, CdcError> {
    let mut connection = pintail_probe::connect(source.pool()).await?;
    let server = server_identity(&mut connection).await;
    let end = log_end_on(&mut connection).await;
    drop(connection);
    let by_name = matches!(position.kind, PositionKind::MysqlGtid);
    let at = (position.file.as_str(), position.pos);
    let Some(end) = end else {
        // The server names a file before it refuses it.
        if !at.0.is_empty() {
            let opened = guard::opens_in_time(source, &server, at).await?;
            if opened.is_unreadable() {
                return if place::last_file(source, &server, at.0).await?.as_deref() == Some(at.0) {
                    Err(cannot_open_the_last(at.0))
                } else {
                    Ok(false)
                };
            }
        }
        // It is not known which one it was.
        return if yet {
            Err(cannot_open_the_last("a file"))
        } else {
            Ok(true)
        };
    };
    // By their names the server begins in any file, up to its last one.
    let last = (end.file.as_str(), end.pos);
    let files = if by_name || at.0 == last.0 {
        vec![last]
    } else {
        vec![last, at]
    };
    for file in files {
        let opened = guard::opens_in_time(source, &server, file).await?;
        if opened.is_unreadable() {
            return if file.0 == last.0 {
                Err(cannot_open_the_last(last.0))
            } else {
                Ok(false)
            };
        }
    }
    Ok(!yet)
}

fn cannot_open_the_last(file: &str) -> CdcError {
    let why = format!(
        "{file}, which can be the last one of the log, {}",
        place::UNREADABLE
    );
    CdcError::Mysql(std::io::Error::other(why).into())
}

/// Whether the file of `place` cannot be opened and is the last one of a log that
/// is known to `end` in it, or has none after it. A copy would stand in the same
/// file, and be of no more use.
async fn is_the_last(
    source: &Source,
    server: &SourceServer,
    (place, why): (&LogPlace, &str),
    end: Option<String>,
) -> Result<bool, CdcError> {
    if why != place::UNREADABLE {
        return Ok(false);
    }
    let last = match end {
        Some(end) => Some(end),
        None => place::last_file(source, server, &place.file).await?,
    };
    Ok(last.as_ref() == Some(&place.file))
}

async fn dump(
    connection: mysql_async::Conn,
    request: BinlogStreamRequest<'_>,
) -> Result<BinlogStream, CdcError> {
    connection
        .get_binlog_stream(request)
        .await
        .map_err(CdcError::Mysql)
}

/// The same, of a server that waits for at least a minute for what it sends to be
/// read: nobody does while the log is looked through beside it.
async fn dump_that_waits(
    mut connection: mysql_async::Conn,
    request: BinlogStreamRequest<'_>,
) -> Result<BinlogStream, CdcError> {
    let waits = "SET SESSION net_write_timeout = \
                 CAST(GREATEST(@@SESSION.net_write_timeout, 60) AS UNSIGNED)";
    // One that does not take it is read all the same, and gives up sooner.
    let _taken = connection.query_drop(waits).await;
    dump(connection, request).await
}

async fn reconnect_from_checkpoint(
    metadata: &MetaStore,
    database_id: &str,
    flavor: SourceFlavor,
    options: &CdcOptions,
    attempts: &mut usize,
    error: MysqlError,
) -> Result<StreamPosition, CdcError> {
    // The mode was changed since it was asked for. The next look waits for it.
    if is_of_the_mode(&error) {
        return Err(CdcError::Mysql(error));
    }
    if matches!(&error, MysqlError::Server(server) if server.code == 1236) {
        return Err(classify_stream_error(error));
    }
    if !options.blocking || *attempts >= options.max_reconnect_attempts {
        return Err(CdcError::Mysql(error));
    }
    let exponent = u32::try_from((*attempts).min(6))
        .map_err(|conversion| CdcError::Decode(conversion.to_string()))?;
    let delay = options
        .reconnect_initial_delay
        .saturating_mul(1_u32 << exponent)
        .min(Duration::from_secs(5));
    *attempts += 1;
    // Logged before the sleep, so a mirror stuck in backoff shows why while
    // it is still happening rather than only after it gives up. A source
    // that is only restarting is a warning, once; the reopened stream
    // reports the recovery. Anything else is an error on every attempt.
    if !pintail_probe::source_unavailable(&error) {
        pintail_log::log_error!(
            database = database_id;
            "cdc reconnect db={database_id} attempt={attempts} delay={}ms reason={error}",
            delay.as_millis(),
            attempts = *attempts
        );
    } else if *attempts == 1 {
        pintail_log::Report::new(
            pintail_log::WARN,
            "cdc.reconnect",
            "source unavailable, retrying with backoff",
        )
        .module(module_path!())
        .hashed("database", database_id)
        .awaiting_end()
        .emit(&format!(
            "cdc reconnect db={database_id} source unavailable, retrying with backoff: {error}"
        ));
    } else {
        pintail_log::log_debug!(
            "cdc reconnect db={database_id} attempt={attempts} delay={}ms reason={error}",
            delay.as_millis(),
            attempts = *attempts
        );
    }
    tokio::time::sleep(delay).await;
    let checkpoint = metadata
        .snapshot_checkpoint(database_id)?
        .ok_or_else(|| CdcError::InvalidCheckpoint("CDC position disappeared".to_owned()))?;
    StreamPosition::from_checkpoint(checkpoint, flavor)
}

fn validate_configuration(
    report: &ProbeReport,
    targets: &[CdcTarget],
    options: &CdcOptions,
) -> Result<(), CdcError> {
    // A run with no targets still has work: the CREATE events that adopt new
    // tables. Refusing it is what strands a database whose tracked tables
    // were all dropped and re-created - the dropped rows are retained rather
    // than streamed, so there is nothing to open, and without a run nothing
    // ever reads the CREATEs that would supersede them. The retained rows
    // would be served as the live table for good.
    if targets.is_empty() && !(options.auto_include_new_tables && options.new_table_root.is_some())
    {
        return Err(CdcError::InvalidConfiguration(
            "CDC requires at least one target, or a root under which to adopt new tables"
                .to_owned(),
        ));
    }
    if options.max_transaction_bytes == 0 {
        return Err(CdcError::InvalidConfiguration(
            "transaction memory cap must be non-zero".to_owned(),
        ));
    }
    if !report.capabilities.log_bin
        || !report.capabilities.row_binlog
        || !report.capabilities.full_row_image
    {
        return Err(CdcError::InvalidConfiguration(
            "source must enable ROW binlogging with FULL row images".to_owned(),
        ));
    }
    let mut names = BTreeSet::new();
    for target in targets {
        if !names.insert(in_any_case(&target.source.name)) {
            return Err(CdcError::InvalidConfiguration(format!(
                "duplicate CDC target {}",
                target.source.name
            )));
        }
        if !report
            .tables
            .iter()
            .any(|table| report.names().same(&table.name, &target.source.name))
        {
            return Err(CdcError::InvalidConfiguration(format!(
                "target {} is absent from the probe report",
                target.source.name
            )));
        }
    }
    Ok(())
}

#[derive(Default)]
struct PendingTransaction {
    mutations: Vec<PendingMutation>,
    /// Buffered: the encoder writes a token at a time and the decoder reads
    /// a byte at a time, and against the bare file each of those was a
    /// system call - a million-row transaction spent minutes in them.
    spill: Option<BufWriter<File>>,
    spilled_mutations: usize,
    discarded_targets: BTreeSet<usize>,
    retained_bytes: usize,
    ordinal: u64,
    /// The mutations its rows can make: one for a row that came or went, two
    /// for one that changed, whatever its key did, and those of the tables
    /// that were passed over too. Never less than `ordinal`.
    read: u64,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct PendingMutation {
    target_index: usize,
    row: StoredRow,
}

impl PendingTransaction {
    fn has_mutations(&self) -> bool {
        !self.mutations.is_empty() || self.spilled_mutations > 0
    }

    fn spill(
        &mut self,
        mutations: impl IntoIterator<Item = PendingMutation>,
    ) -> Result<(), CdcError> {
        if self.spill.is_none() {
            self.spill = Some(BufWriter::with_capacity(
                1 << 20,
                tempfile::tempfile()
                    .map_err(|error| CdcError::TransactionSpill(error.to_string()))?,
            ));
            let retained = std::mem::take(&mut self.mutations);
            self.write_spilled(retained)?;
            self.retained_bytes = 0;
        }
        self.write_spilled(mutations)
    }

    fn write_spilled(
        &mut self,
        mutations: impl IntoIterator<Item = PendingMutation>,
    ) -> Result<(), CdcError> {
        let file = self.spill.as_mut().ok_or_else(|| {
            CdcError::TransactionSpill("spill file was not initialized".to_owned())
        })?;
        for mutation in mutations {
            serde_json::to_writer(&mut *file, &mutation)
                .map_err(|error| CdcError::TransactionSpill(error.to_string()))?;
            file.write_all(b"\n")
                .map_err(|error| CdcError::TransactionSpill(error.to_string()))?;
            self.spilled_mutations = self.spilled_mutations.saturating_add(1);
        }
        Ok(())
    }

    /// Hands the transaction's mutations to `each` in the order they were
    /// staged, reading a spilled transaction back one row at a time: it
    /// spilled because it does not fit in memory, and reading it back whole
    /// at its commit held it there anyway.
    fn for_each_mutation(
        &mut self,
        mut each: impl FnMut(PendingMutation) -> Result<(), CdcError>,
    ) -> Result<(), CdcError> {
        if let Some(spill) = &mut self.spill {
            spill
                .flush()
                .and_then(|()| spill.get_mut().rewind())
                .map_err(|error| CdcError::TransactionSpill(error.to_string()))?;
            let file = BufReader::with_capacity(1 << 20, spill.get_mut());
            for mutation in
                serde_json::Deserializer::from_reader(file).into_iter::<PendingMutation>()
            {
                let mutation =
                    mutation.map_err(|error| CdcError::TransactionSpill(error.to_string()))?;
                if !self.discarded_targets.contains(&mutation.target_index) {
                    each(mutation)?;
                }
            }
        }
        for mutation in std::mem::take(&mut self.mutations) {
            if !self.discarded_targets.contains(&mutation.target_index) {
                each(mutation)?;
            }
        }
        Ok(())
    }
}

/// Gives every column new to `previous` an ID no generation of the table has
/// used. Stable IDs continue from the highest of the columns the table has
/// now, so a column dropped and then added again under its old name got the
/// dropped one's ID back - and older segments still hold the dropped values
/// under it, which the new column then read. The schema history records every
/// generation's columns, so its highest ID is the floor.
fn renumber_readded_columns(
    metadata: &MetaStore,
    database_id: &str,
    previous: &SourceTable,
    mut source: SourceTable,
) -> Result<SourceTable, CdcError> {
    let floor = metadata
        .schema_history(database_id, &previous.name)?
        .iter()
        .filter_map(|record| {
            serde_json::from_str::<Vec<pintail_probe::SourceColumn>>(&record.columns_json).ok()
        })
        .flatten()
        .map(|column| column.id)
        .chain(previous.columns.iter().map(|column| column.id))
        .max()
        .unwrap_or(0);
    let mut next_id = floor;
    for column in &mut source.columns {
        let known = previous
            .columns
            .iter()
            .any(|existing| existing.name.eq_ignore_ascii_case(&column.name));
        if !known && column.id <= floor {
            next_id = next_id
                .checked_add(1)
                .ok_or_else(|| CdcError::Ddl("stable column ID space is exhausted".to_owned()))?;
            column.id = next_id;
        }
    }
    Ok(source)
}

/// A row image the tracked table cannot place, with no schema statement in
/// the stream to say what changed.
///
/// The source's table moved by a route the stream does not carry. Its
/// current shape is no evidence of the shape this row was written in - more
/// changes may have followed - so adopting it could read this row and the
/// ones after it into the wrong columns. The table is left to the quarantine
/// that follows and is copied again; this says why first.
fn decline_schema_drift(
    database_id: &str,
    target: &CdcTarget,
    table_map: &mysql_async::binlog::events::TableMapEvent<'_>,
) {
    let table = &target.source.name;
    let row_columns = usize::try_from(table_map.columns_count()).unwrap_or(usize::MAX);
    // A repair the mirror makes by itself: a warning, once. A copy that
    // cannot be started is the error, where it is started.
    pintail_log::report!(
        pintail_log::WARN,
        "schema.drift",
        database = database_id, table = table;
        "table copied again db={database_id} table={table}: a row image of {row_columns} \
         columns meets a tracked table of {} and no schema statement says what changed; \
         the source's present shape is no evidence of the shape the row was written in",
        target.source.columns.len()
    );
}

/// Says how each column a schema change added in place was filled for the
/// rows stored before it: the line that tells an operator the table was not
/// recopied, and with what its old rows now read.
fn log_added_fills(database_id: &str, table: &str, fills: &[(String, added_fill::FillKind)]) {
    for (column, kind) in fills {
        pintail_log::log_info!(
            "cdc column added in place db={database_id} table={table} column={column} \
             fill={kind:?}"
        );
    }
}

/// One rows event and everything its rows are staged with.
struct RowsEventContext<'a> {
    rows_event: &'a RowsEventData<'a>,
    table_map: &'a mysql_async::binlog::events::TableMapEvent<'a>,
    source: &'a SourceTable,
    alignment: &'a RowAlignment,
    target_index: usize,
    position: &'a StreamPosition,
    event_position: u64,
    event_type: u8,
    database_id: &'a str,
    metadata: &'a MetaStore,
    maximum_bytes: usize,
}

impl RowsEventContext<'_> {
    /// The table-map ordinals the before and after images carry.
    fn present(&self) -> (Vec<usize>, Vec<usize>) {
        let columns = usize::try_from(self.rows_event.num_columns()).unwrap_or(usize::MAX);
        (
            self.rows_event
                .columns_before_image()
                .map_or_else(Vec::new, |bits| {
                    image_ordinals(bits.iter().map(|bit| *bit), columns)
                }),
            self.rows_event
                .columns_after_image()
                .map_or_else(Vec::new, |bits| {
                    image_ordinals(bits.iter().map(|bit| *bit), columns)
                }),
        )
    }

    /// Records a row the table cannot take and marks the table for resync.
    fn refuse(&self, row_index: usize, error: &str) -> Result<(), CdcError> {
        record_dlq(
            self.metadata,
            self.database_id,
            &self.source.name,
            self.position,
            EventLocation {
                position: self.event_position,
                event_type: self.event_type,
                row_index,
            },
            error,
        )?;
        self.metadata
            .mark_table_needs_resync(self.database_id, &self.source.name, error)?;
        Ok(())
    }
}

/// Rows events read by their table's plan, and those left to the general
/// decoder, since the process started.
static PLANNED_EVENTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static GENERAL_EVENTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Plans compiled since the process started: one per table map and schema,
/// however many events and rows it then reads.
static PLANS_COMPILED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many rows events were read by a compiled plan, how many by the
/// general decoder, and how many plans were compiled, in that order.
#[must_use]
pub fn row_decode_counters() -> (u64, u64, u64) {
    (
        PLANNED_EVENTS.load(Ordering::Relaxed),
        GENERAL_EVENTS.load(Ordering::Relaxed),
        PLANS_COMPILED.load(Ordering::Relaxed),
    )
}

/// The plan this event's rows are read with, compiled when the table map or
/// the schema is not the one the kept plan was compiled for.
///
/// `None` leaves the event to the general decoder: a partial-JSON update,
/// whose after image is a list of edits rather than values; a change to a
/// table without a stable key, which is refused row by row; and a table map
/// the plan cannot follow.
fn planned_rows<'a>(
    plans: &'a mut HashMap<usize, RowPlan>,
    rows_event: &RowsEventData<'_>,
    table_map: &mysql_async::binlog::events::TableMapEvent<'_>,
    source: &SourceTable,
    alignment: &RowAlignment,
    target_index: usize,
) -> Option<&'a RowPlan> {
    let general = matches!(rows_event, RowsEventData::PartialUpdateRowsEvent(_))
        || (source.key.mode == KeyMode::AppendRowId && rows_event.columns_before_image().is_some());
    if !general
        && !plans
            .get(&target_index)
            .is_some_and(|plan| plan.matches(source, table_map))
    {
        match RowPlan::build(source, table_map, alignment) {
            Some(plan) => {
                PLANS_COMPILED.fetch_add(1, Ordering::Relaxed);
                plans.insert(target_index, plan);
            }
            None => {
                plans.remove(&target_index);
            }
        }
    }
    let plan = if general {
        None
    } else {
        plans.get(&target_index)
    };
    let counter = if plan.is_some() {
        &PLANNED_EVENTS
    } else {
        &GENERAL_EVENTS
    };
    counter.fetch_add(1, Ordering::Relaxed);
    plan
}

/// Stages every row of an event its table's plan reads.
///
/// An update's before image is read for its key alone: the row it describes
/// is replaced by the after image, and its other values matter only when
/// the key moved and the old row needs a tombstone, which is then read
/// again in full.
fn read_rows_event(
    event: &RowsEventContext<'_>,
    plan: &RowPlan,
    pending: &mut PendingTransaction,
    key_image: &mut Vec<Value>,
) -> Result<bool, CdcError> {
    let (before_present, after_present) = event.present();
    let has_before = event.rows_event.columns_before_image().is_some();
    let has_after = event.rows_event.columns_after_image().is_some();
    let mut data = event.rows_event.rows_data();
    // Debug builds read every row the general way as well and require the
    // same answer from both.
    let mut reference = cfg!(debug_assertions).then(|| event.rows_event.rows(event.table_map));
    let mut failed = false;
    let mut row_index = 0_usize;
    while !data.is_empty() {
        let before_start = data;
        let mut refused = None;
        let mut before = None;
        if has_before {
            // A delete keeps the whole row; an update needs the key.
            let mut values = Vec::new();
            let image = if has_after {
                &mut *key_image
            } else {
                &mut values
            };
            match plan.read_image(&before_present, &mut data, has_after, image) {
                Ok(Ok(())) => match plan.key(image) {
                    Ok(key) => before = Some((key, values)),
                    Err(error) => refused = Some(error),
                },
                Ok(Err(error)) => refused = Some(error),
                Err(error) => {
                    // The image cannot be followed, so neither can the rows
                    // behind it.
                    event.refuse(row_index, &error.to_string())?;
                    failed = true;
                    break;
                }
            }
        }
        let mut after = None;
        if has_after {
            let mut values = Vec::new();
            match plan.read_image(&after_present, &mut data, false, &mut values) {
                Ok(Ok(())) => after = Some(values),
                Ok(Err(error)) => {
                    refused.get_or_insert(error);
                }
                Err(error) => {
                    event.refuse(row_index, &error.to_string())?;
                    failed = true;
                    break;
                }
            }
        }
        let reference_row = reference.as_mut().and_then(Iterator::next);
        let staged = if let Some(error) = refused {
            Err(error)
        } else {
            if let Some(Ok(row)) = reference_row {
                assert_same_row(
                    event,
                    row,
                    (&before_present, &after_present),
                    before.as_ref(),
                    after.as_ref(),
                );
            }
            stage_read_row(
                event,
                plan,
                before,
                after,
                (before_start, &before_present),
                pending,
            )
        };
        if let Err(error) = staged {
            event.refuse(row_index, &error.to_string())?;
            failed = true;
        }
        row_index += 1;
    }
    if failed {
        discard_target_mutations(pending, event.target_index);
    }
    Ok(failed)
}

/// Debug builds only: the general decoder's reading of a row the plan read.
fn assert_same_row(
    event: &RowsEventContext<'_>,
    (before_row, after_row): (Option<BinlogRow>, Option<BinlogRow>),
    (before_present, after_present): (&[usize], &[usize]),
    before: Option<&(pintail_types::PrimaryKey, Vec<Value>)>,
    after: Option<&Vec<Value>>,
) {
    let table = &event.source.name;
    let general = |row: Option<BinlogRow>, present: &[usize]| {
        row.map(|row| decode_row(event.source, row, event.alignment, present))
            .transpose()
            .unwrap_or_else(|error| {
                panic!("{table}: the plan read a row image refused with {error}")
            })
    };
    let general_after = general(after_row, after_present);
    assert_eq!(
        format!("{after:?}"),
        format!("{general_after:?}"),
        "{table}: the plan and the general decoder read different after images"
    );
    let general_before = general(before_row, before_present);
    let general_key = general_before
        .as_ref()
        .map(|values| physical_key(event.source, values).expect("the plan found a key"));
    assert_eq!(
        before.map(|(key, _)| key),
        general_key.as_ref(),
        "{table}: the plan and the general decoder read different keys"
    );
    if after.is_none() {
        assert_eq!(
            format!("{:?}", before.map(|(_, values)| values)),
            format!("{general_before:?}"),
            "{table}: the plan and the general decoder read different before images"
        );
    }
}

/// Turns one row the plan read into versioned mutations, as
/// [`stage_row_change`] does for one the general decoder read.
fn stage_read_row(
    event: &RowsEventContext<'_>,
    plan: &RowPlan,
    before: Option<(pintail_types::PrimaryKey, Vec<Value>)>,
    after: Option<Vec<Value>>,
    (mut before_image, before_present): (&[u8], &[usize]),
    pending: &mut PendingTransaction,
) -> Result<(), CdcError> {
    let target_index = event.target_index;
    let position = event.position;
    pending.read += mutations_of(before.is_some(), after.is_some());
    let version = position.version(event.event_position, pending.ordinal)?;
    let (first, second) = match (before, after) {
        (None, Some(values)) => {
            let key = if event.source.key.mode == KeyMode::AppendRowId {
                insert_key(event.source, &values, version)?
            } else {
                plan.key(&values)?
            };
            (StoredRow::new(key, values, version, false), None)
        }
        (Some((key, values)), None) => (StoredRow::new(key, values, version, true), None),
        (Some((before_key, _)), Some(values)) => {
            let after_key = plan.key(&values)?;
            if before_key == after_key {
                (StoredRow::new(after_key, values, version, false), None)
            } else {
                // The key moved: the old row leaves a tombstone holding the
                // values it had, and the new one takes the next ordinal.
                let mut before_values = Vec::new();
                plan.read_image(before_present, &mut before_image, false, &mut before_values)??;
                let ordinal = pending
                    .ordinal
                    .checked_add(1)
                    .ok_or_else(|| CdcError::Decode("mutation ordinal overflowed".to_owned()))?;
                (
                    StoredRow::new(before_key, before_values, version, true),
                    Some(StoredRow::new(
                        after_key,
                        values,
                        position.version(event.event_position, ordinal)?,
                        false,
                    )),
                )
            }
        }
        (None, None) => {
            return Err(CdcError::Decode(
                "row event contains neither before nor after image".to_owned(),
            ));
        }
    };
    push_mutations(
        pending,
        PendingMutation {
            target_index,
            row: first,
        },
        second.map(|row| PendingMutation { target_index, row }),
        event.maximum_bytes,
        position.ordinal_budget(),
    )
}

fn decode_rows_event(
    event: &RowsEventContext<'_>,
    pending: &mut PendingTransaction,
) -> Result<bool, CdcError> {
    let mut failed = false;
    let (before_present, after_present) = event.present();
    for (row_index, row) in event.rows_event.rows(event.table_map).enumerate() {
        let row = match row {
            Ok(row) => row,
            Err(error) => {
                event.refuse(row_index, &error.to_string())?;
                failed = true;
                continue;
            }
        };
        if let Err(error) = decode_row_pair(
            event.source,
            event.alignment,
            event.target_index,
            row,
            (&before_present, &after_present),
            event.position,
            event.event_position,
            pending,
            event.maximum_bytes,
        ) {
            event.refuse(row_index, &error.to_string())?;
            failed = true;
        }
    }
    if failed {
        discard_target_mutations(pending, event.target_index);
    }
    Ok(failed)
}

fn discard_target_mutations(pending: &mut PendingTransaction, target_index: usize) {
    pending.discarded_targets.insert(target_index);
    let mut removed_bytes = 0_usize;
    pending.mutations.retain(|mutation| {
        if mutation.target_index == target_index {
            removed_bytes = removed_bytes
                .saturating_add(mutation.row.estimated_bytes())
                .saturating_add(std::mem::size_of::<PendingMutation>());
            false
        } else {
            true
        }
    });
    pending.retained_bytes = pending.retained_bytes.saturating_sub(removed_bytes);
}

#[allow(clippy::too_many_arguments)]
fn decode_row_pair(
    source: &SourceTable,
    alignment: &RowAlignment,
    target_index: usize,
    (before, after): (Option<BinlogRow>, Option<BinlogRow>),
    (before_present, after_present): (&[usize], &[usize]),
    position: &StreamPosition,
    event_position: u64,
    pending: &mut PendingTransaction,
    maximum_bytes: usize,
) -> Result<(), CdcError> {
    // A keyless table refuses before decoding: the refusal must not depend on
    // whether the image happens to decode.
    if before.is_some() && source.key.mode == KeyMode::AppendRowId {
        return Err(keyless_change_error(source, after.is_some()));
    }
    let before = before
        .map(|row| decode_row(source, row, alignment, before_present))
        .transpose()?;
    let after = after
        .map(|row| decode_row(source, row, alignment, after_present))
        .transpose()?;
    stage_row_change(
        source,
        target_index,
        (before, after),
        position,
        event_position,
        pending,
        maximum_bytes,
    )
}

/// Turns one decoded row change into versioned store mutations on the open
/// transaction: an insert is a live row, a delete a tombstone at the old key,
/// and an update that moves the key a tombstone followed by the new row at
/// the next ordinal. Versions come from the stream position alone, so
/// replaying the same events stages the same mutations.
fn stage_row_change(
    source: &SourceTable,
    target_index: usize,
    (before, after): (Option<Vec<Value>>, Option<Vec<Value>>),
    position: &StreamPosition,
    event_position: u64,
    pending: &mut PendingTransaction,
    maximum_bytes: usize,
) -> Result<(), CdcError> {
    pending.read += mutations_of(before.is_some(), after.is_some());
    match (before, after) {
        (None, Some(values)) => {
            let version = position.version(event_position, pending.ordinal)?;
            let key = insert_key(source, &values, version)?;
            push_mutations(
                pending,
                PendingMutation {
                    target_index,
                    row: StoredRow::new(key, values, version, false),
                },
                None,
                maximum_bytes,
                position.ordinal_budget(),
            )
        }
        (Some(values), None) => {
            if source.key.mode == KeyMode::AppendRowId {
                return Err(keyless_change_error(source, false));
            }
            let key = physical_key(source, &values)?;
            push_mutations(
                pending,
                PendingMutation {
                    target_index,
                    row: StoredRow::new(
                        key,
                        values,
                        position.version(event_position, pending.ordinal)?,
                        true,
                    ),
                },
                None,
                maximum_bytes,
                position.ordinal_budget(),
            )
        }
        (Some(before_values), Some(after_values)) => {
            if source.key.mode == KeyMode::AppendRowId {
                return Err(keyless_change_error(source, true));
            }
            let before_key = physical_key(source, &before_values)?;
            let after_key = physical_key(source, &after_values)?;
            let tombstone = if before_key == after_key {
                None
            } else {
                Some(PendingMutation {
                    target_index,
                    row: StoredRow::new(
                        before_key,
                        before_values,
                        position.version(event_position, pending.ordinal)?,
                        true,
                    ),
                })
            };
            let ordinal = pending
                .ordinal
                .checked_add(u64::from(tombstone.is_some()))
                .ok_or_else(|| CdcError::Decode("mutation ordinal overflowed".to_owned()))?;
            let after = PendingMutation {
                target_index,
                row: StoredRow::new(
                    after_key,
                    after_values,
                    position.version(event_position, ordinal)?,
                    false,
                ),
            };
            let (first, second) = match tombstone {
                Some(tombstone) => (tombstone, Some(after)),
                None => (after, None),
            };
            push_mutations(
                pending,
                first,
                second,
                maximum_bytes,
                position.ordinal_budget(),
            )
        }
        (None, None) => Err(CdcError::Decode(
            "row event contains neither before nor after image".to_owned(),
        )),
    }
}

fn keyless_change_error(source: &SourceTable, update: bool) -> CdcError {
    CdcError::Decode(format!(
        "{} {} has no stable source key and requires resnapshot",
        source.name,
        if update { "UPDATE" } else { "DELETE" }
    ))
}

/// The mutations the rows of an event can make: see
/// [`PendingTransaction::read`]. For the events whose rows are not staged.
fn mutations_read(
    rows_event: &RowsEventData<'_>,
    table_map: &mysql_async::binlog::events::TableMapEvent<'_>,
) -> u64 {
    rows_event
        .rows(table_map)
        .map_while(Result::ok)
        .map(|(before, after)| mutations_of(before.is_some(), after.is_some()))
        .sum()
}

const fn mutations_of(before: bool, after: bool) -> u64 {
    if before && after { 2 } else { 1 }
}

/// Goes on past rows of the mirrored database that are not stored: those of
/// a table that is not followed, or held still, or waiting for its copy. They
/// can make `read` mutations, and their transaction takes the versions it
/// would take with them stored: see [`StreamPosition::close_transaction`].
fn pass_over(position: &mut StreamPosition, pending: &mut PendingTransaction, read: u64) {
    position.touched = true;
    pending.read += read;
}

/// Adds the one or two mutations of a row change to the open transaction.
fn push_mutations(
    pending: &mut PendingTransaction,
    first: PendingMutation,
    second: Option<PendingMutation>,
    maximum_bytes: usize,
    ordinal_budget: u64,
) -> Result<(), CdcError> {
    let next_ordinal = pending
        .ordinal
        .checked_add(1 + u64::from(second.is_some()))
        .ok_or_else(|| CdcError::Decode("mutation ordinal overflowed".to_owned()))?;
    // This gate fired at u16::MAX regardless of mode even after the GTID
    // version layout grew its 24-bit ordinal - the browser soak's 65,536-row
    // transaction quarantined HERE while version() stood ready to encode it.
    if next_ordinal > ordinal_budget {
        return Err(CdcError::Decode(format!(
            "one source transaction exceeds {ordinal_budget} row mutations"
        )));
    }
    let added_bytes = std::iter::once(&first)
        .chain(&second)
        .fold(0_usize, |bytes, mutation| {
            bytes
                .saturating_add(mutation.row.estimated_bytes())
                .saturating_add(std::mem::size_of::<PendingMutation>())
        });
    if pending.spill.is_some() || pending.retained_bytes.saturating_add(added_bytes) > maximum_bytes
    {
        pending.spill(std::iter::once(first).chain(second))?;
    } else {
        pending.retained_bytes = pending.retained_bytes.saturating_add(added_bytes);
        pending.mutations.push(first);
        pending.mutations.extend(second);
    }
    pending.ordinal = next_ordinal;
    Ok(())
}

/// Most source transactions one batch carries.
const BATCH_TRANSACTIONS: usize = 16_384;
/// Row bytes a batch carries before it is written out whatever its age. A
/// table's share of a batch is one WAL record, and this keeps a batch of
/// small transactions well under the record limit.
const BATCH_BYTES: usize = 32 * 1024 * 1024;
/// Longest a closed transaction waits in the batch while the stream keeps
/// delivering. It bounds how stale a query can be on a mirror that is
/// behind; one that has caught up flushes as soon as the stream goes quiet.
const BATCH_AGE: Duration = Duration::from_millis(250);
/// How long a blocking stream waits before it asks a source again that
/// lacked transactions applied here.
const LOOK_AGAIN: Duration = Duration::from_secs(5);
/// Row bytes of a spilled transaction held in memory while it is stored.
/// Past this, the table holding the most is written out as segments its
/// readers do not see until the transaction's batch is stored.
const STAGE_BYTES: usize = 32 * 1024 * 1024;
/// Rows from which a batch is stored on another thread while the stream is
/// read ahead of it. Below it the hand-over costs more than the overlap
/// gains, and the batch is stored where it stands.
const READ_AHEAD_ROWS: usize = 4_096;

/// How often a new table is copied for one `CREATE` while the source goes on
/// changing it. After that it is set aside, and the repair copies it.
const COPIES_OF_A_NEW_TABLE: usize = 3;

/// [`READ_AHEAD_ROWS`], or `PINTAIL_CDC_READ_AHEAD_ROWS` when a harness sets
/// it: at 1, every batch of a stream is stored off the stream, which is how
/// the recovery harness puts that path under its kills.
fn read_ahead_rows() -> usize {
    static ROWS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *ROWS.get_or_init(|| {
        std::env::var("PINTAIL_CDC_READ_AHEAD_ROWS")
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .map_or(READ_AHEAD_ROWS, |rows| rows.max(1))
    })
}

/// Batches stored off the stream since the process started.
static BATCHES_READ_AHEAD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many batches were stored on another thread while the stream was read
/// ahead of them, since the process started.
#[must_use]
pub fn batches_read_ahead() -> u64 {
    BATCHES_READ_AHEAD.load(Ordering::Relaxed)
}

/// Followed catch-ups whose window closed while the source still held
/// events the stream had not handed over, since the process started.
static FOLLOWS_EXTENDED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Catch-ups that gave up on a source that sent nothing for a whole
/// `stream_stall`, since the process started.
static STREAMS_STALLED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Reads of the end of the source's log that did not answer within
/// `stream_stall`, since the process started.
static LOG_END_UNANSWERED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many followed catch-ups stayed on their stream past their window
/// because the source had written more than the stream had handed over.
#[must_use]
pub fn follows_extended() -> u64 {
    FOLLOWS_EXTENDED.load(Ordering::Relaxed)
}

/// How many catch-ups ended because their source sent nothing for a whole
/// `stream_stall` while they were owed an event.
#[must_use]
pub fn streams_stalled() -> u64 {
    STREAMS_STALLED.load(Ordering::Relaxed)
}

/// How many reads of the end of the source's log went unanswered within
/// `stream_stall`.
#[must_use]
pub fn log_end_unanswered() -> u64 {
    LOG_END_UNANSWERED.load(Ordering::Relaxed)
}

/// Threads one flush spreads its tables over.
const FLUSH_WORKERS: usize = 8;
/// Rows below which a flush writes its tables one after another: starting
/// threads costs more than encoding a few rows.
const PARALLEL_INGEST_ROWS: usize = 512;

/// Whole source transactions closed by the stream and not yet stored.
///
/// A transaction enters only at its commit, so the batch never holds part of
/// one, and each table receives its share as a single WAL record: a reader
/// sees every transaction of the batch on that table or none of them.
#[derive(Default)]
struct ApplyBatch {
    /// Rows per target, in source commit order.
    rows: BTreeMap<usize, Vec<StoredRow>>,
    transactions: usize,
    mutations: usize,
    bytes: usize,
    highest_version: Option<u64>,
    opened: Option<Instant>,
    /// The earliest source timestamp among the closed transactions, in Unix
    /// seconds.
    oldest_event: Option<u32>,
    /// Where the last closed transaction ended: the position the batch's
    /// checkpoint records.
    file: String,
    pos: u64,
    /// Targets holding staged pieces of a spilled transaction. Storing the
    /// batch publishes them, and the batch is due as soon as it has any.
    staged: BTreeSet<usize>,
    /// Parent keys this batch deleted or moved, queued with its checkpoint
    /// for the cascade pass of the flagged children that reference them.
    cascade_keys: Vec<CascadeKeyRecord>,
    /// Per target, the flagged children whose foreign-key actions follow
    /// its rows; computed once per batch.
    cascade_watchers: Option<Vec<Vec<String>>>,
    /// Settings a schema statement established without writing a schema
    /// generation, committed with the checkpoint that passes it.
    settings: Vec<(String, String)>,
}

/// Whether an `ON DELETE`/`ON UPDATE` rule changes child rows without a
/// row event of their own.
fn invisible_fk_rule(rule: &str) -> bool {
    rule.eq_ignore_ascii_case("CASCADE") || rule.eq_ignore_ascii_case("SET NULL")
}

/// Collects, while a transaction is sealed, the parent keys its rows deleted
/// or moved on tables that flagged children watch.
struct CascadeRecorder<'a> {
    watchers: &'a [Vec<String>],
    names: Vec<String>,
    /// The version of the last tombstone each watched target took: a live
    /// row one ordinal after it is the new key of a moved row (or a REPLACE
    /// inserting again), whose children an `ON UPDATE CASCADE` may have
    /// moved into it.
    last_tombstone: HashMap<usize, u64>,
    keys: Vec<CascadeKeyRecord>,
}

impl<'a> CascadeRecorder<'a> {
    /// `None` when no target has a watching child, so the seal costs
    /// nothing more.
    fn new(watchers: &'a [Vec<String>], names: impl FnOnce() -> Vec<String>) -> Option<Self> {
        watchers
            .iter()
            .any(|children| !children.is_empty())
            .then(|| Self {
                watchers,
                names: names(),
                last_tombstone: HashMap::new(),
                keys: Vec::new(),
            })
    }

    fn observe(&mut self, target_index: usize, row: &StoredRow) -> Result<(), CdcError> {
        let Some(children) = self.watchers.get(target_index) else {
            return Ok(());
        };
        if children.is_empty() {
            return Ok(());
        }
        let version = row.version();
        let follows_tombstone = self
            .last_tombstone
            .get(&target_index)
            .is_some_and(|tombstone| tombstone.checked_add(1) == Some(version));
        if row.is_deleted() || follows_tombstone {
            let key_json = serde_json::to_string(row.key())
                .map_err(|error| CdcError::Decode(error.to_string()))?;
            for child in children {
                self.keys.push(CascadeKeyRecord {
                    child: child.clone(),
                    parent: self.names[target_index].clone(),
                    key_json: key_json.clone(),
                });
            }
        }
        if row.is_deleted() {
            self.last_tombstone.insert(target_index, version);
        } else {
            self.last_tombstone.remove(&target_index);
        }
        Ok(())
    }
}

/// Per target, the flagged child tables with a `CASCADE` or `SET NULL`
/// foreign key referencing it. `MySQL` applies those actions inside the
/// storage engine and writes no row event for the children, so the parent's
/// own delete and key-moving events are the only trace of them a stream
/// sees.
fn cascade_watchers(targets: &[CdcTarget]) -> Vec<Vec<String>> {
    source_watchers(
        &targets
            .iter()
            .map(|target| &target.source)
            .collect::<Vec<_>>(),
    )
}

/// Whether rows of `child` change with `parent`'s without an event.
fn cascades_from(child: &SourceTable, parent: &str) -> bool {
    child.requires_reconciliation
        && child.foreign_keys.iter().any(|key| {
            same_in_any_case(&key.referenced_table, parent)
                && (invisible_fk_rule(&key.delete_rule) || invisible_fk_rule(&key.update_rule))
        })
}

/// [`cascade_watchers`] over the tables' descriptions alone.
fn source_watchers(sources: &[&SourceTable]) -> Vec<Vec<String>> {
    sources
        .iter()
        .map(|parent| {
            sources
                .iter()
                .filter(|child| cascades_from(child, &parent.name))
                .map(|child| child.name.clone())
                .collect()
        })
        .collect()
}

/// What closing a transaction asks of the tables it touched.
trait SealTables {
    /// See [`cascade_watchers`].
    fn watchers(&self) -> Vec<Vec<String>>;
    /// Source names, by target index.
    fn names(&self) -> Vec<String>;
    /// Drops the pieces a failed spilled transaction left staged.
    fn discard_staged(&mut self);
    /// Stages rows of a spilled transaction in table `index`.
    fn stage(&mut self, index: usize, rows: Vec<StoredRow>) -> Result<(), CdcError>;
}

impl SealTables for Vec<CdcTarget> {
    fn watchers(&self) -> Vec<Vec<String>> {
        cascade_watchers(self)
    }

    fn names(&self) -> Vec<String> {
        self.iter()
            .map(|target| target.source.name.clone())
            .collect()
    }

    fn discard_staged(&mut self) {
        for target in self.iter_mut() {
            target.store.discard_staged();
        }
    }

    fn stage(&mut self, index: usize, rows: Vec<StoredRow>) -> Result<(), CdcError> {
        stage_rows(self, index, rows)
    }
}

/// The tables of a stream while their stores are away being written: enough
/// to close a transaction that fits in memory, which is all the stream
/// closes in that time. A spilled one waits for the stores to come back.
struct TablesAway<'a>(&'a [SourceTable]);

impl SealTables for TablesAway<'_> {
    fn watchers(&self) -> Vec<Vec<String>> {
        source_watchers(&self.0.iter().collect::<Vec<_>>())
    }

    fn names(&self) -> Vec<String> {
        self.0.iter().map(|source| source.name.clone()).collect()
    }

    fn discard_staged(&mut self) {}

    fn stage(&mut self, _index: usize, _rows: Vec<StoredRow>) -> Result<(), CdcError> {
        Err(CdcError::TransactionSpill(
            "a spilled transaction was sealed while its tables were being stored".to_owned(),
        ))
    }
}

impl ApplyBatch {
    const fn is_empty(&self) -> bool {
        self.transactions == 0
    }

    /// Whether the batch has grown or aged enough to be written out. A
    /// commit budget makes every transaction its own batch: the budget
    /// exists so a caller can stop after exactly that many.
    fn is_due(&self, commit_budget: Option<usize>) -> bool {
        !self.is_empty()
            && (commit_budget.is_some()
                || !self.staged.is_empty()
                || self.transactions >= BATCH_TRANSACTIONS
                || self.bytes >= BATCH_BYTES
                || self
                    .opened
                    .is_some_and(|opened| opened.elapsed() >= BATCH_AGE))
    }
}

/// The last position the checkpoint durably holds, and the highest row
/// version stored when it was taken.
#[derive(Default)]
struct DurablePoint {
    file: String,
    pos: u64,
    floor: u64,
    /// The version carry the checkpoint holds.
    carry: u64,
    /// The highest row version stored when the stream resumed. Above
    /// `floor`, those rows were written by an apply that died before its
    /// checkpoint, and the stream is replaying them: every apply intent and
    /// every checkpoint until the replay passes them has to keep naming
    /// them, or a second crash finds them unaccounted for.
    stored_at_resume: u64,
    /// The place in a server's log it stands for, where that was recorded.
    place: Option<LogPlace>,
}

impl DurablePoint {
    /// The intent of an apply from this point that writes up to `highest`.
    /// A replay's batch may end below rows the dead process stored past the
    /// same checkpoint; the intent still has to cover those.
    fn intent(&self, highest: u64) -> CdcApplyIntent {
        CdcApplyIntent {
            floor: self.floor,
            highest: highest.max(self.stored_at_resume),
            binlog_file: self.file.clone(),
            binlog_pos: self.pos,
        }
    }

    /// What a checkpoint at `file`:`pos` with `floor` leaves of the rows a
    /// dead process stored: a checkpoint part-way through a replay leaves
    /// the rest above it, named against the new position.
    fn unfinished_past(&self, floor: u64, file: &str, pos: u64) -> Option<CdcApplyIntent> {
        (self.stored_at_resume > floor).then(|| CdcApplyIntent {
            floor,
            highest: self.stored_at_resume,
            binlog_file: file.to_owned(),
            binlog_pos: pos,
        })
    }
}

/// Where one catch-up's time went, for the debug line that ends it.
#[derive(Default)]
struct PhaseTimes {
    batches: usize,
    /// Batches stored on another thread while the stream was read ahead.
    read_ahead: usize,
    read: Duration,
    decode: Duration,
    ingest: Duration,
    sync: Duration,
    checkpoint: Duration,
}

impl PhaseTimes {
    /// Adds what a batch stored elsewhere spent.
    fn absorb(&mut self, other: &Self) {
        self.batches += other.batches;
        self.ingest += other.ingest;
        self.sync += other.sync;
        self.checkpoint += other.checkpoint;
    }
}

impl std::fmt::Display for PhaseTimes {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "batches={} read_ahead={} read_ms={} decode_ms={} ingest_ms={} sync_ms={} \
             checkpoint_ms={}",
            self.batches,
            self.read_ahead,
            self.read.as_millis(),
            self.decode.as_millis(),
            self.ingest.as_millis(),
            self.sync.as_millis(),
            self.checkpoint.as_millis()
        )
    }
}

/// What one flush made durable.
struct FlushedBatch {
    transactions: usize,
    mutations: usize,
    oldest_event: Option<u32>,
    checkpoint: CdcCheckpoint,
}

/// The end of a source's log, as the source reported it.
#[derive(Clone, Debug)]
struct SourceLogEnd {
    /// The file and position a stream reaches once it has read everything
    /// written so far.
    file: String,
    pos: u64,
    /// The transactions the source had executed, when it numbers them.
    gtid_set: Option<MysqlGtidSet>,
    /// The source's clock less this host's, in milliseconds.
    clock_offset_ms: Option<i64>,
    /// The replica held a transaction the source did not name when it was
    /// asked: it followed another server, which is gone.
    diverged: bool,
}

/// Orders positions in one server's log. A log's number outgrows its zero
/// padding, and only the longer name is then the later one.
fn log_order(file: &str, pos: u64) -> (usize, &str, u64) {
    (file.len(), file, pos)
}

/// Where in its source's log a copy was read, to be kept and handed to
/// [`copy_passed`]. `None` when the source did not say. The transactions are
/// enough where they have names that can be compared: an account that may not
/// ask where the log ends is told those all the same.
#[must_use]
pub fn copy_place(captured: &SnapshotPosition) -> Option<String> {
    let (gtid_set, file, pos) = match captured {
        SnapshotPosition::Gtid {
            set,
            file: Some(file),
            position: Some(pos),
        } => (Some(set), Some(file), Some(pos)),
        SnapshotPosition::Gtid { set, .. } if MysqlGtidSet::parse(set).is_ok() => {
            (Some(set), None, None)
        }
        SnapshotPosition::FilePosition { file, position } => (None, Some(file), Some(position)),
        SnapshotPosition::Gtid { .. } | SnapshotPosition::Unavailable => return None,
    };
    Some(json!({"file": file, "pos": pos, "gtid_set": gtid_set}).to_string())
}

/// Whether a stream at `checkpoint` has nothing left to read that a copy made
/// at `place` holds.
///
/// By the names of transactions where both have them: files and offsets are
/// one server's own, and say nothing after a failover. Else by the order of
/// one series of log files. A place that cannot be compared is not passed;
/// whoever waits for one has to end the wait when the stream has read to the
/// end of the source's log.
#[must_use]
pub fn copy_passed(place: &str, checkpoint: &SnapshotCheckpointRecord) -> bool {
    let Ok(place) = serde_json::from_str::<serde_json::Value>(place) else {
        return false;
    };
    let names = |set: Option<&str>| set.and_then(|set| MysqlGtidSet::parse(set).ok());
    if let (Some(held), Some(applied)) = (
        names(place["gtid_set"].as_str()),
        names(checkpoint.gtid_set.as_deref()),
    ) {
        return held.missing_from(&applied) == 0;
    }
    let series = |file: &str| file.rsplit_once('.').map(|(series, _)| series.to_owned());
    match (
        place["file"].as_str(),
        place["pos"].as_u64(),
        checkpoint.binlog_file.as_deref(),
        checkpoint.binlog_pos,
    ) {
        (Some(file), Some(pos), Some(read), Some(read_to)) => {
            series(file) == series(read) && log_order(read, read_to) >= log_order(file, pos)
        }
        _ => false,
    }
}

impl SourceLogEnd {
    /// This end as the source named it to a replica at `position`.
    fn seen_from(mut self, position: &StreamPosition) -> Self {
        self.diverged = match (&position.gtid_set, &self.gtid_set) {
            (Some(applied), Some(held)) => {
                let lacks = applied.minus(held);
                match &position.without_effect {
                    Some(idle) => !lacks.minus(idle).is_empty(),
                    None => !lacks.is_empty(),
                }
            }
            _ => false,
        };
        self
    }

    /// Where a stream that has read to `read_to` in `position`'s file and
    /// applied `position`'s transactions stands against this end.
    ///
    /// Where transactions have names, only the names count. The answer comes
    /// over another connection than the stream, so after a failover the two
    /// can be different servers, whose offsets do not compare. A replica that
    /// held a transaction the source lacked followed a server that is gone:
    /// reading all of this one's log leaves that row in place. What the
    /// stream applied after the source was asked is this source's own, and
    /// takes nothing from having reached the end it named.
    fn standing(&self, position: &StreamPosition, read_to: u64) -> Watermark {
        match (&position.gtid_set, &self.gtid_set) {
            (Some(applied), Some(held)) => match held.missing_from(applied) {
                0 if self.diverged => Watermark::Unknown,
                0 => Watermark::Reached,
                missing => Watermark::Behind {
                    transactions: Some(missing),
                },
            },
            (Some(_), None) => Watermark::Unknown,
            (None, _)
                if !position.file.is_empty()
                    && log_order(&position.file, read_to) >= log_order(&self.file, self.pos) =>
            {
                Watermark::Reached
            }
            (None, _) => Watermark::Behind { transactions: None },
        }
    }
}

/// What a running catch-up has seen of its source, for [`StreamOutcome`].
#[derive(Default)]
struct StreamObservation {
    answered_at: Option<Instant>,
    applied_at: Option<Instant>,
    reached_at: Option<Instant>,
    /// The oldest a change was when it became durable, by this host's clock,
    /// in milliseconds.
    age_ms: Option<i64>,
    end: Option<SourceLogEnd>,
}

impl StreamObservation {
    /// A batch became durable; its oldest transaction is from `oldest_event`.
    fn applied(&mut self, oldest_event: Option<u32>) {
        self.applied_at = Some(Instant::now());
        if let Some(event) = oldest_event {
            let age = Utc::now().timestamp_millis() - i64::from(event) * 1000;
            self.age_ms = Some(self.age_ms.map_or(age, |oldest| oldest.max(age)));
        }
    }

    fn outcome(&self, position: &StreamPosition, read_to: u64) -> StreamOutcome {
        let watermark = self
            .end
            .as_ref()
            .map_or(Watermark::Unknown, |end| end.standing(position, read_to));
        let offset = self.end.as_ref().and_then(|end| end.clock_offset_ms);
        StreamOutcome {
            watermark,
            answered_at: self.answered_at,
            reached_at: (watermark == Watermark::Reached)
                .then(|| self.reached_at.or(self.applied_at).or(self.answered_at))
                .flatten(),
            lag: self.age_ms.zip(offset).map(|(age, offset)| {
                Duration::from_millis(u64::try_from(age.saturating_add(offset)).unwrap_or(0))
            }),
            waits_for_source: false,
        }
    }
}

/// The version floor a stream starts from.
///
/// The floor is the highest row version the targets hold, and every
/// transaction versions above it. A process that died between writing a
/// batch and checkpointing it left rows above the checkpoint, though, and
/// the replay of those transactions has to give them the versions they
/// have: a table without a key would hold them twice. The apply records what
/// it is about to write before it writes; when that record is still there,
/// names this checkpoint, and accounts for everything stored, the floor is
/// the one the checkpoint had. Rows it does not account for are looked at by
/// [`rows_past_the_position`].
fn resume_floor(
    metadata: &MetaStore,
    database_id: &str,
    position: &StreamPosition,
    stored: u64,
) -> Result<u64, CdcError> {
    Ok(match metadata.cdc_apply_intent(database_id)? {
        Some(intent)
            if intent.binlog_file == position.file
                && intent.binlog_pos == position.pos
                && stored <= intent.highest =>
        {
            intent.floor.min(stored)
        }
        _ => stored,
    })
}

/// Why a stream cannot go on from `position`, whose floor is set: the tables
/// hold rows of transactions it has not applied, and no apply announced them.
/// The control plane is older than the tables, as after a restore of it
/// alone. Applied again, those transactions would version above their own
/// rows, and a table without a key would hold them twice.
///
/// Up to 0.1.9 the floor fell when a merge dropped the newest delete, and the
/// transactions of a promoted server then versioned at or below what the tables
/// had applied, which leaves them out. A checkpoint recorded lower than that is
/// the trace of it, and only another copy brings those rows back.
///
/// Rows version by the numbers of their transactions. Where they had to go
/// higher, the checkpoint recorded how high (`recorded`). `stored` is the
/// highest version of the tables the stream goes on with.
fn rows_past_the_position(
    position: &StreamPosition,
    stored: u64,
    recorded: Option<&str>,
) -> Option<String> {
    let applied = position.gtid_set.as_ref()?;
    // An unfinished apply that was announced is not counted in the floor.
    let stored = stored.min(position.floor);
    let slot = |version: u64| version >> position.slot_bits;
    let numbered = applied.highest().saturating_add(position.carry);
    let recorded = recorded.and_then(|floor| floor.parse::<u64>().ok());
    (slot(stored) > numbered.max(recorded.map_or(0, slot))).then(|| {
        // The floor of a release that took it from the rows stored alone.
        let beside = recorded.map_or_else(String::new, |floor| {
            format!(
                ". Or an earlier release numbered the transactions of another server from \
                 {floor} on, below a delete it had applied, and left their rows out"
            )
        });
        format!(
            "the tables have applied changes up to version {stored}, past every transaction the \
             position names: it is older than they are{beside}"
        )
    })
}

/// Closes the open transaction into the batch at its commit.
///
/// A transaction that spilled is read back a row at a time. No more than
/// `stage_bytes` of it waits in memory: past that, the table holding the
/// most rows has them written to its store as staged segments, which no
/// reader sees until the batch is stored and every staged table publishes
/// its pieces in one step. Memory therefore stays bounded however large the
/// transaction, and a reader still sees all of it on a table or none.
///
/// The caller stores the batch before sealing a spilled transaction. Staging
/// puts this transaction's rows in segments, and rows of an earlier
/// transaction reaching the same table's memtable afterwards would be read
/// as the newer ones.
fn seal_transaction(
    position: &mut StreamPosition,
    pending: &mut PendingTransaction,
    batch: &mut ApplyBatch,
    targets: &mut impl SealTables,
    stage_bytes: usize,
) -> Result<(), CdcError> {
    let spilled = pending.spill.is_some();
    if spilled {
        if !batch.is_empty() {
            return Err(CdcError::TransactionSpill(
                "a spilled transaction was sealed into a batch that still held others".to_owned(),
            ));
        }
        // Pieces a failed attempt left behind belong to no transaction.
        targets.discard_staged();
    }
    let mut waiting: BTreeMap<usize, (usize, Vec<StoredRow>)> = BTreeMap::new();
    let mut waiting_bytes = 0_usize;
    let mut staged = BTreeSet::new();
    let mut highest_version = batch.highest_version;
    let mut mutations = 0_usize;
    let mut bytes = 0_usize;
    let watchers = batch
        .cascade_watchers
        .take()
        .unwrap_or_else(|| targets.watchers());
    let mut recorder = CascadeRecorder::new(&watchers, || targets.names());
    pending.for_each_mutation(|mutation| {
        let version = mutation.row.version();
        highest_version = Some(highest_version.map_or(version, |highest| highest.max(version)));
        mutations += 1;
        if let Some(recorder) = recorder.as_mut() {
            recorder.observe(mutation.target_index, &mutation.row)?;
        }
        let row_bytes = mutation.row.estimated_bytes();
        if !spilled {
            bytes = bytes.saturating_add(row_bytes);
            batch
                .rows
                .entry(mutation.target_index)
                .or_default()
                .push(mutation.row);
            return Ok(());
        }
        let held = waiting.entry(mutation.target_index).or_default();
        held.0 = held.0.saturating_add(row_bytes);
        held.1.push(mutation.row);
        waiting_bytes = waiting_bytes.saturating_add(row_bytes);
        if waiting_bytes >= stage_bytes
            && let Some(index) = waiting
                .iter()
                .max_by_key(|(_, (held_bytes, _))| *held_bytes)
                .map(|(index, _)| *index)
            && let Some((held_bytes, rows)) = waiting.remove(&index)
        {
            waiting_bytes = waiting_bytes.saturating_sub(held_bytes);
            targets.stage(index, rows)?;
            staged.insert(index);
        }
        Ok(())
    })?;
    for (index, (held_bytes, rows)) in waiting {
        if staged.contains(&index) {
            targets.stage(index, rows)?;
        } else {
            bytes = bytes.saturating_add(held_bytes);
            batch.rows.entry(index).or_default().extend(rows);
        }
    }
    if !staged.is_empty() {
        recovery_point("cdc.after_stage")?;
    }
    batch.staged.append(&mut staged);
    if let Some(recorder) = recorder {
        batch.cascade_keys.extend(recorder.keys);
    }
    batch.cascade_watchers = Some(watchers);
    batch.highest_version = highest_version;
    batch.mutations += mutations;
    batch.bytes = batch.bytes.saturating_add(bytes);
    position.close_transaction(pending.read, batch.highest_version)?;
    batch.file.clone_from(&position.file);
    batch.pos = position.pos;
    batch.transactions += 1;
    batch.opened.get_or_insert_with(Instant::now);
    if position.event_time > 0 {
        batch.oldest_event = Some(batch.oldest_event.map_or(position.event_time, |oldest| {
            oldest.min(position.event_time)
        }));
    }
    *pending = PendingTransaction::default();
    Ok(())
}

fn stage_rows(
    targets: &mut [CdcTarget],
    index: usize,
    rows: Vec<StoredRow>,
) -> Result<(), CdcError> {
    let target = targets
        .get_mut(index)
        .ok_or_else(|| CdcError::TransactionSpill(format!("no target {index} to stage rows in")))?;
    target
        .store
        .stage_cdc(rows)
        .map_err(|error| CdcError::from(error).for_table(&target.source.name))
}

fn publish_staged_tables(
    targets: &mut [CdcTarget],
    staged: &BTreeSet<usize>,
) -> Result<(), CdcError> {
    for index in staged {
        let target = &mut targets[*index];
        target
            .store
            .publish_staged()
            .map_err(|error| CdcError::from(error).for_table(&target.source.name))?;
        recovery_point("cdc.after_staged_publish")?;
    }
    Ok(())
}

/// Runs `apply` over `items`, on several threads when there are several.
/// Reports the failure of the earliest item, so the same input fails the
/// same way however the threads interleave.
fn for_each_table<T: Send>(
    items: Vec<T>,
    parallel: bool,
    apply: impl Fn(T) -> Result<(), CdcError> + Sync,
) -> Result<(), CdcError> {
    if !parallel || items.len() < 2 {
        return items.into_iter().try_for_each(apply);
    }
    let workers = items.len().min(FLUSH_WORKERS);
    let queue = Mutex::new(items.into_iter().enumerate());
    let failure = Mutex::new(None::<(usize, CdcError)>);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let next = queue.lock().unwrap_or_else(PoisonError::into_inner).next();
                    let Some((order, item)) = next else {
                        break;
                    };
                    if let Err(error) = apply(item) {
                        let mut failure = failure.lock().unwrap_or_else(PoisonError::into_inner);
                        if failure.as_ref().is_none_or(|(first, _)| order < *first) {
                            *failure = Some((order, error));
                        }
                    }
                }
            });
        }
    });
    match failure.into_inner().unwrap_or_else(PoisonError::into_inner) {
        Some((_, error)) => Err(error),
        None => Ok(()),
    }
}

/// Stores every transaction in the batch and checkpoints the position of the
/// last one: each touched table gets its rows as one WAL record, every such
/// WAL is synchronized, and one metadata commit then moves the checkpoint
/// past the whole batch. A crash anywhere before that commit leaves the
/// checkpoint where it was, and the replay writes the same rows at the same
/// versions.
fn flush_batch(
    targets: &mut [CdcTarget],
    metadata: &mut MetaStore,
    database_id: &str,
    position: &StreamPosition,
    batch: &mut ApplyBatch,
    durable: &mut DurablePoint,
    phases: &mut PhaseTimes,
) -> Result<FlushedBatch, CdcError> {
    let started = Instant::now();
    let mut rows = std::mem::take(&mut batch.rows);
    let touched = rows
        .keys()
        .chain(&batch.staged)
        .copied()
        .collect::<BTreeSet<_>>();
    if let Some(highest) = batch.highest_version {
        metadata.record_cdc_apply_intent(database_id, &durable.intent(highest))?;
    }
    // Before a reader can see the parent's row go: from then on the mirror
    // serves children the source no longer has, and has to say that it knows.
    //
    // Being early costs nothing. No pass runs meanwhile: it is planned before
    // a cycle opens its stream and applied after the stream has ended, up to
    // the entry it had read. One that finds this entry after a stop, with the
    // parent's change not stored yet, repairs the children from the source,
    // which had made the change before it wrote the event; and the replay
    // that stores it queues the key again.
    if !batch.cascade_keys.is_empty() {
        metadata.queue_cascade_keys(database_id, &batch.cascade_keys)?;
        recovery_point("cdc.after_cascade_queue")?;
    }
    let work = targets
        .iter_mut()
        .enumerate()
        .filter_map(|(index, target)| rows.remove(&index).map(|rows| (target, rows)))
        .collect::<Vec<_>>();
    for_each_table(
        work,
        batch.mutations >= PARALLEL_INGEST_ROWS,
        |(target, rows)| {
            target
                .store
                .ingest_cdc_in_order(rows)
                .map(drop)
                .map_err(|error| CdcError::from(error).for_table(&target.source.name))?;
            // Some tables hold the batch and the others do not yet.
            recovery_point("cdc.after_table_ingest")
        },
    )?;
    // The pieces of a spilled transaction become visible here, a table at a
    // time and each table's in one step, after the record of what this
    // batch writes and before the checkpoint that covers it.
    publish_staged_tables(targets, &batch.staged)?;
    let ingested = Instant::now();
    phases.ingest += ingested - started;
    recovery_point("cdc.after_ingest")?;
    let synchronize = |target: &mut CdcTarget| {
        target
            .store
            .checkpoint()
            .map_err(|error| CdcError::from(error).for_table(&target.source.name))
    };
    let mut unsynchronized = targets
        .iter_mut()
        .enumerate()
        .filter(|(index, _)| touched.contains(index))
        .map(|(_, target)| target)
        .collect::<Vec<_>>();
    if unsynchronized.len() > 1 {
        synchronize(unsynchronized.remove(0))?;
        recovery_point("cdc.after_first_table_sync")?;
    }
    for_each_table(unsynchronized, true, synchronize)?;
    let synchronized = Instant::now();
    phases.sync += synchronized - ingested;
    let checkpoint = CdcCheckpoint {
        binlog_file: batch.file.clone(),
        binlog_pos: batch.pos,
        ..position.checkpoint()?
    };
    let touched_names = touched
        .iter()
        .map(|index| targets[*index].source.name.clone())
        .collect::<Vec<_>>();
    let checkpoint_record = SnapshotCheckpointRecord {
        kind: checkpoint.kind.clone(),
        gtid_set: checkpoint.gtid_set.clone(),
        binlog_file: Some(checkpoint.binlog_file.clone()),
        binlog_pos: Some(checkpoint.binlog_pos),
    };
    // Where the stream stood: above the rows stored, if the last
    // transactions of the batch were of tables it passed over.
    let floor = position.floor;
    let unfinished = durable.unfinished_past(floor, &batch.file, batch.pos);
    recovery_point("cdc.before_checkpoint_commit")?;
    metadata.commit_cdc_checkpoint_recording(
        database_id,
        &checkpoint_record,
        &touched_names,
        &Utc::now().to_rfc3339(),
        (position.carry != durable.carry).then_some(position.carry),
        unfinished.as_ref(),
        &[],
        &checkpoint_settings(batch, database_id, &checkpoint_record, position, floor),
    )?;
    recovery_point("cdc.after_checkpoint_commit")?;
    phases.checkpoint += synchronized.elapsed();
    phases.batches += 1;
    durable.file.clone_from(&batch.file);
    durable.pos = batch.pos;
    durable.carry = position.carry;
    durable.floor = floor;
    durable.place = position.place_at(&batch.file, batch.pos);
    let flushed = FlushedBatch {
        transactions: batch.transactions,
        mutations: batch.mutations,
        oldest_event: batch.oldest_event,
        checkpoint,
    };
    *batch = ApplyBatch::default();
    Ok(flushed)
}

/// The stream has opened a file. Everything before it was read. What the
/// server had executed when it was in the last file `until` is not ahead of the
/// place any more, and from there on it names every transaction again: what was
/// owed for it is paid.
fn pay_what_is_owed(
    metadata: &MetaStore,
    database_id: &str,
    position: &mut StreamPosition,
    until: &mut Option<Until>,
) -> Result<(), CdcError> {
    if let Some(until) = until.take_if(|until| place::has_come_to(&position.file, &until.file)) {
        position.ahead = position.ahead.minus(&until.executed);
        if until.owed {
            let server = position.sent_by.as_deref().unwrap_or_default();
            metadata.read_what_was_owed(database_id, server)?;
        }
    }
    Ok(())
}

/// The place that `checkpoint` stands for, for a stream by the names of
/// transactions: all of it, or that there is none.
fn place_mark(
    database_id: &str,
    checkpoint: &SnapshotCheckpointRecord,
    position: &StreamPosition,
) -> Option<(String, String)> {
    position.gtid_set.as_ref()?;
    let place = checkpoint
        .binlog_file
        .as_deref()
        .zip(checkpoint.binlog_pos)
        .and_then(|(file, pos)| position.place_at(file, pos));
    Some(place.map_or_else(
        || SourceMark::Place.entry(database_id, String::new()),
        |place| place.entry(database_id),
    ))
}

/// Moves the place, with nothing else, to the file the stream has come to, or
/// says more of the transactions before and after it.
/// Everything before is stored, and no transaction is open.
fn follow_the_log(
    metadata: &mut MetaStore,
    database_id: &str,
    position: &StreamPosition,
    durable: &mut DurablePoint,
) -> Result<(), CdcError> {
    let at_rest = !position.open && position.pending_gtid.is_none();
    let replaying = durable.stored_at_resume > durable.floor;
    if !matches!(position.kind, PositionKind::MysqlGtid) || !at_rest || replaying {
        return Ok(());
    }
    if position.unproven.is_some() && position.unproven == position.gtid_set {
        return Ok(());
    }
    // Of a file that was only named nothing is known yet.
    let Some(moved) = position.place_at(&position.file, position.pos) else {
        return Ok(());
    };
    let says_no_more = durable
        .place
        .as_ref()
        .is_some_and(|place| position.is_in_the_file_of(Some(place)) && place.ahead == moved.ahead);
    if says_no_more {
        return Ok(());
    }
    let place = position.checkpoint()?;
    let record = SnapshotCheckpointRecord {
        kind: place.kind,
        gtid_set: place.gtid_set,
        binlog_file: Some(place.binlog_file),
        binlog_pos: Some(place.binlog_pos),
    };
    metadata.commit_cdc_checkpoint_recording(
        database_id,
        &record,
        &[],
        &Utc::now().to_rfc3339(),
        None,
        None,
        &[],
        &checkpoint_settings(
            &ApplyBatch::default(),
            database_id,
            &record,
            position,
            position.floor,
        ),
    )?;
    durable.file.clone_from(&position.file);
    durable.pos = position.pos;
    durable.place = Some(moved);
    Ok(())
}

/// What a checkpoint writes beside its position: the settings its
/// statements established, that the marks follow the stream to it, and what
/// the position keeps about its source.
fn checkpoint_settings(
    batch: &ApplyBatch,
    database_id: &str,
    checkpoint: &SnapshotCheckpointRecord,
    position: &StreamPosition,
    floor: u64,
) -> Vec<(String, String)> {
    batch
        .settings
        .iter()
        .cloned()
        .chain([MetaStore::marks_followed_entry(database_id, checkpoint)])
        .chain(position.marks(database_id, floor))
        .chain(place_mark(database_id, checkpoint, position))
        .collect()
}

/// A crash-consistency boundary on the apply path. In a build with
/// failpoints it is the failpoint of the same name; the in-process
/// simulation arms one site at a time to stop the apply there, as a process
/// death at that instant would.
fn recovery_point(site: &'static str) -> Result<(), CdcError> {
    pintail_failpoint::hit(site).map_err(|source| StoreError::Io {
        action: "recovery failpoint".to_owned(),
        source,
    })?;
    #[cfg(test)]
    simulation::crash_if_armed(site)?;
    Ok(())
}

/// Re-checks every paused table this run passed changes over. The run
/// decides what to drop from the paused set it read when it started, so a
/// table resumed part-way through has its later events dropped too, and the
/// write that would have flagged it found the table already running and did
/// nothing. Asking again at the end settles it: a table still paused keeps
/// its flag, and one that resumed under a dropped change is quarantined for
/// the recopy that is the only way to get those rows back.
fn settle_paused_skips(
    metadata: &MetaStore,
    database_id: &str,
    targets: &[CdcTarget],
    paused_skipped: &BTreeSet<usize>,
) -> Result<(), CdcError> {
    for index in paused_skipped {
        if let Some(target) = targets.get(*index) {
            metadata.mark_table_paused_skipped(database_id, &target.source.name)?;
        }
    }
    Ok(())
}

/// Tables of one database that merge in their turn at a time. A stream that
/// finished starts merges up to this many, and one that an earlier stream
/// started and that still runs is among them: each merge is a thread of its
/// own that outlives the stream, so without this every cycle of a few
/// seconds would leave two more behind a merge of minutes.
const MERGES_IN_TURN: usize = 2;

/// Segment upgrades one finished stream may start, when it started no
/// merge and none runs: each rewrites a bounded group of one table's
/// segments.
const UPGRADES_STARTED_PER_STREAM: usize = 1;

/// Which tables wait for the start kept for a pile, and since when, counted
/// in the times one was given out.
#[derive(Default)]
struct WaitingPiles {
    now: u64,
    since: HashMap<PathBuf, u64>,
}

impl WaitingPiles {
    /// Puts the tables with a pile in the order they are asked in: by its
    /// files, times how long the table has waited. The larger pile gets more of
    /// the starts, and every one comes round. What one merge would take away
    /// says nothing: a very wide table loses few files at a time, and would
    /// wait behind narrow ones for good.
    fn rank<'a>(
        &mut self,
        piles: &mut Vec<(usize, usize)>,
        directory: impl Fn(usize) -> &'a std::path::Path,
    ) {
        self.now += 1;
        piles.retain_mut(|(claim, index)| {
            let directory = directory(*index);
            if *claim == 0 {
                self.since.remove(directory);
                return false;
            }
            let since = *self
                .since
                .entry(directory.to_path_buf())
                .or_insert(self.now - 1);
            let waited = usize::try_from(self.now - since).unwrap_or(usize::MAX);
            *claim = claim.saturating_mul(waited);
            true
        });
        piles.sort_unstable_by(|left, right| right.cmp(left));
    }

    fn served(&mut self, directory: &std::path::Path) {
        self.since.insert(directory.to_path_buf(), self.now);
    }
}

fn waiting_piles() -> &'static std::sync::Mutex<WaitingPiles> {
    static WAITING: std::sync::OnceLock<std::sync::Mutex<WaitingPiles>> =
        std::sync::OnceLock::new();
    WAITING.get_or_init(std::sync::Mutex::default)
}

/// When each table last had a merge started here, by its directory: a count
/// of the merges started so far.
fn merge_turns() -> &'static std::sync::Mutex<HashMap<PathBuf, u64>> {
    static TURNS: std::sync::OnceLock<std::sync::Mutex<HashMap<PathBuf, u64>>> =
        std::sync::OnceLock::new();
    TURNS.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

/// What a merge that a stream started is for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MergeFor {
    /// The table's turn.
    Turn,
    /// Its pile of small files.
    Pile,
}

/// The merges streams of this process started, by the directory of their
/// table: which one, and what for.
type MergesStarted = HashMap<PathBuf, (u64, MergeFor)>;

/// Those not yet looked at and found done.
fn merges_started() -> std::sync::MutexGuard<'static, MergesStarted> {
    static STARTED: std::sync::OnceLock<std::sync::Mutex<MergesStarted>> =
        std::sync::OnceLock::new();
    STARTED
        .get_or_init(std::sync::Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Records the merge that was just started on `target`.
fn note_started(target: &mut CdcTarget, what: MergeFor) {
    if let Some(merge) = target.store.running_merge() {
        let directory = target.store.directory().to_path_buf();
        merges_started().insert(directory, (merge, what));
    }
}

/// The merges an earlier stream started that still run, one for each of
/// `targets`. One that is done is published. Another that a flush started
/// after it, as it does on a busy table, is not one of them: it would keep
/// the place for good.
fn merges_still_running(targets: &mut [CdcTarget]) -> Vec<Option<MergeFor>> {
    targets
        .iter_mut()
        .map(|target| {
            let running = target.store.running_merge();
            let mut started = merges_started();
            let (merge, what) = *started.get(target.store.directory())?;
            if running == Some(merge) {
                return Some(what);
            }
            started.remove(target.store.directory());
            None
        })
        .collect()
}

/// What a merge that `act` may start left running, and `false` where it
/// failed: unmerged segments still answer correctly, and the next stream tries
/// again.
fn start_merge(
    target: &mut CdcTarget,
    act: impl FnOnce(&mut TableStore) -> Result<bool, StoreError>,
) -> bool {
    act(&mut target.store).unwrap_or_else(|error| {
        pintail_log::log_debug!(
            "cdc maintenance of {} deferred: {error}",
            target.source.name
        );
        false
    })
}

/// Starts the merges a finished stream may start, and answers how many run.
///
/// First [`MERGES_IN_TURN`] tables in turn, the one whose last merge
/// here is longest ago first, get the merge their segments call for: with
/// enough tables whose rows change after every flush, any other order leaves
/// some waiting for good. Beside those, one start is kept for a pile of small
/// files, of the table where that merge removes the most. It only makes fewer
/// files, so it is not the table's turn, and no table waits for it. What an
/// earlier stream started and still runs keeps its place in either.
fn start_merges(targets: &mut [CdcTarget], stop: Option<&CycleStop>) -> usize {
    let stopped = || stop.is_some_and(CycleStop::requested);
    let still = merges_still_running(targets);
    let of = |what: MergeFor| still.iter().filter(|merge| **merge == Some(what)).count();
    let (mut in_their_turn, piles_merged) = (of(MergeFor::Turn), of(MergeFor::Pile));
    let mut in_turn = {
        let turns = merge_turns()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        targets
            .iter()
            .enumerate()
            .filter(|(index, _)| still[*index].is_none())
            .map(|(index, target)| {
                let turn = turns.get(target.store.directory());
                (turn.copied().unwrap_or(0), index)
            })
            .collect::<Vec<_>>()
    };
    in_turn.sort_unstable();
    for (_, index) in in_turn {
        if in_their_turn >= MERGES_IN_TURN || stopped() {
            break;
        }
        if start_merge(&mut targets[index], TableStore::maintain) {
            in_their_turn += 1;
            let directory = targets[index].store.directory().to_path_buf();
            note_started(&mut targets[index], MergeFor::Turn);
            let mut turns = merge_turns()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let turn = turns.values().max().map_or(1, |latest| latest + 1);
            turns.insert(directory, turn);
        }
    }
    let running = in_their_turn + piles_merged;
    if piles_merged > 0 {
        return running;
    }
    let mut piles = targets
        .iter_mut()
        .enumerate()
        .take_while(|_| !stopped())
        .map(|(index, target)| (target.store.pile_files().unwrap_or(0), index))
        .collect::<Vec<_>>();
    let waiting = || {
        waiting_piles()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    waiting().rank(&mut piles, |index| targets[index].store.directory());
    for (_, index) in piles {
        // One that cannot start, for want of disk space say, must not keep
        // the place from the next.
        if stopped() {
            break;
        }
        if start_merge(&mut targets[index], TableStore::merge_pile) {
            waiting().served(targets[index].store.directory());
            note_started(&mut targets[index], MergeFor::Pile);
            return running + 1;
        }
    }
    running
}

/// Moves the tables' compaction forward at the end of a stream: a table
/// whose writes stopped has no flush left to do it.
///
/// A stream that reached the end of its source's log and started no merge
/// then rewrites segments an older build wrote into the current format
/// (`PINTAIL_SEGMENT_UPGRADE`), unless a table copy is running. A table
/// waiting for a resync, or paused, is left as it is: its copy is to be
/// replaced. Upgrades start at a different table each time so the same few
/// are not always first. Returns why no upgrade was looked for, or `None`.
fn maintain_targets(
    targets: &mut [CdcTarget],
    stop: Option<&CycleStop>,
    caught_up: bool,
    blocked: &BTreeSet<usize>,
) -> Option<&'static str> {
    static ROTATION: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let count = targets.len();
    if count == 0 {
        return Some("no tables");
    }
    let first = ROTATION.fetch_add(1, Ordering::Relaxed) % count;
    let running = start_merges(targets, stop);
    if stop.is_some_and(CycleStop::requested) {
        return Some("an operator action is waiting");
    }
    if let Some(reason) = pintail_store::segment_upgrade_deferral(
        pintail_store::segment_upgrade_enabled(),
        pintail_store::copies_in_flight(),
        caught_up,
        running,
    ) {
        return Some(reason);
    }
    upgrade_targets(targets, blocked, first, UPGRADES_STARTED_PER_STREAM);
    None
}

/// Starts up to `limit` segment upgrades among the `targets` not in
/// `blocked`, from `first` on.
fn upgrade_targets(
    targets: &mut [CdcTarget],
    blocked: &BTreeSet<usize>,
    first: usize,
    limit: usize,
) -> usize {
    let (tail, head) = targets.split_at_mut(first.min(targets.len()));
    let rotated = head
        .iter_mut()
        .enumerate()
        .map(|(offset, target)| (first + offset, target))
        .chain(tail.iter_mut().enumerate())
        .filter(|(index, _)| !blocked.contains(index))
        .map(|(_, target)| &mut target.store);
    TableStore::start_segment_upgrades(rotated, limit, |store, error| {
        pintail_log::log_debug!(
            "cdc segment upgrade of {} deferred: {error}",
            store.directory().display()
        );
    })
}

#[allow(clippy::too_many_arguments)]
fn finish_result(
    commits: usize,
    mutations: usize,
    position: &StreamPosition,
    stream: StreamOutcome,
    mut targets: Vec<CdcTarget>,
    stop: Option<&CycleStop>,
    caught_up: bool,
    blocked: &BTreeSet<usize>,
    (recopied, names): (bool, ChangedNames),
) -> Result<CdcResult, CdcError> {
    maintain_targets(&mut targets, stop, caught_up, blocked);
    targets.sort_by(|left, right| left.source.name.cmp(&right.source.name));
    Ok(CdcResult {
        commits,
        mutations,
        checkpoint: position.checkpoint()?,
        stream,
        recopied,
        names_changed: names.changed,
        names_given: names.given,
        targets,
    })
}

/// What an invocation's statements did to the names of tables:
/// [`CdcResult::names_changed`] and [`CdcResult::names_given`].
#[derive(Default)]
struct ChangedNames {
    changed: bool,
    given: BTreeSet<String>,
}

/// Adds to `given` the names that `action` gives to a table or takes from one.
/// Not a CREATE that may have found the table there: where it did make one,
/// the statement before it that freed the name is noted.
fn note_new_lives(
    action: &DdlAction,
    metadata: &MetaStore,
    database_id: &str,
    given: &mut BTreeSet<String>,
) -> Result<(), CdcError> {
    match action {
        DdlAction::Create {
            table,
            if_not_exists: false,
        }
        | DdlAction::Drop { table } => {
            given.insert(in_any_case(table));
        }
        DdlAction::Alter {
            table,
            kind: AlterKind::RenameTable { new_name },
        } => given.extend([in_any_case(table), in_any_case(new_name)]),
        DdlAction::DropDatabase => {
            let rows = metadata.tables(database_id)?;
            given.extend(rows.iter().map(|row| in_any_case(&row.name)));
        }
        _ => {}
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct EventLocation {
    position: u64,
    event_type: u8,
    row_index: usize,
}

fn record_dlq(
    metadata: &MetaStore,
    database_id: &str,
    table_name: &str,
    position: &StreamPosition,
    location: EventLocation,
    error: &str,
) -> Result<(), CdcError> {
    let id = format!(
        "cdc:{database_id}:{}:{}:{}:{}",
        position.file, location.position, location.event_type, location.row_index
    );
    let event = serde_json::to_string(&json!({
        "binlog_file": position.file,
        "binlog_position": location.position,
        "event_type": location.event_type,
        "row_index": location.row_index,
    }))
    .map_err(|encode_error| CdcError::Decode(encode_error.to_string()))?;
    metadata.record_dlq(
        &id,
        database_id,
        Some(table_name),
        &event,
        error,
        &Utc::now().to_rfc3339(),
    )?;
    Ok(())
}

/// Whether the source sends its log by the names of transactions to nobody, as
/// its `gtid_mode` is not `ON`.
fn is_of_the_mode(error: &MysqlError) -> bool {
    matches!(error, MysqlError::Server(server)
        if server.code == 1236 && server.message.contains("this server has GTID_MODE"))
}

/// Whether the source refuses to send a transaction that has no GTID.
fn is_of_a_nameless(error: &MysqlError) -> bool {
    matches!(error, MysqlError::Server(server)
        if server.code == 1236 && place::is_of_a_nameless(&server.message))
}

/// Whether the server `pool` leads to does not give every transaction a GTID at
/// the moment.
async fn names_are_missing(pool: &Pool) -> Result<bool, CdcError> {
    let ask = async {
        let mut connection = pintail_probe::connect(pool).await?;
        guard::unnamed_mode(&mut connection).await
    };
    Ok(in_time(ask).await?.is_some())
}

fn classify_stream_error(error: MysqlError) -> CdcError {
    if matches!(&error, MysqlError::Server(server) if server.code == 1236) {
        let reason = error.to_string();
        CdcError::NeedsResync { reason }
    } else {
        CdcError::Mysql(error)
    }
}

/// Ordinal bits in one GTID version slot.
const SLOT_BITS: u32 = 24;

#[derive(Clone, Debug)]
struct GtidIdentity {
    sid: [u8; 16],
    tag: Option<String>,
    sequence: u64,
}

#[derive(Clone)]
struct StreamPosition {
    /// The last event's source timestamp, in Unix seconds; 0 before one.
    event_time: u32,
    kind: PositionKind,
    gtid_set: Option<MysqlGtidSet>,
    pending_gtid: Option<GtidIdentity>,
    /// A transaction's first event has been read and its end has not. A
    /// source without GTIDs opens each one with an anonymous GTID event, or
    /// with BEGIN, and neither leaves a `pending_gtid`.
    open: bool,
    file: String,
    pos: u64,
    /// The highest row version the targets hold. The newest version wins,
    /// so a transaction versioned at or below it would be applied and then
    /// lose to the very row it replaced.
    floor: u64,
    /// Version slots the transactions before this one used beyond their
    /// own. A GTID transaction is numbered from the slot its sequence plus
    /// this names, so one that ran on past its slot pushes every later one
    /// along and versions still follow commit order.
    carry: u64,
    /// Ordinal bits in one GTID version slot: `SLOT_BITS`, except where the
    /// simulation narrows it so that small transactions outgrow a slot.
    slot_bits: u32,
    /// The open transaction changed something of the mirrored database, or
    /// may have.
    touched: bool,
    /// The transactions applied that did not, of the servers and tags none
    /// of whose transactions did: see [`SourceMark::WithoutEffect`].
    without_effect: Option<MysqlGtidSet>,
    /// The server that sends the stream, in whose log `file` is.
    sent_by: Option<String>,
    /// See [`LogPlace::ahead`].
    ahead: MysqlGtidSet,
    /// What was applied as this stream was opened, where it is not known what the
    /// server passed over. For as long as that is all, nothing has changed, and the
    /// place stays: it can be another server's log that was opened.
    unproven: Option<MysqlGtidSet>,
    /// The files that the stream has opened, the last ones.
    files: Vec<OpenedFile>,
}

/// A file of the log that a stream has opened.
#[derive(Clone)]
struct OpenedFile {
    /// How it began.
    head: lineage::LogHead,
    /// The highest offset of an event in it. `None` once the file has come past what
    /// an event says of its offset, in 32 bits: no place in it can be told any more,
    /// also not once the next file is opened.
    highest: Option<u64>,
}

#[derive(Clone, Copy)]
enum PositionKind {
    MysqlGtid,
    FilePosition,
}

fn sanitize_binlog_filename(value: &str) -> Result<String, CdcError> {
    let filename = value
        .chars()
        .take_while(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-' | '/')
        })
        .collect::<String>();
    if filename.is_empty() {
        return Err(CdcError::Decode(
            "rotate event contains an empty binlog filename".to_owned(),
        ));
    }
    Ok(filename)
}

impl StreamPosition {
    fn from_checkpoint(
        checkpoint: SnapshotCheckpointRecord,
        flavor: SourceFlavor,
    ) -> Result<Self, CdcError> {
        match checkpoint.kind.as_str() {
            "gtid" if flavor == SourceFlavor::Mysql => Ok(Self {
                kind: PositionKind::MysqlGtid,
                gtid_set: Some(MysqlGtidSet::parse(
                    checkpoint.gtid_set.as_deref().ok_or_else(|| {
                        CdcError::InvalidCheckpoint("GTID set is absent".to_owned())
                    })?,
                )?),
                pending_gtid: None,
                open: false,
                event_time: 0,
                file: checkpoint.binlog_file.unwrap_or_default(),
                pos: checkpoint.binlog_pos.unwrap_or(4),
                floor: 0,
                carry: 0,
                slot_bits: SLOT_BITS,
                touched: false,
                without_effect: None,
                sent_by: None,
                ahead: MysqlGtidSet::default(),
                unproven: None,
                files: Vec::new(),
            }),
            "gtid" | "filepos" => Ok(Self {
                kind: PositionKind::FilePosition,
                gtid_set: None,
                pending_gtid: None,
                open: false,
                event_time: 0,
                file: checkpoint.binlog_file.ok_or_else(|| {
                    CdcError::InvalidCheckpoint(
                        "file/position checkpoint is missing its file".to_owned(),
                    )
                })?,
                pos: checkpoint.binlog_pos.ok_or_else(|| {
                    CdcError::InvalidCheckpoint(
                        "file/position checkpoint is missing its position".to_owned(),
                    )
                })?,
                floor: 0,
                carry: 0,
                slot_bits: SLOT_BITS,
                touched: false,
                without_effect: None,
                sent_by: None,
                ahead: MysqlGtidSet::default(),
                unproven: None,
                files: Vec::new(),
            }),
            "polling" => Err(CdcError::InvalidCheckpoint(
                "polling checkpoint cannot start CDC".to_owned(),
            )),
            kind => Err(CdcError::InvalidCheckpoint(format!(
                "unsupported checkpoint kind {kind}"
            ))),
        }
    }

    /// Where an event of the open transaction that ends at `pos` stands.
    fn place(&self, pos: u64) -> EventPlace<'_> {
        EventPlace {
            kind: self.kind,
            gtid: self.pending_gtid.as_ref(),
            file: &self.file,
            pos,
        }
    }

    fn request(&self, server_id: u32, blocking: bool) -> Result<BinlogStreamRequest<'_>, CdcError> {
        let mut request = match self.requested_file() {
            Some((file, pos)) => BinlogStreamRequest::new(server_id)
                .with_filename(file.as_bytes())
                .with_pos(pos),
            None => BinlogStreamRequest::new(server_id)
                .with_pos(4)
                .with_gtid()
                .with_gtid_set(self.gtid_set.as_ref().expect("GTID set").to_sids()?),
        };
        if !blocking {
            request = request.with_non_blocking();
        }
        Ok(request)
    }

    /// The file and offset a resume names, or `None` when the GTID set alone
    /// says where. A file name beside the set makes the source look that
    /// file up before it reads the set, so a source whose binlogs were
    /// renumbered - an upgrade, a restore - refused with 1236 and forced a
    /// full copy it did not need.
    fn requested_file(&self) -> Option<(&str, u64)> {
        match self.kind {
            PositionKind::MysqlGtid => None,
            PositionKind::FilePosition => Some((self.file.as_str(), self.pos)),
        }
    }

    /// How many row mutations one source transaction may carry. A GTID
    /// transaction has no limit: it runs on into the version slots after its
    /// own. File-position mode has 16 ordinal bits and nowhere to run on to.
    const fn ordinal_budget(&self) -> u64 {
        match self.kind {
            PositionKind::MysqlGtid => u64::MAX,
            PositionKind::FilePosition => 0xFFFF,
        }
    }

    fn version(&self, event_position: u64, ordinal: u64) -> Result<u64, CdcError> {
        if let Some(gtid) = &self.pending_gtid {
            // A slot is 24 bits of ordinal under a 40-bit slot number, and a
            // transaction starts at the slot `sequence + carry`. Its
            // mutations count up from there without stopping at the slot's
            // end: the sixteen-million-and-first lands in the next slot, and
            // closing the transaction adds the slots it ran into to the
            // carry, so the transaction after it starts above them. The
            // carry only grows, so versions follow commit order across it,
            // and it is stored with the checkpoint, so a replay numbers the
            // same transactions the same way. Stored versions from before
            // the carry existed are the carry-zero case of the same layout.
            //
            // Sequences count per server and per tag: a promoted replica, a
            // replica written to, or a new tag starts at one. Where that
            // slot is not above every row stored, the transaction takes the
            // next one that is. The floor moves by one slot for it, however
            // far apart the counts are that alternate, and a replay finds
            // the floor of its checkpoint again.
            return gtid
                .sequence
                .checked_add(self.carry)
                .map(|slot| slot.max((self.floor >> self.slot_bits) + 1))
                .filter(|slot| *slot < 1 << (64 - self.slot_bits))
                .and_then(|slot| {
                    (slot << self.slot_bits)
                        .checked_add(ordinal)?
                        .checked_add(1)
                })
                .ok_or_else(|| CdcError::Decode("GTID version exceeds UInt64".to_owned()));
        }
        // File-position mode has no spare bits: 16 for the file index, 32
        // for the byte position, 16 for the ordinal. The budget stays at
        // 65,535 mutations per transaction there - recorded in
        // docs/limitations.md; GTID mode is the fix.
        let ordinal = u16::try_from(ordinal.saturating_add(1)).map_err(|_| {
            CdcError::Decode(
                "one source transaction exceeds 65,535 row mutations                  (file-position mode; GTID mode raises the budget to 16,777,215)"
                    .to_owned(),
            )
        })?;
        let file_index = self
            .file
            .rsplit_once('.')
            .and_then(|(_, index)| index.parse::<u64>().ok())
            .ok_or_else(|| {
                CdcError::InvalidCheckpoint(format!(
                    "binlog file {} has no numeric suffix",
                    self.file
                ))
            })?;
        let file_index = u16::try_from(file_index).map_err(|_| {
            CdcError::Decode("binlog file index exceeds the version range".to_owned())
        })?;
        let event_position = u32::try_from(event_position).map_err(|_| {
            CdcError::Decode("binlog event position exceeds the version range".to_owned())
        })?;
        Ok((u64::from(file_index) << 48) | (u64::from(event_position) << 16) | u64::from(ordinal))
    }

    /// The stream goes on in `file`. Says whether that is another one than
    /// before, whose offsets start over.
    fn goes_on_in(&mut self, file: String) -> bool {
        let another = file != self.file;
        if another {
            self.file = file;
            self.pos = 4;
        }
        another
    }

    /// The stream has opened a file. Where it is the first one, and one the
    /// server chose, it is read from its beginning: says whether the offset
    /// was in another file than that, `before`.
    fn opened(&mut self, head: lineage::LogHead, before: Option<&LogPlace>, first: bool) -> bool {
        const KEPT: usize = 32;
        self.files.retain(|read| read.head.file != head.file);
        self.files.push(OpenedFile {
            head,
            highest: Some(0),
        });
        let excess = self.files.len().saturating_sub(KEPT);
        self.files.drain(..excess);
        let another = first
            && matches!(self.kind, PositionKind::MysqlGtid)
            && !self.is_in_the_file_of(before);
        if another {
            self.pos = 4;
        }
        another
    }

    /// An event says that it ends at `offset`.
    fn has_come_to(&mut self, offset: u64) {
        const HALF: u64 = 1 << 31;
        // What it says comes after the file that it is in was opened.
        let Some(file) = self.files.last_mut() else {
            return;
        };
        file.highest = file
            .highest
            .filter(|highest| offset + HALF > *highest)
            .map(|highest| highest.max(offset));
    }

    /// `pos` in `file` as a place in the log of the server that sends the
    /// stream. `None` where the stream has not opened that file.
    fn place_at(&self, file: &str, pos: u64) -> Option<LogPlace> {
        let opened = self.files.iter().find(|opened| opened.head.file == file)?;
        opened.highest?;
        let head = &opened.head;
        Some(LogPlace {
            server: self.sent_by.clone()?,
            file: file.to_owned(),
            position: pos,
            begun: place::dated(head)?,
            ahead: self.ahead.to_string(),
        })
    }

    /// Whether `place` is in the file the stream reads.
    fn is_in_the_file_of(&self, place: Option<&LogPlace>) -> bool {
        self.place_at(&self.file, 0)
            .zip(place)
            .is_some_and(|(here, place)| {
                (here.server, here.file, here.begun)
                    == (place.server.clone(), place.file.clone(), place.begun)
            })
    }

    /// What a checkpoint at this position records about its source, `floor`
    /// being the highest version stored by then.
    fn marks(&self, database_id: &str, floor: u64) -> Vec<(String, String)> {
        let Some(applied) = &self.gtid_set else {
            return Vec::new();
        };
        let numbered = applied.highest().saturating_add(self.carry);
        let floor = (floor >> self.slot_bits > numbered)
            .then(|| SourceMark::VersionFloor.entry(database_id, floor.to_string()));
        let without_effect = self
            .without_effect
            .as_ref()
            .map(|idle| SourceMark::WithoutEffect.entry(database_id, idle.to_string()));
        floor.into_iter().chain(without_effect).collect()
    }

    /// Keeps `gtid`, about to join the executed set, beside it if it changed
    /// nothing mirrored and nothing of its server and tag has. One that did
    /// ends that for all of them: the ones before it are few, and those after
    /// it could be scattered between ones that count.
    fn note_effect(&mut self, gtid: &GtidIdentity) -> Result<(), CdcError> {
        let tag = gtid.tag.as_deref();
        if self.touched {
            if let Some(idle) = &mut self.without_effect {
                idle.forget(gtid.sid, tag);
            }
            return Ok(());
        }
        let Some(applied) = &self.gtid_set else {
            return Ok(());
        };
        let none = MysqlGtidSet::default();
        if applied.agrees_on(self.without_effect.as_ref().unwrap_or(&none), gtid.sid, tag) {
            self.without_effect
                .get_or_insert_default()
                .add_event(gtid.sid, tag, gtid.sequence)?;
        }
        Ok(())
    }

    /// Closes the open transaction, whose rows can make `read` mutations and
    /// left `highest` as the highest version stored or waiting in the batch:
    /// its GTID joins the executed set, the slots it ran on into join the
    /// carry, and the floor goes to the end of its slots.
    ///
    /// All of that follows from the log and the position alone, and not from
    /// which of its tables were read. A process killed before its checkpoint
    /// reads the same transactions again, and may pass over a table by then
    /// that is paused, excluded, set aside or copied anew. Were the slots of
    /// what it passes over left to the next transactions, those would version
    /// below their own rows of the first time, and the first change that is
    /// new would lose to one of them.
    fn close_transaction(&mut self, read: u64, highest: Option<u64>) -> Result<(), CdcError> {
        self.open = false;
        self.touched |= read > 0;
        let slots = read >> self.slot_bits;
        if self.touched && self.pending_gtid.is_some() {
            let first = self.version(0, 0)?;
            self.floor = first
                .checked_add(slots << self.slot_bits)
                .ok_or_else(|| CdcError::Decode("GTID version exceeds UInt64".to_owned()))?;
        }
        self.floor = self.floor.max(highest.unwrap_or(0));
        if let Some(gtid) = self.pending_gtid.take() {
            self.carry = self
                .carry
                .checked_add(slots)
                .ok_or_else(|| CdcError::Decode("GTID version exceeds UInt64".to_owned()))?;
            self.note_effect(&gtid)?;
            if let Some(set) = &mut self.gtid_set {
                set.add_event(gtid.sid, gtid.tag.as_deref(), gtid.sequence)?;
            }
        }
        self.touched = false;
        Ok(())
    }

    fn checkpoint(&self) -> Result<CdcCheckpoint, CdcError> {
        if self.file.is_empty() {
            return Err(CdcError::InvalidCheckpoint(
                "binlog stream has no current file".to_owned(),
            ));
        }
        Ok(CdcCheckpoint {
            kind: match self.kind {
                PositionKind::MysqlGtid => "gtid",
                PositionKind::FilePosition => "filepos",
            }
            .to_owned(),
            gtid_set: self.gtid_set.as_ref().map(ToString::to_string),
            binlog_file: self.file.clone(),
            binlog_pos: self.pos,
        })
    }
}

/// Whether this database's start line says anything its last one did not.
///
/// A process that has just started has no previous line for any database, so
/// the first pass after a restart always reports - which is the pass an
/// operator most wants to see.
fn start_summary_changed(database_id: &str, summary: &str) -> bool {
    static SUMMARIES: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, String>>,
    > = std::sync::OnceLock::new();
    let summaries =
        SUMMARIES.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    // A poisoned lock means a thread panicked mid-update; reporting the line
    // is the safe direction, because the alternative is a silent replication
    // log.
    let Ok(mut summaries) = summaries.lock() else {
        return true;
    };
    if summaries
        .get(database_id)
        .is_some_and(|last| last == summary)
    {
        return false;
    }
    summaries.insert(database_id.to_owned(), summary.to_owned());
    true
}

fn generated_server_id(database_id: &str) -> u32 {
    let mut hasher = DefaultHasher::new();
    database_id.hash(&mut hasher);
    std::process::id().hash(&mut hasher);
    let hash = hasher.finish().to_le_bytes();
    let value = u32::from_le_bytes([hash[0], hash[1], hash[2], hash[3]]);
    value.max(1)
}

#[cfg(test)]
mod table_default_as_of_tests {
    use super::table_default_as_of;

    #[test]
    fn a_default_changed_before_the_first_generation_drops_the_staged_one() {
        use pintail_meta::MetaStore;
        let directory = tempfile::tempdir().expect("directory");
        let store = MetaStore::open(&directory.path().join("meta.db")).expect("open");
        store
            .create_local_database("db-1", "app", "2026-12-22T00:00:00Z")
            .expect("database");
        store
            .begin_local_table("db-1", "orders", "[\"id\"]")
            .expect("table");
        let staged = super::first_generation_charset_key("db-1", "orders");
        store.set_setting(&staged, "latin1").expect("staged");
        let mut deferred = Vec::new();
        super::defer_table_default(
            &store,
            "db-1",
            "orders",
            "ALTER TABLE orders DEFAULT CHARSET utf8mb4",
            &mut deferred,
        )
        .expect("deferred");
        assert_eq!(store.setting(&staged).expect("read"), None);
        assert!(deferred.is_empty());
    }

    #[test]
    fn a_default_read_after_a_copy_counts_only_past_the_log_end_read_with_it() {
        let mark = "latin1 read before 3e11fa47-71ca-11e1-9e33-c80aa9429562 binlog.000012:900";
        let server = Some("3e11fa47-71ca-11e1-9e33-c80aa9429562");
        assert_eq!(
            table_default_as_of("utf8mb4", "binlog.000001:4", None),
            Some("utf8mb4".to_owned())
        );
        assert_eq!(table_default_as_of(mark, "binlog.000012:400", server), None);
        assert_eq!(table_default_as_of(mark, "binlog.000012:900", server), None);
        assert_eq!(
            table_default_as_of(mark, "binlog.000012:901", server),
            Some("latin1".to_owned())
        );
        assert_eq!(
            table_default_as_of(mark, "binlog.000013:4", server),
            Some("latin1".to_owned())
        );
        // A log number that outgrew its padding is the later one.
        assert_eq!(
            table_default_as_of(
                "latin1 read before server_id=1 binlog.999999:900",
                "binlog.1000000:4",
                Some("server_id=1")
            ),
            Some("latin1".to_owned())
        );
        // Renumbered logs start again below the end.
        assert_eq!(table_default_as_of(mark, "binlog.000001:4", server), None);
        assert_eq!(table_default_as_of(mark, "not a position", server), None);
        // An end without the server it was read from counts for nothing.
        assert_eq!(
            table_default_as_of(
                "latin1 read before binlog.000012:900",
                "binlog.000013:4",
                server
            ),
            None
        );
        assert_eq!(
            super::mark_end_source(mark),
            Some(("3e11fa47-71ca-11e1-9e33-c80aa9429562", "binlog"))
        );
        assert_eq!(super::mark_end_source("latin1"), None);
        // Only on the server the stream reads, and in the log the end was
        // read from; a server not known counts as another.
        assert_eq!(
            table_default_as_of(mark, "binlog.000013:4", Some("server_id=7")),
            None
        );
        assert_eq!(table_default_as_of(mark, "binlog.000013:4", None), None);
        assert_eq!(table_default_as_of(mark, "relay.000013:4", server), None);
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_copy_is_passed_by_names_and_else_by_the_order_of_the_logs() {
        const SERVER: &str = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
        let read = |file: &str, pos, set: Option<&str>| SnapshotCheckpointRecord {
            kind: "gtid".to_owned(),
            gtid_set: set.map(|set| format!("{SERVER}:{set}")),
            binlog_file: Some(file.to_owned()),
            binlog_pos: Some(pos),
        };
        let place = |file: &str, pos, set: Option<&str>| {
            super::copy_place(&match set {
                Some(set) => super::SnapshotPosition::Gtid {
                    set: format!("{SERVER}:{set}"),
                    file: Some(file.to_owned()),
                    position: Some(pos),
                },
                None => super::SnapshotPosition::FilePosition {
                    file: file.to_owned(),
                    position: pos,
                },
            })
            .expect("a place")
        };
        for (copied, stream, passed) in [
            (("bin.000009", 500, None), ("bin.000009", 499, None), false),
            (("bin.000009", 500, None), ("bin.000009", 500, None), true),
            (("bin.000009", 500, None), ("bin.000010", 4, None), true),
            // The number outgrew its padding.
            (("bin.999999", 500, None), ("bin.1000000", 4, None), true),
            (("bin.1000000", 4, None), ("bin.999999", 500, None), false),
            // Another server's log, by its name.
            (("bin.000009", 500, None), ("log.000010", 4, None), false),
            // Renumbered, or after a failover: only the names count.
            (
                ("bin.000462", 9, Some("1-9")),
                ("bin.000001", 4, Some("1-9")),
                true,
            ),
            (
                ("bin.000001", 4, Some("1-9")),
                ("bin.000462", 9, Some("1-8")),
                false,
            ),
            // One of them has none.
            (
                ("bin.000009", 500, Some("1-9")),
                ("bin.000010", 4, None),
                true,
            ),
        ] {
            assert_eq!(
                super::copy_passed(
                    &place(copied.0, copied.1, copied.2),
                    &read(stream.0, stream.1, stream.2)
                ),
                passed,
                "{copied:?} {stream:?}"
            );
        }
        assert!(super::copy_place(&super::SnapshotPosition::Unavailable).is_none());
        // An account that is not told where the log ends.
        let unplaced = |set: &str| {
            super::copy_place(&super::SnapshotPosition::Gtid {
                set: set.to_owned(),
                file: None,
                position: None,
            })
        };
        let named = unplaced(&format!("{SERVER}:1-9")).expect("the names are a place");
        for (applied, passed) in [(Some("1-8"), false), (Some("1-9"), true), (None, false)] {
            let stream = read("bin.000009", 500, applied);
            assert_eq!(super::copy_passed(&named, &stream), passed, "{applied:?}");
        }
        assert!(unplaced("0-1-9").is_none(), "MariaDB's cannot be compared");
        assert!(!super::copy_passed("?", &read("bin.000001", 4, None)));
    }

    /// A whole table keeps its entry in a probe that lacks it. Not one the
    /// configuration leaves out, one that was dropped, or half a copy.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn a_stored_probe_keeps_the_whole_tables_a_fresh_one_lacks() {
        use super::{ProbeReport, SourceTable};
        use serde_json::json;
        let table = |name: &str, rows: u64, key: &str| {
            json!({
                "name": name, "engine": "InnoDB", "estimated_rows": rows, "columns": [],
                "key": {"mode": "primary", "index_name": "PRIMARY", "columns": [key]},
                "unique_keys": [], "requires_reconciliation": false, "foreign_keys": [],
                "warnings": [],
            })
        };
        let probe = |tables: Vec<serde_json::Value>| {
            serde_json::from_value::<ProbeReport>(json!({
                "database": "shop",
                "server": {"version": "8.4.0", "version_comment": "", "flavor": "mysql"},
                "variables": {}, "grants": [],
                "capabilities": {
                    "log_bin": true, "row_binlog": true, "full_row_image": true,
                    "full_row_metadata": true, "replication_grants": true,
                    "global_read_lock": true, "gtid_available": true,
                    "recommended_mode": "cdc", "reasons": [],
                },
                "tables": tables, "warnings": [],
            }))
            .expect("report")
        };
        let directory = tempfile::tempdir().expect("directory");
        let metadata = MetaStore::open(&directory.path().join("meta.db")).expect("open");
        let now = "2026-09-13T00:00:00Z";
        metadata
            .upsert_database("db", "shop", b"unused", now)
            .expect("database");
        let names = ["stays", "Away", "rekeyed", "left_out", "dropped", "half"];
        let stored = probe(names.iter().map(|name| table(name, 1, "id")).collect());
        let stored = serde_json::to_string(&stored).expect("json");
        metadata
            .update_database_probe("db", &stored, "cdc", now)
            .expect("stored");
        // The configuration never let it be copied, so nothing tracks it.
        for name in names.into_iter().filter(|name| *name != "left_out") {
            metadata
                .upsert_snapshot_table("db", name, Some("[\"id\"]"), None)
                .expect("table");
            if name != "half" {
                metadata.complete_snapshot_table("db", name).expect("whole");
            }
        }
        metadata
            .mark_table_orphaned("db", "dropped", "DROP TABLE", now)
            .expect("dropped");
        let fresh = probe(vec![
            table("stays", 2, "id"),
            table("rekeyed", 2, "uid"),
            table("unknown", 2, "id"),
        ]);
        let taken = |metadata: &MetaStore| {
            let begun = super::ProbeStart::now(metadata, "db").expect("begun");
            let probe = begun.found(fresh.clone());
            super::live_probe_json(metadata, "db", &probe, super::Own::None).expect("stored")
        };
        let entries = |metadata: &MetaStore| {
            let stored = taken(metadata);
            let stored = serde_json::from_str::<ProbeReport>(&stored).expect("report");
            let entry = |table: SourceTable| {
                format!(
                    "{} {} {}",
                    table.name,
                    table.key.columns.join(","),
                    table.estimated_rows.unwrap_or_default()
                )
            };
            stored.tables.into_iter().map(entry).collect::<Vec<_>>()
        };
        assert_eq!(
            entries(&metadata),
            ["stays id 2", "rekeyed uid 2", "unknown id 2", "Away id 1",]
        );
        // A retired table leaves the stored probe at once if one had missed it.
        let stored = taken(&metadata);
        metadata
            .refresh_database_probe_json("db", &stored, now)
            .expect("stored");
        for name in ["Away", "stays"] {
            super::forget_missed_table(&metadata, "db", name).expect("forget");
        }
        let stored = metadata.database("db").expect("read").expect("database");
        let stored = stored.probe_json.expect("probe");
        assert!(!stored.contains("Away") && stored.contains("stays"));
    }

    /// The source, or a proxy before it, takes the connection and says nothing.
    #[tokio::test(start_paused = true)]
    async fn a_source_that_is_silent_does_not_hold_the_look_at_its_log() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await;
        let listener = listener.expect("an address");
        let port = listener.local_addr().expect("a port").port();
        let taken = tokio::spawn(async move {
            let mut taken = Vec::new();
            while let Ok((client, _)) = listener.accept().await {
                taken.push(client);
            }
        });
        let dsn = format!("mysql://pintail:pintail@127.0.0.1:{port}/app");
        let opts = mysql_async::Opts::from_url(&dsn).expect("DSN");
        let source = super::guard::bound(&opts, None);
        let position = super::StreamPosition::from_checkpoint(
            super::SnapshotCheckpointRecord {
                kind: "filepos".to_owned(),
                gtid_set: None,
                binlog_file: Some("mysql-bin.000009".to_owned()),
                binlog_pos: Some(500),
            },
            super::SourceFlavor::Mysql,
        )
        .expect("position");
        let look = super::can_be_opened(&source, &position, false);
        let look = tokio::time::timeout(std::time::Duration::from_secs(600), look).await;
        assert!(look.expect("it ends").is_err());
        taken.abort();
    }

    #[test]
    fn the_watermark_is_the_sources_end_not_the_cycles_length() {
        use super::{SourceLogEnd, StreamObservation, Watermark};
        const SERVER: &str = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
        let position = |kind: &str, file: &str, set: &str| {
            super::StreamPosition::from_checkpoint(
                super::SnapshotCheckpointRecord {
                    kind: kind.to_owned(),
                    gtid_set: Some(format!("{SERVER}:{set}")),
                    binlog_file: Some(file.to_owned()),
                    binlog_pos: Some(500),
                },
                super::SourceFlavor::Mysql,
            )
            .expect("position")
        };
        let end = |file: &str, pos, set: &str| SourceLogEnd {
            file: file.to_owned(),
            pos,
            gtid_set: super::MysqlGtidSet::parse(&format!("{SERVER}:{set}")).ok(),
            clock_offset_ms: Some(2_000),
            diverged: false,
        };
        let gtid = position("gtid", "mysql-bin.000009", "1-50");
        let files = position("filepos", "mysql-bin.999999", "1-50");
        let against = |position: &super::StreamPosition, end: SourceLogEnd| {
            StreamObservation {
                end: Some(end.seen_from(position)),
                ..StreamObservation::default()
            }
            .outcome(position, 500)
            .watermark
        };
        let behind = |transactions| Watermark::Behind { transactions };
        for (end, expected) in [
            // A source whose files were renumbered is still read to its end.
            (end("mysql-bin.000012", 900, "1-50"), Watermark::Reached),
            (end("mysql-bin.000009", 900, "1-60"), behind(Some(10))),
            // A missing transaction is missing wherever the offsets sort: the
            // answer may come from another server than the stream does.
            (end("mysql-bin.000009", 500, "1-51"), behind(Some(1))),
            (end("mysql-bin.000002", 100, "1-51"), behind(Some(1))),
            // A server that lacks what was applied took over from the one
            // that had it. Its end says nothing about this replica's rows.
            (end("mysql-bin.000009", 500, "1-49"), Watermark::Unknown),
        ] {
            assert_eq!(against(&gtid, end.clone()), expected, "{end:?}");
        }
        assert_eq!(
            against(&files, end("mysql-bin.999999", 500, "1-60")),
            Watermark::Reached
        );
        assert_eq!(
            against(&files, end("mysql-bin.1000000", 4, "1-60")),
            behind(None)
        );

        // The source was asked while the replica was at 50, and named 60. The
        // stream then read on past it: the end named is reached all the same.
        let asked = end("mysql-bin.000009", 900, "1-60").seen_from(&gtid);
        let at = |set| position("gtid", "mysql-bin.000009", set);
        assert_eq!(asked.standing(&at("1-59"), 500), behind(Some(1)));
        assert_eq!(asked.standing(&at("1-60"), 500), Watermark::Reached);
        assert_eq!(asked.standing(&at("1-61"), 500), Watermark::Reached);
        // Asked again because the first answer lacked 61, and naming 62: that
        // one is known to be missing.
        let again = end("mysql-bin.000009", 990, "1-62").seen_from(&at("1-61"));
        assert_eq!(again.standing(&at("1-61"), 990), behind(Some(1)));
        // A server that lacked 50 when asked is another one, and still is once
        // the stream has read all of its own.
        let other = end("mysql-bin.000009", 500, "1-49").seen_from(&gtid);
        assert_eq!(other.standing(&at("1-61"), 500), Watermark::Unknown);

        let mut observed = StreamObservation::default();
        assert_eq!(
            observed.outcome(&gtid, 500),
            super::StreamOutcome::default(),
            "a source that was not asked proves nothing"
        );
        observed.end = Some(end("mysql-bin.000009", 900, "1-60"));
        let outcome = observed.outcome(&gtid, 500);
        assert_eq!(
            outcome.watermark,
            Watermark::Behind {
                transactions: Some(10)
            }
        );
        assert_eq!(outcome.lag, None, "nothing was applied");
        // Applied ten seconds after it was written, on a source whose clock
        // runs two seconds ahead of this one.
        let written = u32::try_from(chrono::Utc::now().timestamp() - 10).expect("a u32 time");
        observed.applied(Some(written));
        let lag = observed.outcome(&gtid, 500).lag.expect("a lag").as_secs();
        assert!((12..=14).contains(&lag), "{lag}");
    }

    #[test]
    fn an_unreadable_create_still_names_its_table() {
        let created = |sql: &str| super::created_table(sql, "app".into(), "");
        let name = |sql: &str| created(sql).map(|(name, _)| name);
        for (sql, if_not_exists) in [
            ("CREATE TABLE IF NOT EXISTS t(a int)", true),
            ("CREATE TABLE t(a int)", false),
            ("CREATE TABLE `if` (`not` int)", false),
        ] {
            assert_eq!(created(sql).map(|(_, says)| says), Some(if_not_exists));
        }
        assert_eq!(
            name("CREATE TABLE t2 (\n  fld1 int(6) unsigned zerofill) charset utf8mb4"),
            Some("t2".to_owned())
        );
        assert_eq!(
            name("create table if not exists `odd``name`(a int)"),
            Some("odd`name".to_owned())
        );
        assert_eq!(name("CREATE TABLE app.t3 LIKE t2"), Some("t3".to_owned()));
        assert_eq!(
            name("CREATE TABLE `app`.`dotted.name` (a int)"),
            Some("dotted.name".to_owned())
        );
        assert_eq!(
            name("CREATE TABLE other.t4 (a int)"),
            None,
            "another schema"
        );
        assert_eq!(
            name("CREATE TEMPORARY TABLE t5 (a int)"),
            None,
            "never in row events"
        );
        assert_eq!(name("ALTER TABLE t2 ADD COLUMN b int"), None);
        assert_eq!(name("CREATE INDEX i ON t2 (a)"), None);
        // As MariaDB logs a CREATE OR REPLACE its client wrote that way.
        assert_eq!(
            name("CREATE /*M!100005 OR REPLACE */ TABLE t6 (a int)"),
            Some("t6".to_owned())
        );
        assert_eq!(name("CREATE TABLE`t7`(a int)"), Some("t7".to_owned()));
        assert_eq!(
            super::created_table("CREATE TABLE t8 (a int)", "app".into(), "other"),
            None,
            "made in another database's session"
        );
    }

    /// Which tables an unreadable DDL quarantines. Saying yes too often
    /// costs a resync; saying no too rarely leaves the replica disagreeing
    /// with its source, so the boundary check errs toward yes.
    #[test]
    fn an_unreadable_statement_names_the_tables_it_mentions() {
        use super::{Database, statement_names_table};
        let app = Database::from("app");
        let create = "CREATE TABLE \"LedgerTemplate\" (\"id\" INT)";
        assert!(statement_names_table(create, app, "LedgerTemplate"));
        assert!(statement_names_table(create, app, "ledgertemplate"));
        // A different table of similar spelling is not named.
        assert!(!statement_names_table(create, app, "Ledger"));
        assert!(!statement_names_table(create, app, "TemplateVersion"));
        // Backticks, qualifiers and trailing punctuation still delimit it.
        assert!(statement_names_table(
            "ALTER TABLE `app`.`events` ADD COLUMN x INT",
            app,
            "events"
        ));
        assert!(!statement_names_table(
            "ALTER TABLE `app`.`events2` ADD x INT",
            app,
            "events"
        ));
        assert!(!statement_names_table("CREATE TABLE t (id INT)", app, ""));
    }
    use super::{
        CdcOptions, CdcTarget, PendingMutation, PendingTransaction, StreamPosition,
        generated_server_id, new_table_matches, push_mutations, sanitize_binlog_filename,
    };
    use pintail_meta::{MetaStore, SnapshotCheckpointRecord};
    use pintail_probe::{SourceColumn, SourceFlavor, SourceKey, SourceTable};
    use pintail_store::{StoreOptions, TableStore};
    use pintail_types::{DataType, KeyMode, KeyPart, PrimaryKey, StoredRow, Value};

    /// A source that can stream, with no tables of its own.
    fn streamable_source() -> pintail_probe::ProbeReport {
        serde_json::from_str(
            r#"{
                "database": "app",
                "server": {
                    "version": "8.4.0",
                    "version_comment": "MySQL Community Server",
                    "flavor": "mysql"
                },
                "variables": {},
                "grants": [],
                "capabilities": {
                    "log_bin": true,
                    "row_binlog": true,
                    "full_row_image": true,
                    "full_row_metadata": true,
                    "replication_grants": true,
                    "global_read_lock": true,
                    "gtid_available": true,
                    "recommended_mode": "cdc",
                    "reasons": []
                },
                "tables": [],
                "warnings": []
            }"#,
        )
        .expect("probe report")
    }

    /// Every tracked table dropped and re-created leaves nothing to open:
    /// dropped tables are retained for reading, not streamed. Refusing that
    /// run stranded the database, because the CREATE events that supersede
    /// the retained rows are only ever read by a run.
    #[test]
    fn a_run_with_no_targets_is_allowed_when_it_can_adopt_new_tables() {
        use super::validate_configuration;
        let report = streamable_source();
        let adopting = CdcOptions {
            auto_include_new_tables: true,
            new_table_root: Some(std::path::PathBuf::from("/tables")),
            ..CdcOptions::default()
        };
        validate_configuration(&report, &[], &adopting).expect("a run that can adopt is allowed");

        // Without a root there is nowhere to put an adopted table, so an
        // empty run really has nothing to do and stays a configuration error.
        let barren = CdcOptions {
            auto_include_new_tables: true,
            new_table_root: None,
            ..CdcOptions::default()
        };
        assert!(validate_configuration(&report, &[], &barren).is_err());
        let excluded = CdcOptions {
            auto_include_new_tables: false,
            new_table_root: Some(std::path::PathBuf::from("/tables")),
            ..CdcOptions::default()
        };
        assert!(validate_configuration(&report, &[], &excluded).is_err());
    }

    /// Superseding a generation removes the old files first and commits the
    /// metadata last. Committed first, a crash in between leaves a live
    /// table row beside the old generation's files, and every later cycle
    /// is refused when it opens them - change capture stops for the whole
    /// database. Proven here by failing the removal: the row must still be
    /// marked dropped.
    #[cfg(unix)]
    #[test]
    fn a_supersession_that_cannot_remove_the_old_files_commits_nothing() {
        use std::os::unix::fs::PermissionsExt as _;
        let workspace = tempfile::tempdir().expect("tempdir");
        let root = workspace.path().join("tables");
        let old = super::new_table_directory(&root, "events");
        std::fs::create_dir_all(&old).expect("old generation");
        std::fs::write(old.join("table.wal"), b"old").expect("old file");
        std::fs::create_dir_all(root.join(".probe")).expect("probe");

        let metadata_path = workspace.path().join("meta.db");
        let metadata = MetaStore::open(&metadata_path).expect("metadata");
        metadata
            .upsert_database("source", "app", b"unused", "2026-09-14T00:00:00Z")
            .expect("database");
        metadata
            .upsert_snapshot_table("source", "events", Some("[\"id\"]"), Some("[\"id\"]"))
            .expect("table");
        metadata
            .mark_table_orphaned(
                "source",
                "events",
                "DROP TABLE events",
                "2026-09-14T00:00:01Z",
            )
            .expect("orphan");

        let mut permissions = std::fs::metadata(&root).expect("root").permissions();
        let original = permissions.mode();
        permissions.set_mode(0o555);
        std::fs::set_permissions(&root, permissions).expect("seal the root");
        // A privileged runner ignores the seal, and then this proves nothing.
        let sealed = std::fs::remove_dir_all(root.join(".probe")).is_err();

        let outcome = super::supersede_generation(
            &metadata,
            "source",
            &root,
            &mut [],
            &std::collections::BTreeMap::new(),
            "events",
            true,
        );

        let mut restored = std::fs::metadata(&root).expect("root").permissions();
        restored.set_mode(original);
        std::fs::set_permissions(&root, restored).expect("unseal the root");
        if !sealed {
            return;
        }

        assert!(outcome.is_err(), "the removal must fail under the seal");
        let records = metadata.tables("source").expect("tables");
        assert!(
            records[0].orphaned_at.is_some(),
            "the table stays dropped until its old files are gone"
        );
    }

    /// A process killed between writing a batch and checkpointing it leaves
    /// rows above the checkpoint. Their replay is in order; only rows nobody
    /// announced, or a checkpoint that has moved since, keep the stored floor.
    #[test]
    fn rows_an_unfinished_apply_left_past_the_checkpoint_do_not_raise_the_floor() {
        let workspace = tempfile::tempdir().expect("CDC workspace");
        let mut metadata =
            MetaStore::open(&workspace.path().join("pintail-meta.db")).expect("metadata");
        metadata
            .upsert_database("source", "app", b"unused", "2026-09-24T00:00:00Z")
            .expect("database");
        let checkpoint = |pos| SnapshotCheckpointRecord {
            kind: "filepos".to_owned(),
            gtid_set: None,
            binlog_file: Some("mysql-bin.000003".to_owned()),
            binlog_pos: Some(pos),
        };
        let at = |pos| {
            StreamPosition::from_checkpoint(checkpoint(pos), SourceFlavor::Mysql).expect("position")
        };
        let floor = |metadata: &MetaStore, pos, stored| {
            crate::resume_floor(metadata, "source", &at(pos), stored).expect("floor")
        };
        assert_eq!(floor(&metadata, 900, 500), 500, "nothing was announced");

        metadata
            .record_cdc_apply_intent(
                "source",
                &pintail_meta::CdcApplyIntent {
                    floor: 200,
                    highest: 500,
                    binlog_file: "mysql-bin.000003".to_owned(),
                    binlog_pos: 900,
                },
            )
            .expect("intent");
        assert_eq!(
            floor(&metadata, 900, 500),
            200,
            "the whole batch was stored"
        );
        assert_eq!(
            floor(&metadata, 900, 350),
            200,
            "part of the batch was stored"
        );
        assert_eq!(
            floor(&metadata, 900, 150),
            150,
            "none of the batch was stored"
        );
        assert_eq!(floor(&metadata, 900, 501), 501, "rows nobody announced");
        assert_eq!(floor(&metadata, 901, 500), 500, "another checkpoint");

        metadata
            .commit_cdc_checkpoint("source", &checkpoint(950), &[], "2026-09-24T00:00:01Z")
            .expect("checkpoint");
        assert_eq!(metadata.cdc_apply_intent("source").expect("intent"), None);
        assert_eq!(floor(&metadata, 950, 500), 500, "the apply finished");

        // A checkpoint part-way through a replay names what is still
        // stored above it, so a process killed after it replays again.
        let unfinished = pintail_meta::CdcApplyIntent {
            floor: 600,
            highest: 800,
            binlog_file: "mysql-bin.000003".to_owned(),
            binlog_pos: 1_000,
        };
        metadata
            .commit_cdc_checkpoint_leaving(
                "source",
                &checkpoint(1_000),
                &[],
                "2026-09-24T00:00:02Z",
                None,
                Some(&unfinished),
            )
            .expect("checkpoint inside a replay");
        assert_eq!(
            metadata.cdc_apply_intent("source").expect("intent"),
            Some(unfinished)
        );
        assert_eq!(floor(&metadata, 1_000, 800), 600, "the replay goes on");
        assert_eq!(floor(&metadata, 1_000, 801), 801, "rows nobody announced");
    }

    #[test]
    fn file_position_versions_are_ordered_and_deterministic() {
        let position = StreamPosition::from_checkpoint(
            SnapshotCheckpointRecord {
                kind: "filepos".to_owned(),
                gtid_set: None,
                binlog_file: Some("mysql-bin.000007".to_owned()),
                binlog_pos: Some(4),
            },
            SourceFlavor::Mysql,
        )
        .expect("position");
        assert!(
            position.version(200, 0).expect("first") < position.version(201, 0).expect("second")
        );
        assert_eq!(
            position.version(200, 3).expect("deterministic"),
            position.version(200, 3).expect("deterministic")
        );
        assert_ne!(generated_server_id("a"), 0);
    }

    #[test]
    fn a_gtid_resume_names_no_file_so_renumbered_binlogs_still_resume() {
        let checkpoint = |kind: &str| SnapshotCheckpointRecord {
            kind: kind.to_owned(),
            gtid_set: Some("3E11FA47-71CA-11E1-9E33-C80AA9429562:1-4".to_owned()),
            binlog_file: Some("binlog.000462".to_owned()),
            binlog_pos: Some(30_508),
        };
        let gtid = StreamPosition::from_checkpoint(checkpoint("gtid"), SourceFlavor::Mysql)
            .expect("gtid position");
        assert_eq!(gtid.requested_file(), None);
        gtid.request(7, true).expect("a GTID request encodes");
        let filepos = StreamPosition::from_checkpoint(checkpoint("filepos"), SourceFlavor::Mysql)
            .expect("file position");
        assert_eq!(filepos.requested_file(), Some(("binlog.000462", 30_508)));
    }

    #[test]
    fn a_transaction_numbered_below_the_stored_rows_versions_above_them() {
        let mut position = StreamPosition::from_checkpoint(
            SnapshotCheckpointRecord {
                kind: "gtid".to_owned(),
                gtid_set: Some("3E11FA47-71CA-11E1-9E33-C80AA9429562:1-900".to_owned()),
                binlog_file: Some("binlog.000462".to_owned()),
                binlog_pos: Some(4),
            },
            SourceFlavor::Mysql,
        )
        .expect("position");
        let open = |position: &mut StreamPosition, sequence| {
            position.pending_gtid = Some(super::GtidIdentity {
                sid: [7; 16],
                tag: None,
                sequence,
            });
        };
        // Freshly copied rows sit at version zero: any transaction follows.
        open(&mut position, 1);
        assert_eq!(position.version(120, 0).expect("first"), (1 << 24) + 1);
        // Where the numbers go on, a transaction's own is its slot.
        open(&mut position, 900);
        position.floor = position.version(120, 3).expect("stored");
        open(&mut position, 901);
        assert_eq!(position.version(120, 0).expect("next"), (901 << 24) + 1);
        // A server that counts from one again goes on above what is stored,
        // and a replay from the same floor finds the same version.
        open(&mut position, 2);
        assert_eq!(position.version(120, 0).expect("low"), (901 << 24) + 1);
        assert_eq!(position.version(120, 9).expect("low"), (901 << 24) + 10);
    }

    /// Two counts far apart that alternate, as of a primary and a heartbeat
    /// of its replica, or of two tags: a slot each, for as long as they do.
    #[test]
    fn counts_that_alternate_use_one_slot_a_transaction() {
        let mut position = StreamPosition::from_checkpoint(
            SnapshotCheckpointRecord {
                kind: "gtid".to_owned(),
                gtid_set: Some("3E11FA47-71CA-11E1-9E33-C80AA9429562:1-900".to_owned()),
                binlog_file: Some("binlog.000462".to_owned()),
                binlog_pos: Some(4),
            },
            SourceFlavor::Mysql,
        )
        .expect("position");
        let first = 100_000_000_u64;
        let mut last = 0;
        for round in 0..20_000 {
            for (sid, sequence) in [([7; 16], first + round), ([9; 16], 1 + round)] {
                position.pending_gtid = Some(super::GtidIdentity {
                    sid,
                    tag: None,
                    sequence,
                });
                let version = position.version(120, 0).expect("a version");
                assert!(version > last, "round {round}");
                last = version;
                position.close_transaction(1, Some(version)).expect("close");
            }
        }
        assert_eq!(last >> 24, first + 39_999);
        assert_eq!(position.carry, 0);
    }

    /// An event says where it ends in 32 bits.
    #[test]
    fn a_source_without_the_look_is_named_once_an_hour() {
        use super::Look::{Failed, Late, Made, Unneeded};
        let mut looks = super::Looks::default();
        let begins = std::time::Instant::now();
        let mut says = |look: super::Look, minutes: u64| {
            let now = begins + std::time::Duration::from_secs(60 * minutes);
            looks.is_worth_a_word(look, now)
        };
        assert!(!says(Made, 0));
        assert!(says(Failed, 0));
        assert!((1..60).all(|minute| !says(Failed, minute)));
        // That none was needed says nothing of whether one can be made.
        assert!(!says(Unneeded, 59));
        assert!(says(Failed, 60));
        assert!(!says(Failed, 119));
        assert!(says(Made, 119));
        assert!(!says(Made, 120));
        assert!(says(Failed, 121));
        // A purge says nothing of whether a look can be made.
        assert!(says(Late, 121));
        assert!((122..121 + 24 * 60).all(|minute| !says(Late, minute)));
        assert!(says(Late, 121 + 24 * 60));
    }

    #[test]
    fn a_file_past_four_gigabytes_records_no_place() {
        let mut position = StreamPosition::from_checkpoint(
            SnapshotCheckpointRecord {
                kind: "gtid".to_owned(),
                gtid_set: Some("3E11FA47-71CA-11E1-9E33-C80AA9429562:1-4".to_owned()),
                binlog_file: Some("bin.000002".to_owned()),
                binlog_pos: Some(900),
            },
            SourceFlavor::Mysql,
        )
        .expect("position");
        position.sent_by = Some("a".to_owned());
        let head = |file: &str| crate::lineage::LogHead {
            file: file.to_owned(),
            begun: 70,
            server: 1,
            sent_by: Some("a".to_owned()),
        };
        position.opened(head("bin.000002"), None, true);
        // It is read from its beginning, and says less than the place does.
        for offset in [200, 500, 1 << 20, 3 << 30, (1 << 32) - 100] {
            position.has_come_to(offset);
            assert!(position.place_at("bin.000002", offset).is_some());
        }
        for wrapped in [300, 1 << 20, 3 << 30] {
            position.has_come_to(wrapped);
            assert!(position.place_at("bin.000002", wrapped).is_none());
        }
        position.opened(head("bin.000003"), None, false);
        position.has_come_to(300);
        assert!(position.place_at("bin.000003", 300).is_some());
        // A batch of the file before is stored after the next one was opened.
        assert!(position.place_at("bin.000002", 300).is_none());
    }

    #[test]
    fn gtid_versions_carry_backfill_sized_transactions() {
        let mut position = StreamPosition::from_checkpoint(
            SnapshotCheckpointRecord {
                kind: "gtid".to_owned(),
                gtid_set: Some("3E11FA47-71CA-11E1-9E33-C80AA9429562:1-4".to_owned()),
                binlog_file: Some("mysql-bin.000002".to_owned()),
                binlog_pos: Some(4),
            },
            SourceFlavor::Mysql,
        )
        .expect("position");
        position.pending_gtid = Some(super::GtidIdentity {
            sid: [7; 16],
            tag: None,
            sequence: 5,
        });
        // The soak's first 256k-row backfill batch quarantined its table
        // under the old 65,535-mutation budget; that size must encode.
        position
            .version(200, 256_000)
            .expect("a 256k-row transaction encodes");
        assert!(
            position.version(200, 100_000).expect("low")
                < position.version(200, 100_001).expect("high")
        );
        // Upgrade safety: any later transaction's version under the 24-bit
        // layout exceeds any earlier one stored under the old 16-bit layout,
        // because GTID sequences only increase.
        let old_layout_ceiling = (5_u64 << 16) | 0xFFFF;
        position.pending_gtid = Some(super::GtidIdentity {
            sid: [7; 16],
            tag: None,
            sequence: 6,
        });
        assert!(position.version(200, 0).expect("next transaction") > old_layout_ceiling);
    }

    #[test]
    fn a_transaction_past_one_slot_pushes_the_next_one_above_it() {
        let mut position = StreamPosition::from_checkpoint(
            SnapshotCheckpointRecord {
                kind: "gtid".to_owned(),
                gtid_set: Some("3E11FA47-71CA-11E1-9E33-C80AA9429562:1-4".to_owned()),
                binlog_file: Some("mysql-bin.000002".to_owned()),
                binlog_pos: Some(4),
            },
            SourceFlavor::Mysql,
        )
        .expect("position");
        let open = |position: &mut StreamPosition, sequence| {
            position.pending_gtid = Some(super::GtidIdentity {
                sid: [7; 16],
                tag: None,
                sequence,
            });
        };
        open(&mut position, 5);
        assert_eq!(position.ordinal_budget(), u64::MAX);
        // Forty million mutations: two whole slots and part of a third.
        let mutations = 40_000_000_u64;
        let slot_edge = position.version(200, (1 << 24) - 2).expect("slot edge");
        let past_edge = position.version(200, (1 << 24) - 1).expect("past edge");
        assert_eq!(past_edge, slot_edge + 1);
        let last = position.version(200, mutations - 1).expect("last");
        assert_eq!(last, (5 << 24) + mutations);
        position
            .close_transaction(mutations, Some(last))
            .expect("close");
        assert_eq!(position.carry, 2);

        // The next transaction is numbered above every one of them, and one
        // that stays inside its slot leaves the carry alone.
        open(&mut position, 6);
        assert_eq!(position.version(300, 0).expect("first"), (8 << 24) + 1);
        position.close_transaction(1 << 23, None).expect("close");
        assert_eq!(position.carry, 2);

        // Exactly one slot's worth runs one mutation into the next.
        open(&mut position, 7);
        let full = position.version(400, (1 << 24) - 1).expect("full slot");
        position
            .close_transaction(1 << 24, Some(full))
            .expect("close");
        open(&mut position, 8);
        assert!(position.version(500, 0).expect("after a full slot") > full);

        // A slot number past forty bits has no version.
        position.carry = (1 << 40) - 8;
        position.version(500, 0).expect_err("slot overflow");
    }

    #[test]
    fn rows_the_position_does_not_account_for_are_noticed() {
        let mut position = StreamPosition::from_checkpoint(
            SnapshotCheckpointRecord {
                kind: "gtid".to_owned(),
                gtid_set: Some("3E11FA47-71CA-11E1-9E33-C80AA9429562:1-900".to_owned()),
                binlog_file: Some("mysql-bin.000002".to_owned()),
                binlog_pos: Some(4),
            },
            SourceFlavor::Mysql,
        )
        .expect("position");
        let lost = |position: &StreamPosition, recorded: Option<u64>| {
            let recorded = recorded.map(|floor| floor.to_string());
            super::rows_past_the_position(position, position.floor, recorded.as_deref()).is_some()
        };
        // Rows of the last transaction applied, and a repair's above them.
        position.floor = (900 << 24) + 40;
        assert!(!lost(&position, None));
        assert!(position.marks("db-1", position.floor).is_empty());
        // Rows of the one after it: the position is behind the tables.
        position.floor = (901 << 24) + 1;
        assert!(lost(&position, None));
        assert!(lost(&position, Some((900 << 24) + 1)));
        // A promoted replica's first ten went above what was stored, and the
        // checkpoint said so.
        for sequence in 1..=10 {
            position.pending_gtid = Some(super::GtidIdentity {
                sid: [9; 16],
                tag: None,
                sequence,
            });
            let version = position.version(200, 0).expect("a version");
            position.close_transaction(1, Some(version)).expect("close");
        }
        let marks = position.marks("db-1", position.floor);
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0].1, position.floor.to_string());
        assert!(!lost(&position, Some(position.floor)));
        assert!(lost(&position, Some(position.floor - (1 << 24))));
    }

    #[test]
    fn strips_non_filename_trailers_from_rotate_events() {
        assert_eq!(
            sanitize_binlog_filename("mysql-bin.000002\u{fffd}\u{5cf}\u{fffd}")
                .expect("sanitized filename"),
            "mysql-bin.000002"
        );
    }

    #[test]
    fn new_table_allow_and_deny_rules_are_case_insensitive() {
        let mut options = CdcOptions::default();
        assert!(new_table_matches("events", &options));
        options.new_table_includes.insert("Events".to_owned());
        assert!(new_table_matches("events", &options));
        assert!(!new_table_matches("audit", &options));
        options.new_table_excludes.insert("EVENTS".to_owned());
        assert!(!new_table_matches("events", &options));
    }

    #[test]
    fn key_promotion_and_demotion_require_a_resnapshot_boundary() {
        let keyless = source_table(KeyMode::AppendRowId);
        let primary = source_table(KeyMode::Primary);
        for (previous, refreshed) in [(&keyless, primary.clone()), (&primary, keyless.clone())] {
            let refusal = pintail_probe::stabilize_source_table(previous, refreshed)
                .expect_err("a key change is a resnapshot boundary");
            // The marker is what the store-rebuilding path matches on, so the
            // reason has to carry it and not just read well.
            assert!(
                refusal.starts_with(pintail_probe::IN_PLACE_REFUSAL)
                    && refusal.contains("physical key"),
                "{refusal}",
            );
        }
    }

    #[test]
    fn tracked_reopen_restores_collation_from_schema_history() {
        let workspace = tempfile::tempdir().expect("CDC workspace");
        let metadata_path = workspace.path().join("pintail-meta.db");
        let table_directory = workspace.path().join("events");
        let mut current = source_table(KeyMode::Primary);
        current.columns.push(SourceColumn {
            id: 2,
            name: "label".to_owned(),
            mysql_data_type: "varchar".to_owned(),
            mysql_column_type: "varchar(64)".to_owned(),
            pintail_type: DataType::Utf8,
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
        });

        let store = TableStore::open(
            &table_directory,
            current
                .table_schema_with_version(2)
                .expect("current table schema"),
            StoreOptions::default(),
        )
        .expect("table store");
        drop(store);

        let mut metadata = MetaStore::open(&metadata_path).expect("metadata");
        metadata
            .upsert_database("source", "app", b"unused", "2026-08-08T00:00:00Z")
            .expect("database");
        metadata
            .upsert_snapshot_table("source", "events", Some("[\"id\"]"), Some("[\"id\"]"))
            .expect("table");
        metadata
            .record_schema_history(
                "source",
                "events",
                2,
                Some("ALTER TABLE events ADD COLUMN label VARCHAR(64)"),
                &serde_json::to_string(&current.columns).expect("columns JSON"),
                "2026-08-08T00:00:01Z",
            )
            .expect("schema history");
        drop(metadata);

        let stale_probe = source_table(KeyMode::Primary);
        let reopened = CdcTarget::open_tracked(
            &metadata_path,
            "source",
            stale_probe,
            &table_directory,
            StoreOptions::default(),
        )
        .expect("tracked reopen");
        let label = &reopened.source().columns[1];
        assert_eq!(label.character_set.as_deref(), Some("utf8mb4"));
        assert_eq!(label.collation.as_deref(), Some("utf8mb4_0900_ai_ci"));
        assert_eq!(
            reopened.store().schema().columns()[1].collation(),
            Some("utf8mb4_0900_ai_ci")
        );
    }

    /// An unaltered table's shape must not follow the stored probe once its
    /// store exists: a re-probe records the source's current columns, and an
    /// ALTER still waiting in the binlog then redefined version 1 under a
    /// store holding the old ones, which refused to open with a fingerprint
    /// mismatch - every cycle, until someone resynced the table.
    #[test]
    fn a_reprobe_ahead_of_the_stream_does_not_redefine_the_first_generation() {
        let workspace = tempfile::tempdir().expect("CDC workspace");
        let metadata_path = workspace.path().join("pintail-meta.db");
        let table_directory = workspace.path().join("events");
        let metadata = MetaStore::open(&metadata_path).expect("metadata");
        metadata
            .upsert_database("source", "app", b"unused", "2026-09-24T00:00:00Z")
            .expect("database");
        metadata
            .upsert_snapshot_table("source", "events", Some("[\"id\"]"), Some("[\"id\"]"))
            .expect("table");
        drop(metadata);

        let copied = source_table(KeyMode::Primary);
        let first = CdcTarget::open_tracked(
            &metadata_path,
            "source",
            copied.clone(),
            &table_directory,
            StoreOptions::default(),
        )
        .expect("first open");
        let mut store = first.into_store();
        store
            .ingest(vec![StoredRow::new(
                PrimaryKey::new(vec![KeyPart::Int64(1)]).expect("key"),
                vec![Value::Int64(1)],
                1,
                false,
            )])
            .expect("ingest");
        store.flush().expect("flush");
        drop(store);

        // The source gained a column; the probe saw it before the stream did.
        let mut reprobed = copied.clone();
        let mut added = reprobed.columns[0].clone();
        added.id = reprobed
            .columns
            .iter()
            .map(|column| column.id)
            .max()
            .unwrap_or(0)
            + 1;
        added.name = "added".to_owned();
        added.nullable = true;
        reprobed.columns.push(added);
        let reopened = CdcTarget::open_tracked(
            &metadata_path,
            "source",
            reprobed,
            &table_directory,
            StoreOptions::default(),
        )
        .expect("the store opens at the shape it was written with");
        assert_eq!(reopened.source().columns.len(), copied.columns.len());
        let history = MetaStore::open(&metadata_path)
            .expect("metadata")
            .schema_history("source", "events")
            .expect("history");
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].version, 1);
    }

    /// Three columns `id, a, b` with stable IDs 1, 2 and 3.
    fn three_columns() -> SourceTable {
        let mut table = source_table(KeyMode::Primary);
        for (id, name) in [(2, "a"), (3, "b")] {
            let mut column = table.columns[0].clone();
            column.id = id;
            column.name = name.to_owned();
            column.nullable = true;
            table.columns.push(column);
        }
        table
    }

    #[test]
    fn renames_in_one_statement_happen_at_once() {
        let table = three_columns();
        let swapped = super::with_renamed_columns(
            &table,
            &[
                ("a".to_owned(), "b".to_owned()),
                ("b".to_owned(), "a".to_owned()),
            ],
        );
        let names = swapped
            .columns
            .iter()
            .map(|column| (column.id, column.name.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(names, vec![(1, "id"), (2, "b"), (3, "a")]);
        // The key follows a rename of its column.
        let rekeyed =
            super::with_renamed_columns(&table, &[("id".to_owned(), "order_id".to_owned())]);
        assert_eq!(rekeyed.key.columns, vec!["order_id".to_owned()]);
        assert!(
            super::renamed_key_column(&table, &[("id".to_owned(), "order_id".to_owned())])
                .is_some()
        );
        assert!(super::renamed_key_column(&table, &[("a".to_owned(), "x".to_owned())]).is_none());
    }

    fn source_table(mode: KeyMode) -> SourceTable {
        SourceTable {
            name: "events".to_owned(),
            engine: Some("InnoDB".to_owned()),
            estimated_rows: Some(2),
            rows_are_exact: false,
            columns: vec![SourceColumn {
                id: 1,
                name: "id".to_owned(),
                mysql_data_type: "bigint".to_owned(),
                mysql_column_type: "bigint".to_owned(),
                pintail_type: DataType::Int64,
                nullable: false,
                character_set: None,
                collation: None,
                generated_stored: false,
                generation_expression: String::new(),
                generation_captured: true,
                extra: String::new(),
                auto_increment: false,
                default_value: None,
                default_generated: false,
                absent_fill: None,
                ordinal: 0,
            }],
            key: SourceKey {
                mode,
                index_name: (mode != KeyMode::AppendRowId).then(|| "PRIMARY".to_owned()),
                columns: if mode == KeyMode::AppendRowId {
                    Vec::new()
                } else {
                    vec!["id".to_owned()]
                },
            },
            unique_keys: Vec::new(),
            requires_reconciliation: false,
            foreign_keys: Vec::new(),
            secondary_indexes: Vec::new(),
            warnings: Vec::new(),
            source_column_count: 0,
        }
    }

    /// A table tracked exactly as the source declares it: `id`, then `note`.
    #[test]
    fn oversized_transactions_spill_and_round_trip() {
        let mut pending = PendingTransaction::default();
        let row = StoredRow::new(
            PrimaryKey::new(vec![KeyPart::UInt64(7)]).expect("key"),
            vec![Value::Utf8("large payload".repeat(32))],
            9,
            false,
        );
        push_mutations(
            &mut pending,
            PendingMutation {
                target_index: 2,
                row: row.clone(),
            },
            None,
            1,
            0xFFFF,
        )
        .expect("spill mutation");

        assert!(pending.spill.is_some());
        assert!(pending.mutations.is_empty());
        let mut mutations = Vec::new();
        pending
            .for_each_mutation(|mutation| {
                mutations.push(mutation);
                Ok(())
            })
            .expect("read spill");
        assert_eq!(mutations.len(), 1);
        assert_eq!(mutations[0].target_index, 2);
        assert_eq!(mutations[0].row, row);
    }

    /// `count` tables of one key column, each in a directory of its own.
    fn small_targets(directory: &std::path::Path, count: usize) -> Vec<CdcTarget> {
        small_targets_with(directory, count, StoreOptions::default())
    }

    fn small_targets_with(
        directory: &std::path::Path,
        count: usize,
        options: StoreOptions,
    ) -> Vec<CdcTarget> {
        (0..count)
            .map(|index| {
                let mut source = source_table(KeyMode::Primary);
                source.name = format!("table_{index:03}");
                let store = TableStore::open(
                    directory.join(&source.name),
                    source.table_schema().expect("schema"),
                    options,
                )
                .expect("store");
                CdcTarget::new(source, store).expect("target")
            })
            .collect()
    }

    fn numbered(ids: std::ops::Range<i64>, version: u64) -> Vec<StoredRow> {
        ids.map(|id| {
            StoredRow::new(
                PrimaryKey::new(vec![KeyPart::Int64(id)]).expect("key"),
                vec![Value::Int64(id)],
                version,
                false,
            )
        })
        .collect()
    }

    /// A table only appended to, beside many whose rows change: each of
    /// those has overlapping segments, and so a merge to run, after every
    /// cycle. The files of the first must stay few all the same.
    #[test]
    fn a_table_only_appended_to_is_not_starved_of_merges_by_tables_that_change() {
        let directory = tempfile::tempdir().expect("directory");
        let mut most = 0;
        let mut counts = Vec::new();
        for cycle in 0..160_i64 {
            // A cycle opens every table and closes it, which publishes the
            // merges the cycle started.
            let mut targets = small_targets(directory.path(), 25);
            let version = u64::try_from(cycle).expect("version") + 1;
            for (index, target) in targets.iter_mut().enumerate() {
                let ids = if index == 24 {
                    cycle * 10..cycle * 10 + 10
                } else {
                    0..10
                };
                target
                    .store
                    .ingest_cdc(numbered(ids, version))
                    .expect("ingest");
            }
            super::maintain_targets(&mut targets, None, true, &std::collections::BTreeSet::new());
            super::settle_memtables(&mut targets, 0).expect("flush");
            most = most.max(targets[24].store.segment_count());
            if cycle % 20 == 19 {
                counts.push(targets[24].store.segment_count());
            }
            if cycle == 159 {
                assert_eq!(
                    targets[24].store.snapshot().scan().expect("scan").len(),
                    1_600
                );
            }
        }
        assert!(
            most <= 40,
            "{most} files at most; every 20 cycles {counts:?}"
        );
    }

    /// However many tables wait for their turn, the one with the most files
    /// has a merge started at the end of every stream.
    #[test]
    fn the_table_with_the_most_files_does_not_wait_for_its_turn() {
        let directory = tempfile::tempdir().expect("directory");
        let mut targets = small_targets(directory.path(), 20);
        for (index, target) in targets.iter_mut().enumerate() {
            let flushes = if index == 19 { 80 } else { 2 };
            for flush in 0..flushes {
                let first = if index == 19 { flush * 10 } else { 0 };
                let version = u64::try_from(flush).expect("version") + 1;
                target
                    .store
                    .ingest_cdc(numbered(first..first + 10, version))
                    .expect("ingest");
                target.store.flush().expect("flush");
            }
        }
        super::maintain_targets(&mut targets, None, true, &std::collections::BTreeSet::new());
        drop(targets);
        let targets = small_targets(directory.path(), 20);
        let counts = targets
            .iter()
            .map(|target| target.store.segment_count())
            .collect::<Vec<_>>();
        assert_eq!(counts[19], 1, "{counts:?}");
        assert_eq!(
            counts.iter().filter(|count| **count == 2).count(),
            17,
            "two others had theirs: {counts:?}"
        );
    }

    /// A large table keeps many full segments and has a merge to run after
    /// every change. It must not take the start kept for a backlog of small
    /// files from a table with fewer segments.
    #[test]
    fn a_large_table_of_full_segments_does_not_take_the_place_of_a_backlog() {
        let directory = tempfile::tempdir().expect("directory");
        let options = StoreOptions {
            // A merge fills an output segment with 100 rows.
            max_compaction_rows: 100,
            ..StoreOptions::default()
        };
        let mut targets = small_targets_with(directory.path(), 12, options);
        for (index, target) in targets.iter_mut().enumerate() {
            let (flushes, rows) = match index {
                10 => (150, 100),
                11 => (80, 1),
                _ => (2, 1),
            };
            for flush in 0..flushes {
                let first = if index >= 10 { flush * rows } else { 0 };
                let version = u64::try_from(flush).expect("version") + 1;
                target
                    .store
                    .ingest_cdc(numbered(first..first + rows, version))
                    .expect("ingest");
                target.store.flush().expect("flush");
            }
        }
        // Changes over the first rows of the large table.
        targets[10]
            .store
            .ingest_cdc(numbered(0..50, 1_000))
            .expect("ingest");
        targets[10].store.flush().expect("flush");
        assert_eq!(targets[10].store.pile_files().expect("backlog"), 0);
        super::maintain_targets(&mut targets, None, true, &std::collections::BTreeSet::new());
        drop(targets);
        let targets = small_targets_with(directory.path(), 12, options);
        assert_eq!(
            targets[11].store.segment_count(),
            1,
            "the backlog is merged"
        );
        assert_eq!(targets[10].store.segment_count(), 151, "the other waits");
    }

    /// Every flush of a table with random keys overlaps its large segments.
    /// Its small files are a backlog as well: with a turn only every so many
    /// cycles, more of them arrive than one merge takes.
    #[test]
    fn small_files_over_large_segments_are_a_backlog_too() {
        let directory = tempfile::tempdir().expect("directory");
        let options = StoreOptions {
            max_compaction_rows: 1_000,
            ..StoreOptions::default()
        };
        let mut targets = small_targets_with(directory.path(), 12, options);
        for (index, target) in targets.iter_mut().enumerate() {
            let mut write = |rows: Vec<StoredRow>| {
                target.store.ingest_cdc(rows).expect("ingest");
                target.store.flush().expect("flush");
            };
            if index == 11 {
                for part in 0..4 {
                    write(numbered(part * 1_000..part * 1_000 + 1_000, 1));
                }
                for change in 0..80 {
                    write(
                        [5, 1_500, 3_900]
                            .map(|id| numbered(id..id + 1, change + 2))
                            .concat(),
                    );
                }
            } else {
                write(numbered(0..10, 1));
                write(numbered(0..10, 2));
            }
        }
        assert!(targets[11].store.pile_files().expect("files") > 50);
        super::maintain_targets(&mut targets, None, true, &std::collections::BTreeSet::new());
        drop(targets);
        let targets = small_targets_with(directory.path(), 12, options);
        let left = targets[11].store.segment_count();
        assert!(left <= 25, "{left} of 84 segments left");
    }

    /// A table whose merges take few files away, because it is very wide, gets
    /// the start kept for a pile as often as its pile needs it, beside fifty
    /// narrow ones that always have one too, and beside one of tens of
    /// thousands, which is gone before long all the same.
    #[test]
    fn every_pile_comes_round() {
        let tables = (0..52)
            .map(|index| std::path::PathBuf::from(format!("table {index}")))
            .collect::<Vec<_>>();
        let mut waiting = super::WaitingPiles::default();
        let mut files = vec![70; 52];
        files[51] = 50_000;
        let mut largest = Vec::new();
        for cycle in 0..4_000 {
            let mut piles = files
                .iter()
                .enumerate()
                .map(|(index, files)| (if *files > 64 { *files } else { 0 }, index))
                .collect::<Vec<_>>();
            waiting.rank(&mut piles, |index| &tables[index]);
            if let Some((_, first)) = piles.first().copied() {
                let taken = if first == 50 {
                    39
                } else {
                    files[first].min(2_048) - 1
                };
                files[first] -= taken;
                waiting.served(&tables[first]);
            }
            // One flush a cycle for the wide table, one in two for ten others.
            files[50] += usize::from(cycle % 2 == 0);
            files[cycle % 100 % 50] += usize::from(cycle % 2 == 1);
            if cycle % 1_000 == 999 {
                largest.push((files[50], files[51]));
            }
        }
        assert!(largest.iter().all(|(wide, _)| *wide <= 200), "{largest:?}");
        assert!(largest[0].1 <= 64, "{largest:?}");
        // Without a pile a table does not wait.
        waiting.rank(&mut vec![(0, 50)], |index| &tables[index]);
        assert!(!waiting.since.contains_key(&tables[50]));
    }

    /// Where more piles grow than starts are kept, the larger ones get more of
    /// them, and a small one beside them is still not left out.
    #[test]
    fn a_small_pile_beside_large_ones_comes_round_and_not_first() {
        let tables = (0..5)
            .map(|index| std::path::PathBuf::from(format!("table {index}")))
            .collect::<Vec<_>>();
        let mut waiting = super::WaitingPiles::default();
        let mut served = [0; 5];
        for _ in 0..100 {
            // Every pile is back by the next cycle.
            let mut piles = vec![(500, 0), (500, 1), (500, 2), (500, 3), (70, 4)];
            waiting.rank(&mut piles, |index| &tables[index]);
            served[piles[0].1] += 1;
            waiting.served(&tables[piles[0].1]);
        }
        assert!((1..=10).contains(&served[4]), "{served:?}");
        assert!(served[..4].iter().all(|starts| *starts > 20), "{served:?}");
    }

    /// The start kept for a pile is not the table's turn: the next stream
    /// folds its changes, though two tables that had no merge yet wait too.
    #[test]
    fn a_merge_of_a_pile_does_not_use_up_the_turn() {
        let directory = tempfile::tempdir().expect("directory");
        let options = StoreOptions {
            // Ten rows fill a segment, so that only the changes are small.
            max_compaction_rows: 10,
            ..StoreOptions::default()
        };
        let mut targets = small_targets_with(directory.path(), 5, options);
        for (index, target) in targets.iter_mut().enumerate() {
            let changes = if index == 2 { 80 } else { 1 };
            for version in 1..=changes + 1 {
                let rows = if version == 1 { 10 } else { 1 };
                target
                    .store
                    .ingest_cdc(numbered(0..rows, version))
                    .expect("ingest");
                target.store.flush().expect("flush");
            }
        }
        // Tables 0 and 1 are first in turn, and 2 has the pile.
        let none = std::collections::BTreeSet::new();
        super::maintain_targets(&mut targets, None, true, &none);
        let turns = |targets: &[CdcTarget]| {
            let turns = super::merge_turns().lock().expect("turns");
            targets
                .iter()
                .map(|target| turns.contains_key(target.store.directory()))
                .collect::<Vec<_>>()
        };
        assert_eq!(turns(&targets), [true, true, false, false, false]);
        assert_eq!(targets[2].store.pile_files().expect("files"), 0, "it runs");
        drop(targets);
        let mut targets = small_targets_with(directory.path(), 5, options);
        let counts = targets.iter().map(|target| target.store.segment_count());
        assert_eq!(counts.collect::<Vec<_>>(), [1, 1, 2, 2, 2]);
        super::maintain_targets(&mut targets, None, true, &none);
        assert_eq!(turns(&targets), [true, true, true, true, false]);
    }

    /// A backlog whose merge cannot start leaves the place to the next one.
    #[test]
    fn a_backlog_that_cannot_start_does_not_keep_the_place() {
        let directory = tempfile::tempdir().expect("directory");
        let full = tempfile::tempdir().expect("directory");
        let no_room = StoreOptions {
            compaction_disk_reserve_bytes: u64::MAX,
            ..StoreOptions::default()
        };
        let mut targets = small_targets(directory.path(), 10);
        targets.extend(small_targets_with(full.path(), 1, no_room));
        for (index, target) in targets.iter_mut().enumerate() {
            let flushes = [2, 80, 120][index.saturating_sub(8)];
            for flush in 0..flushes {
                let first = if flushes > 2 { flush } else { 0 };
                let version = u64::try_from(flush).expect("version") + 1;
                target
                    .store
                    .ingest_cdc(numbered(first..first + 1, version))
                    .expect("ingest");
                target.store.flush().expect("flush");
            }
        }
        let mut backlog = |index: usize| targets[index].store.pile_files().expect("files");
        assert!(backlog(10) > backlog(9));
        super::maintain_targets(&mut targets, None, true, &std::collections::BTreeSet::new());
        drop(targets);
        let targets = small_targets(directory.path(), 10);
        assert_eq!(targets[9].store.segment_count(), 1);
    }

    /// A busy table: the merge a stream started on it for its pile is done, and
    /// a flush has started the next one. That one does not hold the place of
    /// the first, so the pile of another table is merged beside it.
    #[test]
    fn a_merge_a_flush_started_does_not_keep_the_place_of_an_earlier_one() {
        let directory = tempfile::tempdir().expect("directory");
        let mut targets = small_targets(directory.path(), 4);
        let write = |target: &mut CdcTarget, ids: std::ops::Range<i64>, version| {
            target
                .store
                .ingest_cdc(numbered(ids, version))
                .expect("ingest");
            target.store.flush().expect("flush");
        };
        for part in 0..80 {
            write(&mut targets[0], part * 10..part * 10 + 10, 1);
        }
        let none = std::collections::BTreeSet::new();
        // As its pile: with two turns taken by others there is no other way.
        for table in [1, 2] {
            write(&mut targets[table], 0..10, 1);
            write(&mut targets[table], 0..10, 2);
        }
        super::maintain_targets(&mut targets[1..], None, true, &none);
        assert!(super::start_merge(&mut targets[0], TableStore::merge_pile));
        super::note_started(&mut targets[0], super::MergeFor::Pile);
        for target in &mut targets[..3] {
            while target.store.still_merging() {
                std::thread::yield_now();
            }
        }

        // Long enough to run until this test has looked at it.
        write(&mut targets[0], 0..300_000, 5);
        write(&mut targets[0], 0..300_000, 6);
        targets[0].store.maintain().expect("maintain");
        for table in [1, 2] {
            write(&mut targets[table], 0..10, 3);
        }
        for part in 0..80 {
            write(&mut targets[3], part * 10..part * 10 + 10, 1);
        }
        // Both turns go to the tables before the last, whose pile is left.
        super::merge_turns()
            .lock()
            .expect("turns")
            .insert(targets[3].store.directory().to_path_buf(), u64::MAX / 2);
        assert_eq!(super::merges_still_running(&mut targets), [None; 4]);
        super::maintain_targets(&mut targets, None, true, &none);
        assert_eq!(targets[3].store.pile_files().expect("files"), 0);
    }

    const LONG_MERGE_DIRECTORY: &str = "PINTAIL_TEST_LONG_MERGE_DIRECTORY";

    /// The cycles of a stream go on beside a merge that takes longer than
    /// they do, as those of the server, which keeps the locks of its tables.
    /// That is for the whole process, so this is one of its own.
    #[test]
    #[ignore = "child process that keeps its writer locks"]
    fn cycles_beside_a_long_merge() {
        let Some(directory) = std::env::var_os(LONG_MERGE_DIRECTORY) else {
            return;
        };
        let directory = std::path::PathBuf::from(directory);
        pintail_store::retain_writer_locks();
        let none = std::collections::BTreeSet::new();
        let mut targets = small_targets(&directory, 12);
        for (index, target) in targets.iter_mut().enumerate() {
            // One merge at a time works, and the first is the long one.
            let rows = if index == 0 { 400_000 } else { 10 };
            for version in 1..=2 {
                let rows = numbered(0..rows, version);
                target.store.ingest_cdc(rows).expect("ingest");
                target.store.flush().expect("flush");
            }
        }
        super::maintain_targets(&mut targets, None, true, &none);
        drop(targets);
        let (mut most, mut beside_the_long_one, mut cycle) = (0, 0, 3);
        let mut idle = 0;
        loop {
            let mut targets = small_targets(&directory, 12);
            let long = targets[0].store.still_merging();
            beside_the_long_one += usize::from(long);
            if long {
                let rows = numbered(0..10, cycle);
                targets[11].store.ingest_cdc(rows).expect("ingest");
                cycle += 1;
            }
            super::maintain_targets(&mut targets, None, true, &none);
            let running = targets
                .iter_mut()
                .map(|target| usize::from(target.store.still_merging()))
                .sum::<usize>();
            most = most.max(running);
            // The merges of this cycle can be done already, with tables left whose
            // turn is in a later one. None waits for more than a few.
            let waits = targets
                .iter()
                .any(|target| target.store.segment_count() > 1);
            idle = if running == 0 { idle + 1 } else { 0 };
            if running == 0 && (!waits || idle > 20) {
                let merged = targets[0].store.snapshot().scan().expect("scan");
                assert!(merged == numbered(0..400_000, 2), "{} rows", merged.len());
                for (index, target) in targets.iter().enumerate().skip(1) {
                    assert_eq!(target.store.segment_count(), 1, "table {index}");
                }
                let last = targets[11].store.snapshot().scan().expect("scan");
                assert_eq!(last, numbered(0..10, cycle - 1));
                break;
            }
            drop(targets);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        println!("{most} merges at most, {beside_the_long_one} cycles beside the long one");
        assert!(beside_the_long_one >= 3, "{beside_the_long_one} cycles");
        assert!(most <= super::MERGES_IN_TURN + 1, "{most} merges at once");
    }

    #[test]
    fn a_long_merge_holds_up_no_cycle_and_collects_no_others() {
        let directory = tempfile::tempdir().expect("directory");
        let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                "tests::cycles_beside_a_long_merge",
                "--ignored",
                "--nocapture",
            ])
            .env("PINTAIL_MERGE_THREADS", "1")
            .env(LONG_MERGE_DIRECTORY, directory.path())
            .output()
            .expect("child");
        let told = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && told.contains("cycles beside the long one"),
            "{told}{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// A table that writes one row over and over holds next to nothing in
    /// memory, so nothing flushed it and its log only grew.
    #[test]
    fn settling_flushes_a_table_whose_log_outgrew_its_rows() {
        let directory = tempfile::tempdir().expect("directory");
        let mut targets = small_targets(directory.path(), 2);
        let keep = 20_000;
        for version in 1..=1_000 {
            targets[0]
                .store
                .ingest_cdc(numbered(0..1, version))
                .expect("ingest");
        }
        targets[1]
            .store
            .ingest_cdc(numbered(0..5, 1))
            .expect("ingest");
        assert!(targets[0].store.log_bytes().expect("log") > 20_000);
        assert_eq!(
            super::settle_memtables(&mut targets, keep).expect("flush"),
            1
        );
        assert!(targets[0].store.log_bytes().expect("log") < 100);
        assert_eq!(
            targets[0].store.snapshot().scan().expect("scan"),
            numbered(0..1, 1_000)
        );
        assert!(targets[1].store.unflushed_bytes() > 0, "the other is left");
    }
}
