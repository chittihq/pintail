//! Polling and primary-key reconciliation for Pintail.

// Engine code reports through its result, its counters or the log; a line
// printed to the terminal is a leftover from debugging. The few traces an
// operator asks for by environment variable carry their own allowance.
#![cfg_attr(
    not(test),
    deny(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)
)]
mod cascade;
mod checksum;
mod cursor;
mod decoder;

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::Path,
};

use chrono::Utc;
use mysql_async::{Conn, Params, Pool, Row, TxOpts, Value as MysqlValue, prelude::Queryable};
use pintail_meta::{
    CascadeKeyRecord, CopyMark, MetaStore, PollChunkStateRecord, PollChunkStateUpdate,
    PollStateRecord, PollStateUpdate, SOURCE_LACKS_TABLE,
};
use pintail_probe::{ProbeReport, SourceColumn, SourceFlavor, SourceTable};
use pintail_snapshot::{Seek, SnapshotError, Walk};
use pintail_store::{StoreError, TableStore};
use pintail_types::{
    KeyMode, PrimaryKey, SchemaError, StoredRow, Value, in_any_case, same_in_any_case,
};
use thiserror::Error;

pub use crate::cascade::{
    CascadePlan, CascadeQueues, CascadeTable, apply_cascade_plan, flagged_children,
    plan_cascade_pass, read_cascade_queues, settle_cascades,
};
use crate::{
    cascade::compares_below,
    checksum::{SourceChunk, replica_checksum, source_chunks},
    cursor::{CursorValue, ProbeToken, SESSION},
    decoder::{
        decode_key, decode_row, key_part, key_projection, physical_key, quote_identifier,
        source_projection,
    },
};

/// One probed table and its existing snapshot store.
pub struct PollTarget {
    source: SourceTable,
    store: TableStore,
}

impl PollTarget {
    /// Validates and constructs a polling target.
    ///
    /// # Errors
    ///
    /// Returns an error when the store schema differs from the source.
    pub fn new(source: SourceTable, store: TableStore) -> Result<Self, PollError> {
        // Compare at the store's catalog generation: live DDL (ALTER,
        // TRUNCATE) advances the durable schema version, and a version-1
        // rebuild would reject every store that ever evolved even though
        // the column layout still matches.
        if store.schema() != &source.table_schema_with_version(store.schema().version())? {
            return Err(PollError::InvalidConfiguration(format!(
                "store schema for {} does not match the probed source schema",
                source.name
            )));
        }
        Ok(Self { source, store })
    }

    /// Returns the probed source table.
    #[must_use]
    pub const fn source(&self) -> &SourceTable {
        &self.source
    }

    /// Returns the live target store.
    #[must_use]
    pub const fn store(&self) -> &TableStore {
        &self.store
    }

    /// Whether the table holds rows at versions no polling cycle can write
    /// above. Row versions from a change stream use all 64 bits, a cycle's
    /// 63 (see [`next_poll_version`]). Such a table can only be polled once
    /// it is copied again, which starts its versions over.
    #[must_use]
    pub fn is_beyond_poll_versions(&self) -> bool {
        next_poll_version(0, &self.store).is_err()
    }

    /// Consumes the target and returns its store.
    #[must_use]
    pub fn into_store(self) -> TableStore {
        self.store
    }
}

/// Controls one polling cycle. Scheduling cadences belong to the supervisor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PollOptions {
    /// Source rows fetched per paginated query.
    pub chunk_rows: usize,
    /// Run the slower complete key reconciliation scheduled independently.
    pub reconcile: bool,
    /// Report the cycle as changed even when its cheap-probe token is stable.
    pub force: bool,
    /// Operator-selected cursor columns by case-insensitive table name.
    pub cursor_overrides: BTreeMap<String, String>,
    /// Whether the source's own defaults are UTC and utf8mb4, so that what an
    /// earlier release read in them is right. Unknown is `false`.
    pub source_defaults_agree: bool,
    /// Operator-selected soft-delete columns by case-insensitive table name.
    pub soft_delete_columns: BTreeMap<String, String>,
    /// Tables explicitly scheduled for reconciliation even in CDC mode.
    pub reconcile_tables: BTreeSet<String>,
}

impl Default for PollOptions {
    fn default() -> Self {
        Self {
            chunk_rows: 10_000,
            reconcile: false,
            force: false,
            cursor_overrides: BTreeMap::new(),
            source_defaults_agree: false,
            soft_delete_columns: BTreeMap::new(),
            reconcile_tables: BTreeSet::new(),
        }
    }
}

/// Polling strategy selected for one table.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PollStrategy {
    /// Inclusive boundary reread from a source cursor.
    Cursor,
    /// Complete keyed diff for a table without a safe cursor.
    KeyedChecksum,
    /// Complete comparison by value for a table without source identity.
    AppendRebuild,
}

/// Durable result for one table cycle.
#[derive(Clone, Debug, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)] // independent findings, not states
pub struct TablePollOutcome {
    /// Source table.
    pub table: String,
    /// Selected sync strategy.
    pub strategy: PollStrategy,
    /// Whether the source token or replica contents changed.
    pub changed: bool,
    /// Live rows ingested or replaced.
    pub ingested: usize,
    /// Missing or soft-deleted keys tombstoned.
    pub tombstones: usize,
    /// Source count observed by the cheap probe.
    pub source_count: u64,
    /// Durable poll version after this cycle.
    pub version: u64,
    /// Whether a full primary-key reconciliation completed.
    pub reconciled: bool,
    /// Whether every row was compared with the source, asked for or not.
    pub compared_in_full: bool,
    /// Whether the replica is known to hold what the source held. A table
    /// followed by its cursor was read only from where the last cycle
    /// stopped, and a row deleted below that, or changed without moving its
    /// cursor, stays as it was: such a table is known to be current only by a
    /// full comparison that nothing was changed behind.
    pub verified: bool,
    /// Whether rows moved to the end of a table faster than its cursor walk
    /// read them, and the rest is left to the next cycle, which goes on from
    /// where this one stopped.
    pub stopped_early: bool,
    /// Whether the full comparison this cycle went on with was begun by an
    /// earlier one. What changed meanwhile behind the place it had come to,
    /// without moving its cursor past that, it has not seen: its end makes no
    /// table known to be current.
    pub in_pieces: bool,
    /// Source aggregate chunks checked during this cycle.
    pub chunks_scanned: usize,
    /// Mismatched chunks whose full rows were fetched.
    pub chunks_redumped: usize,
    /// Stale rows tombstoned by targeted secondary-UNIQUE lookups.
    pub unique_repairs: usize,
}

impl TablePollOutcome {
    /// Adds what a later pass of the same cycle did.
    fn add(&mut self, later: &Self) {
        self.changed |= later.changed;
        self.ingested += later.ingested;
        self.tombstones += later.tombstones;
        self.unique_repairs += later.unique_repairs;
        self.source_count = later.source_count;
        self.version = later.version;
    }
}

/// Successful database polling cycle.
pub struct PollResult {
    /// Per-table outcomes in source-name order.
    pub tables: Vec<TablePollOutcome>,
    /// Tables the source answered it does not have. They were retired.
    pub gone: Vec<String>,
    /// Updated targets in source-name order.
    pub targets: Vec<PollTarget>,
}

/// One CDC-side key reconciliation outcome.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CdcReconcileOutcome {
    /// Reconciled child or operator-selected table.
    pub table: String,
    /// Source rows inserted or refreshed after an invisible cascade update.
    pub ingested: usize,
    /// Missing source keys tombstoned.
    pub tombstones: usize,
    /// Source keys observed.
    pub source_count: u64,
    /// Replica rows the pass read: the whole table for either scope, since
    /// a cascade pass streams every child row to look up its parent.
    pub rows_compared: u64,
    /// Rows the pass asked the source about. A cascade pass asks only
    /// for children whose parent the replica no longer holds; a full
    /// compare reads every source row.
    pub source_verified: u64,
    /// Wall time this table's pass took.
    pub elapsed_ms: u64,
    /// Version assigned above all currently visible CDC rows.
    pub version: u64,
    /// A cascade pass found nothing queued for the table and read nothing.
    pub skipped: bool,
    /// The table has no key to repair rows by and was marked for a recopy.
    pub resync: bool,
    /// Why this table's repair failed; the other tables were still repaired.
    pub error: Option<String>,
}

/// Successful reconciliation that preserves the CDC source checkpoint.
pub struct CdcReconcileResult {
    /// Per-table outcomes in source-name order.
    pub tables: Vec<CdcReconcileOutcome>,
    /// Updated targets in source-name order.
    pub targets: Vec<PollTarget>,
}

/// Which targets a CDC reconciliation repairs, and how.
#[derive(Clone, Copy, Debug)]
pub enum CdcReconcileScope<'a> {
    /// Every target, compared row by row against the source.
    Full,
    /// The named targets, repaired through their cascading foreign keys:
    /// the children of every parent key the stream queued as deleted or
    /// moved, and of every parent the replica no longer holds, are verified
    /// against the source. The remaining targets serve as parents. A named
    /// table whose cascading keys do not all reference a replicated
    /// parent's primary key is compared in full instead.
    Cascade(&'a [String]),
}

struct PollChunkCheckpoint {
    chunk_id: String,
    source_count: u64,
    source_checksum: String,
    replica_checksum: String,
}

struct TableSync {
    ingested: usize,
    tombstones: usize,
    reconciled: bool,
    chunks: Vec<PollChunkCheckpoint>,
    chunks_scanned: usize,
    chunks_redumped: usize,
    unique_repairs: usize,
}

/// Polling failure.
#[derive(Debug, Error)]
pub enum PollError {
    /// Invalid source, cursor, or target configuration.
    #[error("invalid polling configuration: {0}")]
    InvalidConfiguration(String),
    /// `MySQL` query or protocol failure.
    #[error("MySQL polling failed: {0}")]
    Mysql(#[from] mysql_async::Error),
    /// Source row normalization failure.
    #[error("polling source mapping failed: {0}")]
    Snapshot(#[from] SnapshotError),
    /// Table WAL or segment failure.
    #[error("polling storage failed: {0}")]
    Store(#[from] StoreError),
    /// Schema or physical-key failure.
    #[error("polling schema failed: {0}")]
    Schema(#[from] SchemaError),
    /// `SQLite` control-plane failure.
    #[error("polling metadata failed: {0}")]
    Metadata(#[from] anyhow::Error),
    /// Cursor or token JSON failure.
    #[error("polling checkpoint JSON failed: {0}")]
    Json(#[from] serde_json::Error),
    /// Source rows did not match the probed schema.
    #[error("polling decode failed: {0}")]
    Decode(String),
    /// The database is empty or missing at the source.
    #[error(
        "the source has no tables in database {0}: it is empty or missing there, so nothing here \
         was changed. Correct the connection if it leads to the wrong server; to take over the \
         empty database, reset this one"
    )]
    NoTables(String),
}

impl PollError {
    /// Whether the cycle failed because the source could not be reached.
    #[must_use]
    pub fn source_unavailable(&self) -> bool {
        match self {
            Self::Mysql(error) => pintail_probe::source_unavailable(error),
            Self::Snapshot(error) => error.source_unavailable(),
            _ => false,
        }
    }
}

/// Runs one cheap-probe, sync, and optional reconciliation cycle.
///
/// Every changed table WAL is synchronized before its cursor/version is
/// committed to `SQLite`.
///
/// A table the source no longer has is retired, and the others go on. Polling
/// reads no `DROP`, and the table's own answer is as good as one.
///
/// A cycle that compares a table in full can take minutes, and rows change
/// meanwhile behind the page it reads and in the tables before it. An
/// ordinary cycle follows it here and brings those; its answer says which
/// tables are known to be current ([`TablePollOutcome::verified`]).
///
/// # Errors
///
/// Returns the first source, mapping, storage, or metadata failure.
pub async fn run_poll_cycle(
    pool: &Pool,
    metadata_path: &Path,
    database_id: &str,
    report: &ProbeReport,
    targets: Vec<PollTarget>,
    options: PollOptions,
) -> Result<PollResult, PollError> {
    let after = PollOptions {
        reconcile: false,
        force: false,
        reconcile_tables: BTreeSet::new(),
        ..options.clone()
    };
    let mut compared = poll_every_table(
        pool,
        metadata_path,
        database_id,
        report,
        targets,
        options,
        false,
    )
    .await?;
    let owed = OnceMore::of(metadata_path, database_id, &compared)?;
    let whole = |table: &TablePollOutcome| table.compared_in_full && !table.in_pieces;
    let mut by_cursor = compared.tables.iter();
    let short = by_cursor.any(|table| table.strategy == PollStrategy::Cursor && !whole(table));
    if owed.now() && short {
        compared = compare_once_more(
            pool,
            metadata_path,
            database_id,
            report,
            compared,
            after.clone(),
        )
        .await?;
    }
    if compared.tables.iter().any(|table| table.compared_in_full) {
        compared = poll_after_comparison(pool, metadata_path, database_id, report, compared, after)
            .await?;
    }
    // Not before: a pass that failed is made up for by the next cycle.
    if owed.now() {
        owed.settle(metadata_path, database_id)?;
    }
    Ok(compared)
}

/// The tables whose comparisons took more than one cycle, since when the
/// tables with a cursor have not been compared together.
struct OnceMore {
    tables: Vec<String>,
    /// One of them, or another, is not at its end yet.
    under_way: bool,
}

impl OnceMore {
    fn of(
        metadata_path: &Path,
        database_id: &str,
        compared: &PollResult,
    ) -> Result<Self, PollError> {
        let metadata = MetaStore::open(metadata_path)?;
        let mut owed = Self {
            tables: Vec::new(),
            under_way: false,
        };
        for table in &compared.tables {
            let state = metadata.poll_state(database_id, &table.table)?;
            let Some(token) = state.as_ref().and_then(ProbeToken::of_state) else {
                continue;
            };
            owed.under_way |= token.comparing;
            if token.once_more {
                owed.tables.push(table.table.clone());
            }
        }
        Ok(owed)
    }

    /// Whether they are to be compared in this cycle.
    fn now(&self) -> bool {
        !self.tables.is_empty() && !self.under_way
    }

    fn settle(&self, metadata_path: &Path, database_id: &str) -> Result<(), PollError> {
        let mut metadata = MetaStore::open(metadata_path)?;
        for table in &self.tables {
            let Some(state) = metadata.poll_state(database_id, table)? else {
                continue;
            };
            let Some(mut token) = ProbeToken::of_state(&state) else {
                continue;
            };
            token.once_more = false;
            let update = PollStateUpdate {
                cursor_column: state.cursor_column.as_deref(),
                cursor_json: state.cursor_json.as_deref(),
                source_token_json: Some(&token.encode()?),
                source_count: state.source_count,
                version: state.version,
                reconciled: false,
            };
            metadata.commit_poll_state(database_id, table, &update, &Utc::now().to_rfc3339())?;
        }
        Ok(())
    }
}

/// The ordinary cycle that follows one with full comparisons.
async fn poll_after_comparison(
    pool: &Pool,
    metadata_path: &Path,
    database_id: &str,
    report: &ProbeReport,
    mut compared: PollResult,
    after: PollOptions,
) -> Result<PollResult, PollError> {
    // Not those that are gone, nor one whose comparison is not at its end: it
    // goes on in the next cycle, which is followed by one like this then.
    let (gone, targets) = compared
        .targets
        .into_iter()
        .partition::<Vec<_>, _>(|target| {
            compared.gone.contains(&target.source.name)
                || compared
                    .tables
                    .iter()
                    .any(|table| table.table == target.source.name && table.stopped_early)
        });
    let next = poll_every_table(
        pool,
        metadata_path,
        database_id,
        report,
        targets,
        after.clone(),
        false,
    )
    .await?;
    for table in &mut compared.tables {
        let Some(outcome) = next
            .tables
            .iter()
            .find(|outcome| outcome.table == table.table)
        else {
            table.verified = false;
            continue;
        };
        if table.strategy == PollStrategy::Cursor && table.compared_in_full {
            let still = outcome.source_count == table.source_count
                && !outcome.changed
                && (outcome.ingested, outcome.tombstones) == (0, 0);
            // Rows the source marks as deleted are counted there and not kept
            // here, so the two counts say nothing about such a table.
            table.verified = !(outcome.stopped_early || table.in_pieces)
                && if option_for_table(&after.soft_delete_columns, &table.table).is_some() {
                    still
                } else {
                    let target = next
                        .targets
                        .iter()
                        .find(|target| target.source.name == table.table);
                    target.map(live_rows).transpose()? == Some(outcome.source_count)
                };
        } else {
            // A table without a key is read by one statement, as of one moment.
            // One summed in pieces that was still changing is not.
            table.verified = outcome.verified
                && (table.strategy == PollStrategy::AppendRebuild
                    || (
                        outcome.chunks_redumped,
                        outcome.ingested,
                        outcome.tombstones,
                    ) == (0, 0, 0));
        }
        table.stopped_early = outcome.stopped_early;
        table.add(outcome);
    }
    compared.gone.extend(next.gone);
    compared.targets = next.targets;
    compared.targets.extend(gone);
    compared
        .targets
        .sort_by(|left, right| left.source.name.cmp(&right.source.name));
    Ok(compared)
}

/// Compares every table with a cursor in full, where comparisons that took
/// more than one cycle have all come to their ends.
///
/// The tables beside them were compared cycles ago, and nothing proves them
/// current before the next comparison is due: without this the database read
/// as behind for a whole interval more. It stays owed until it was done, where
/// this cycle fails. What is cut short here is left at that: each table was
/// compared once already, and two that take turns in moving would have the
/// others compared without end.
async fn compare_once_more(
    pool: &Pool,
    metadata_path: &Path,
    database_id: &str,
    report: &ProbeReport,
    mut compared: PollResult,
    options: PollOptions,
) -> Result<PollResult, PollError> {
    let by_cursor = |name: &str| {
        let mut tables = compared.tables.iter();
        tables.any(|table| table.table == name && table.strategy == PollStrategy::Cursor)
    };
    let (targets, others) = compared
        .targets
        .into_iter()
        .partition::<Vec<_>, _>(|target| by_cursor(&target.source.name));
    let options = PollOptions {
        reconcile: true,
        ..options
    };
    let once_more = poll_every_table(
        pool,
        metadata_path,
        database_id,
        report,
        targets,
        options,
        true,
    )
    .await?;
    for outcome in &once_more.tables {
        for table in &mut compared.tables {
            if table.table == outcome.table {
                table.add(outcome);
                if outcome.compared_in_full {
                    (table.reconciled, table.compared_in_full) = (true, true);
                    (table.in_pieces, table.stopped_early) = (false, false);
                }
            }
        }
    }
    compared.gone.extend(once_more.gone);
    compared.targets = once_more.targets;
    compared.targets.extend(others);
    Ok(compared)
}

/// The rows a table holds.
fn live_rows(target: &PollTarget) -> Result<u64, PollError> {
    let snapshot = target.store.snapshot();
    let Some((first, last)) = snapshot.key_bounds() else {
        return Ok(0);
    };
    let column_ids = column_ids_named(&snapshot, &target.source.name, &target.source.key.columns)?;
    let mut chunks = ProjectedChunks::open(&snapshot, &first, &last, &column_ids)?;
    let mut count = 0;
    while let Some(rows) = chunks.next()? {
        count += u64::try_from(rows.len()).unwrap_or(u64::MAX);
    }
    Ok(count)
}

/// One pass over the tables (see [`run_poll_cycle`]).
/// One pass over `targets`. A full comparison that it cuts short goes on in the
/// next cycle, unless `at_once`.
async fn poll_every_table(
    pool: &Pool,
    metadata_path: &Path,
    database_id: &str,
    report: &ProbeReport,
    mut targets: Vec<PollTarget>,
    options: PollOptions,
    at_once: bool,
) -> Result<PollResult, PollError> {
    validate_configuration(report, &targets, &options)?;
    targets.sort_by(|left, right| left.source.name.cmp(&right.source.name));
    let mut metadata = MetaStore::open(metadata_path)?;
    let mut connection = pintail_probe::connect(pool).await?;
    let mut outcomes = Vec::with_capacity(targets.len());
    let mut gone = Vec::new();
    for target in &mut targets {
        let polled = poll_table(
            &mut connection,
            &mut metadata,
            database_id,
            &report.database,
            target,
            &options,
            at_once,
        )
        .await;
        let outcome = match polled {
            Err(error) => {
                let name = &target.source.name;
                if !table_is_gone(&mut connection, &report.database, name, &error).await? {
                    return Err(error);
                }
                if !has_tables(&mut connection, &report.database).await? {
                    // Another server, more likely than one that dropped all.
                    return Err(PollError::NoTables(report.database.clone()));
                }
                let now = Utc::now().to_rfc3339();
                metadata.mark_table_orphaned(database_id, name, SOURCE_LACKS_TABLE, &now)?;
                gone.push(name.clone());
                continue;
            }
            Ok(outcome) => outcome,
        };
        // A poll cycle runs every poll interval on every table, so an
        // unconditional info line would be the loudest thing in the log while
        // saying nothing. A table that actually moved rows is worth an info
        // line; an idle one is debug. That way a quiet system stays quiet and
        // real work is still visible without switching levels.
        let moved = outcome.ingested > 0 || outcome.tombstones > 0 || outcome.unique_repairs > 0;
        let line = format!(
            "poll db={database_id} table={} strategy={:?} changed={} ingested={} tombstones={} chunks={}/{} repairs={} version={}",
            outcome.table,
            outcome.strategy,
            outcome.changed,
            outcome.ingested,
            outcome.tombstones,
            outcome.chunks_redumped,
            outcome.chunks_scanned,
            outcome.unique_repairs,
            outcome.version
        );
        if moved {
            pintail_log::log_info!("{line}");
        } else {
            pintail_log::log_debug!("{line}");
        }
        outcomes.push(outcome);
    }
    if let Some(reason) = upgrade_targets(&mut targets) {
        pintail_log::log_debug!("poll db={database_id} segment upgrade deferred: {reason}");
    }
    Ok(PollResult {
        tables: outcomes,
        gone,
        targets,
    })
}

/// Whether `error` came of a table the source does not have, by the error and
/// by the source's own list of tables.
async fn table_is_gone(
    connection: &mut Conn,
    database: &str,
    table: &str,
    error: &PollError,
) -> Result<bool, PollError> {
    // 1146: the table does not exist.
    if !matches!(error, PollError::Mysql(mysql_async::Error::Server(error)) if error.code == 1146) {
        return Ok(false);
    }
    let listed: Option<u64> = connection
        .exec_first(
            "SELECT COUNT(*) FROM information_schema.TABLES \
             WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?",
            (database, table),
        )
        .await?;
    Ok(listed == Some(0))
}

/// Whether the source has any table in `database`.
async fn has_tables(connection: &mut Conn, database: &str) -> Result<bool, PollError> {
    let tables: Option<u64> = connection
        .exec_first(
            "SELECT COUNT(*) FROM information_schema.TABLES \
             WHERE TABLE_SCHEMA = ? AND TABLE_TYPE = 'BASE TABLE'",
            (database,),
        )
        .await?;
    Ok(tables != Some(0))
}

/// Segment upgrades one finished polling cycle may start: each rewrites a
/// bounded group of one table's segments, and the cycle's tables wait for
/// it when they close.
const UPGRADES_STARTED_PER_CYCLE: usize = 1;

/// Moves the segment-upgrade sweep forward at the end of a polling cycle,
/// as a replication stream does at the end of its own. A cycle that read
/// every table has caught up with its source by construction; the sweep
/// still waits while it is off or a table copy runs in the process, and a
/// table with a merge to run is left to the merge. Tables take turns, so
/// one with many old segments does not hold the others back. Returns why
/// no upgrade was looked for, or `None`.
fn upgrade_targets(targets: &mut [PollTarget]) -> Option<&'static str> {
    static ROTATION: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    if targets.is_empty() {
        return Some("no tables");
    }
    if let Some(reason) = pintail_store::segment_upgrade_deferral(
        pintail_store::segment_upgrade_enabled(),
        pintail_store::copies_in_flight(),
        true,
        0,
    ) {
        return Some(reason);
    }
    let first = ROTATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % targets.len();
    let (tail, head) = targets.split_at_mut(first);
    TableStore::start_segment_upgrades(
        head.iter_mut().chain(tail).map(|target| &mut target.store),
        UPGRADES_STARTED_PER_CYCLE,
        |store, error| {
            pintail_log::log_debug!(
                "poll segment upgrade of {} deferred: {error}",
                store.directory().display()
            );
        },
    );
    None
}

/// Runs a full-row reconciliation for CDC tables whose source-side cascades
/// are absent from row binlogs.
///
/// Table WALs are synchronized before reconcile metadata. The database's CDC
/// mode and binlog checkpoint are left unchanged.
///
/// A `Cascade` scope plans and applies one cascade pass in place, sweeping
/// every named table (see [`plan_cascade_pass`]); a table's failure is
/// reported in its outcome and does not stop the others.
///
/// # Errors
///
/// Returns the first source, storage, schema, or metadata failure of a
/// `Full` scope, and for a `Cascade` scope only a failure to reach the
/// source or the metadata store.
pub async fn run_cdc_reconciliation(
    pool: &Pool,
    metadata_path: &Path,
    database_id: &str,
    report: &ProbeReport,
    mut targets: Vec<PollTarget>,
    scope: CdcReconcileScope<'_>,
    chunk_rows: usize,
) -> Result<CdcReconcileResult, PollError> {
    if chunk_rows == 0 {
        return Err(PollError::InvalidConfiguration(
            "reconciliation chunk size must be non-zero".to_owned(),
        ));
    }
    if let CdcReconcileScope::Cascade(names) = scope {
        let queues = read_cascade_queues(metadata_path, database_id, names)?;
        let tables = targets
            .iter()
            .map(|target| CascadeTable {
                source: target.source.clone(),
                snapshot: target.store.snapshot(),
            })
            .collect::<Vec<_>>();
        let sweep = names.iter().cloned().collect::<BTreeSet<_>>();
        let plan = plan_cascade_pass(&tables, &queues, names, &sweep);
        drop(tables);
        return apply_cascade_plan(
            pool,
            metadata_path,
            database_id,
            report,
            targets,
            plan,
            chunk_rows,
        )
        .await;
    }
    targets.sort_by(|left, right| left.source.name.cmp(&right.source.name));
    let mut metadata = MetaStore::open(metadata_path)?;
    let mut connection = pintail_probe::connect(pool).await?;
    let selected = targets
        .iter()
        .map(|target| target.source.name.clone())
        .collect::<Vec<_>>();
    let mut outcomes = Vec::with_capacity(selected.len());
    for name in selected {
        let index = targets
            .iter()
            .position(|target| same_in_any_case(&target.source.name, &name))
            .ok_or_else(|| {
                PollError::InvalidConfiguration(format!(
                    "reconciliation target {name} is not among the opened targets"
                ))
            })?;
        if targets[index].source.key.mode == KeyMode::AppendRowId {
            return Err(PollError::InvalidConfiguration(format!(
                "{name} has no source key for CDC reconciliation"
            )));
        }
        if !report
            .tables
            .iter()
            .any(|source| report.names().same(&source.name, &name))
        {
            return Err(PollError::InvalidConfiguration(format!(
                "target {name} is absent from the probe report"
            )));
        }
        let target = &mut targets[index];
        let started = std::time::Instant::now();
        // What this repairs the tables below it still have to follow, as after
        // a cascade's own pass, which finds nothing to tell them any more.
        let below = compares_below(report, &name);
        let mut outcome = reconcile_cdc_target(
            &mut connection,
            &mut metadata,
            database_id,
            report,
            target,
            chunk_rows,
            &below,
        )
        .await?;
        outcome.elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        outcomes.push(outcome);
    }
    Ok(CdcReconcileResult {
        tables: outcomes,
        targets,
    })
}

/// Keys a membership query verifies at once: five thousand keys keep the
/// placeholder count under the prepared-statement limit for keys of up to
/// a dozen columns while amortizing the round trip, which dominated a pass
/// over two million candidates at a thousand keys a query.
const MEMBERSHIP_BATCH: usize = 5_000;

/// The `WHERE` clause and parameters selecting exactly `keys` from a source
/// table, as a single-column `IN` list or a row-constructor `IN` list.
fn key_membership_condition(table: &SourceTable, keys: &[PrimaryKey]) -> (String, Vec<MysqlValue>) {
    column_membership_condition(&table.key.columns, keys)
}

/// The `WHERE` clause and parameters selecting the rows whose `columns`
/// hold one of `keys`, each key's parts in `columns` order.
fn column_membership_condition(
    columns: &[String],
    keys: &[PrimaryKey],
) -> (String, Vec<MysqlValue>) {
    let columns = columns
        .iter()
        .map(|column| quote_identifier(column))
        .collect::<Vec<_>>();
    let row = if columns.len() == 1 {
        "?".to_owned()
    } else {
        format!("({})", vec!["?"; columns.len()].join(","))
    };
    let list = vec![row.as_str(); keys.len()].join(",");
    let lhs = if columns.len() == 1 {
        columns[0].clone()
    } else {
        format!("({})", columns.join(","))
    };
    (
        format!(" WHERE {lhs} IN ({list})"),
        keys.iter()
            .flat_map(|key| key.parts().iter().map(key_part_mysql_value))
            .collect(),
    )
}

/// Store column ids for `names`, in that order, resolved case-insensitively
/// against the replica schema.
fn column_ids_named(
    snapshot: &pintail_store::TableSnapshot,
    table: &str,
    names: &[String],
) -> Result<Vec<u32>, PollError> {
    names
        .iter()
        .map(|name| {
            snapshot
                .schema()
                .columns()
                .iter()
                .find(|column| column.name().eq_ignore_ascii_case(name))
                .map(pintail_types::Column::id)
                .ok_or_else(|| {
                    PollError::Decode(format!("{table} column {name} is absent from its replica"))
                })
        })
        .collect()
}

/// Every column of the replica, by its store id.
fn column_ids_of(snapshot: &pintail_store::TableSnapshot) -> Vec<u32> {
    let columns = snapshot.schema().columns().iter();
    columns.map(pintail_types::Column::id).collect()
}

/// A key from the values at `positions`, or `None` when any is NULL.
fn key_at(values: &[Value], positions: &[usize]) -> Option<PrimaryKey> {
    let parts = positions
        .iter()
        .map(|&position| key_part(&values[position]))
        .collect::<Option<Vec<_>>>()?;
    PrimaryKey::new(parts).ok()
}

/// The values a tombstone carries: the key's own parts in the key columns,
/// NULL where the column allows it, and the type's zero elsewhere. A
/// tombstone's values are never read back - the row is gone - but the
/// store validates arity and nullability, and reading the replica's real
/// values for every candidate decoded the whole table a second time.
fn tombstone_values(
    schema: &pintail_types::TableSchema,
    source: &SourceTable,
    key: &PrimaryKey,
) -> Vec<Value> {
    schema
        .columns()
        .iter()
        .map(|column| {
            let key_part = source
                .key
                .columns
                .iter()
                .position(|name| name.eq_ignore_ascii_case(column.name()))
                .and_then(|position| key.parts().get(position));
            match key_part {
                Some(pintail_types::KeyPart::Int64(value)) => Value::Int64(*value),
                Some(pintail_types::KeyPart::UInt64(value))
                    if column.data_type() == pintail_types::DataType::Boolean =>
                {
                    Value::Boolean(*value != 0)
                }
                Some(pintail_types::KeyPart::UInt64(value)) => Value::UInt64(*value),
                Some(pintail_types::KeyPart::Utf8(value)) => Value::Utf8(value.clone()),
                Some(pintail_types::KeyPart::Binary(value)) => Value::Binary(value.clone()),
                None if column.is_nullable() => Value::Null,
                None => match column.data_type().storage_type() {
                    pintail_types::DataType::Boolean => Value::Boolean(false),
                    pintail_types::DataType::Int64 => Value::Int64(0),
                    pintail_types::DataType::UInt64 => Value::UInt64(0),
                    pintail_types::DataType::Float64 => {
                        Value::Float64(pintail_types::Float64::new(0.0))
                    }
                    pintail_types::DataType::Binary => Value::Binary(Vec::new()),
                    _ => Value::Utf8(String::new()),
                },
            }
        })
        .collect()
}

/// Verifies `candidates` against the source: a candidate the source still
/// holds is refreshed with the source's row, one it no longer holds is
/// tombstoned. Returns (refreshed, tombstoned) after ingesting both, and
/// adds every key it wrote to `written` when given one. `before_repair`
/// is told of every batch before it is stored. A key that rows of the
/// source can share is left as it is where those have been `walked`.
#[allow(clippy::too_many_arguments)]
async fn repair_candidates(
    connection: &mut Conn,
    source_database: &str,
    target: &mut PollTarget,
    snapshot: &pintail_store::TableSnapshot,
    candidates: &[PrimaryKey],
    version: u64,
    mut written: Option<&mut Vec<PrimaryKey>>,
    before_repair: &mut BeforeRepair<'_>,
    walked: bool,
) -> Result<(usize, usize), PollError> {
    let mut refreshed = 0;
    let mut tombstoned = 0;
    let source = target.source.clone();
    let columns = key_columns(&source)?;
    let mut holds_alike = None;
    for batch in candidates.chunks(MEMBERSHIP_BATCH) {
        let (condition, parameters) = key_membership_condition(&target.source, batch);
        let rows = fetch_rows_page(
            connection,
            source_database,
            &target.source,
            &condition,
            parameters,
            "",
            batch.len(),
            0,
        )
        .await?;
        let mut present = BTreeMap::new();
        for row in rows {
            let decoded = decode_row(&target.source, row, 0, version, false)?;
            present.insert(decoded.key().clone(), decoded);
        }
        let absent = batch
            .iter()
            .filter(|key| !present.contains_key(key))
            .collect::<Vec<_>>();
        present.extend(
            rows_read_alike(
                connection,
                source_database,
                &target.source,
                &absent,
                false,
                version,
            )
            .await?,
        );
        // One found by its key can have another after it in the source's
        // order that is the same row here.
        let mut settled = BTreeSet::new();
        let shared = batch
            .iter()
            .filter(|key| present.contains_key(key) && may_be_shared(&columns, key))
            .collect::<Vec<_>>();
        if !shared.is_empty() {
            if holds_alike.is_none() {
                let none = keys_read_alike(connection, source_database, &source, 0).await?;
                holds_alike = Some(none.is_none());
            }
            if holds_alike == Some(true) && walked {
                settled.extend(shared.into_iter().cloned());
            } else if holds_alike == Some(true) {
                present.extend(
                    rows_read_alike(connection, source_database, &source, &shared, true, version)
                        .await?,
                );
            }
        }
        let mut repairs = Vec::with_capacity(batch.len());
        for key in batch {
            if let Some(written) = written.as_deref_mut() {
                written.push(key.clone());
            }
            if let Some(decoded) = present.remove(key) {
                refreshed += 1;
                if !settled.contains(key) {
                    repairs.push(decoded);
                }
            } else {
                tombstoned += 1;
                repairs.push(StoredRow::new(
                    key.clone(),
                    tombstone_values(snapshot.schema(), &target.source, key),
                    version,
                    true,
                ));
            }
        }
        if !repairs.is_empty() {
            let changes = repairs.iter().any(StoredRow::is_deleted);
            before_repair.stores(connection, changes).await?;
            target.store.ingest(repairs)?;
        }
    }
    Ok((refreshed, tombstoned))
}

/// What has to be on record before rows read from the source are stored.
#[derive(Default)]
struct BeforeRepair<'a> {
    /// Of a table that a stream follows. A polled one has neither to tell.
    streamed: Option<StreamedRepair<'a>>,
}

/// A repair of a table that a stream follows.
struct StreamedRepair<'a> {
    metadata: &'a mut MetaStore,
    database_id: &'a str,
    table: &'a str,
    flavor: SourceFlavor,
    /// What the tables below follow, until they are told.
    below: &'a [CascadeKeyRecord],
}

impl BeforeRepair<'_> {
    /// Called between reading rows from the source and storing them, with
    /// whether they change anything that the tables below follow.
    ///
    /// The source answers by name and as it is now. The stream can be behind,
    /// and a rename it has yet to read may have given the name to another
    /// table: the rows are that one's then, and would move along with the
    /// rename. So how far the source had got goes on record first, as after a
    /// copy's first read. A rename up to there costs the table a copy.
    async fn stores(&mut self, connection: &mut Conn, changes: bool) -> Result<(), PollError> {
        let Some(repair) = &mut self.streamed else {
            return Ok(());
        };
        if changes && !repair.below.is_empty() {
            let below = std::mem::take(&mut repair.below);
            repair
                .metadata
                .queue_cascade_keys(repair.database_id, below)?;
        }
        let by_name =
            pintail_snapshot::followed_by_name(repair.metadata, repair.database_id, repair.flavor)?;
        let place = pintail_snapshot::source_place(connection, repair.flavor, by_name).await?;
        if let Some(place) = place {
            repair.metadata.set_copy_mark(
                CopyMark::ReadTo,
                repair.database_id,
                repair.table,
                &place,
            )?;
        }
        Ok(())
    }
}

async fn reconcile_cdc_target(
    connection: &mut Conn,
    metadata: &mut MetaStore,
    database_id: &str,
    report: &ProbeReport,
    target: &mut PollTarget,
    chunk_rows: usize,
    below: &[CascadeKeyRecord],
) -> Result<CdcReconcileOutcome, PollError> {
    // A cascade-affected table can be the largest in the source. Holding
    // its every row twice - the replica's and the source's - while comparing
    // them held gigabytes for minutes on a staging node, and with an
    // allocator that never returned them it was the memory the process was
    // reported to be "using". A point lookup per source row instead cost an
    // hour for two million rows, each decoding a column block. So: the
    // source is read one page at a time by key, and for keys `MySQL` and the
    // replica order alike the replica is streamed in step with it, so both
    // sides are compared by one merge that holds a page and a chunk at a
    // time. Keys the two order differently - text under a collation - keep
    // the point lookups and verify the replica's keys against the source in
    // batches afterwards; that path is slow, but nothing in it grows with
    // the table.
    let snapshot = target.store.snapshot();
    let durable_version = metadata
        .poll_state(database_id, &target.source.name)?
        .map_or(0, |state| state.version);
    let mut version = repair_version(&snapshot, &target.store, durable_version)?;
    let name = target.source.name.clone();
    let mut before_repair = BeforeRepair {
        streamed: Some(StreamedRepair {
            metadata: &mut *metadata,
            database_id,
            table: &name,
            flavor: report.server.flavor,
            below,
        }),
    };
    let source_database = report.database.as_str();
    let (ingested, tombstone_count, source_count) = if let Some(walk) =
        merges(connection, source_database, &target.source).await?
    {
        let by_truth = holds_other_numbers(connection, source_database, &target.source).await?;
        let mut merged = None;
        if !by_truth {
            merged = reconcile_by_merge(
                connection,
                source_database,
                target,
                &walk,
                &snapshot,
                version,
                chunk_rows,
                false,
                &mut before_repair,
            )
            .await?;
        }
        if merged.is_none() {
            // Again from the start, above whatever a merge wrote before it
            // came to another number.
            let snapshot = target.store.snapshot();
            version = repair_version(&snapshot, &target.store, durable_version)?;
            merged = reconcile_by_merge(
                connection,
                source_database,
                target,
                &walk,
                &snapshot,
                version,
                chunk_rows,
                true,
                &mut before_repair,
            )
            .await?;
        }
        merged.ok_or_else(|| PollError::Decode("a comparison by key was given up".to_owned()))?
    } else {
        reconcile_by_lookup(
            connection,
            source_database,
            target,
            &snapshot,
            version,
            chunk_rows,
            &mut before_repair,
        )
        .await?
    };
    // Whatever was counted: a comparison by lookup also writes rows it found
    // unchanged at first and changed when it verified their keys.
    make_durable(&mut target.store)?;
    metadata.commit_cdc_reconciliation(
        database_id,
        &target.source.name,
        source_count,
        recorded_version(version),
        &Utc::now().to_rfc3339(),
    )?;
    Ok(CdcReconcileOutcome {
        table: target.source.name.clone(),
        ingested,
        tombstones: tombstone_count,
        source_count,
        rows_compared: source_count,
        source_verified: source_count,
        elapsed_ms: 0,
        version,
        skipped: false,
        resync: false,
        error: None,
    })
}

/// The walk to compare the table by a merge with, if its key is ordered alike
/// on both sides (see [`keys_order_like_mysql`]) and is still of the types it
/// was probed with. The merge goes by this walk and by no other: it ends where
/// the key is not declared as it is here any more.
async fn merges(
    connection: &mut Conn,
    database: &str,
    table: &SourceTable,
) -> Result<Option<SourceWalk>, PollError> {
    if !keys_order_like_mysql(table) {
        return Ok(None);
    }
    let walk = SourceWalk::open(connection, database, table, key_columns(table)?).await?;
    Ok(walk.as_probed(table).then_some(walk))
}

/// Whether `MySQL`'s `ORDER BY` over the key and the replica's key order
/// agree, so a source page and a replica range can be merged. Integers
/// compare numerically on both sides and binary strings byte by byte; text
/// orders by collation in `MySQL` and by code point here, and floats reach
/// the key as text.
fn keys_order_like_mysql(table: &SourceTable) -> bool {
    table.key.columns.iter().all(|name| {
        table
            .columns
            .iter()
            .find(|column| column.name.eq_ignore_ascii_case(name))
            .is_some_and(|column| {
                matches!(
                    column.pintail_type,
                    pintail_types::DataType::Boolean
                        | pintail_types::DataType::Int8
                        | pintail_types::DataType::Int16
                        | pintail_types::DataType::Int32
                        | pintail_types::DataType::Int64
                        | pintail_types::DataType::UInt8
                        | pintail_types::DataType::UInt16
                        | pintail_types::DataType::UInt32
                        | pintail_types::DataType::UInt64
                        | pintail_types::DataType::Binary
                )
            })
    })
}

/// Which columns of the key are `TINYINT(1)`. Those are read as booleans, so
/// a source that holds other numbers there orders its rows by what the key no
/// longer says.
fn flags_in_key(table: &SourceTable) -> Vec<bool> {
    let flag = |name: &String| {
        table.columns.iter().any(|column| {
            column.name.eq_ignore_ascii_case(name)
                && column.pintail_type == pintail_types::DataType::Boolean
        })
    };
    table.key.columns.iter().map(flag).collect()
}

/// The condition under which a source row has another number than 0 and 1 in
/// a `TINYINT(1)` key column, or `None` for a key without such a column.
fn other_number_condition(table: &SourceTable) -> Option<String> {
    let ranges = table
        .key
        .columns
        .iter()
        .zip(flags_in_key(table))
        .filter(|(_, flag)| *flag)
        .map(|(column, _)| {
            let column = quote_identifier(column);
            format!("{column} < 0 OR {column} > 1")
        })
        .collect::<Vec<_>>();
    (!ranges.is_empty()).then(|| format!("({})", ranges.join(" OR ")))
}

/// Whether the source has such a row now.
async fn holds_other_numbers(
    connection: &mut Conn,
    database: &str,
    table: &SourceTable,
) -> Result<bool, PollError> {
    let Some(condition) = other_number_condition(table) else {
        return Ok(false);
    };
    let found: Option<u8> = connection
        .query_first(format!(
            "SELECT 1 FROM {}.{} WHERE {condition} LIMIT 1",
            quote_identifier(database),
            quote_identifier(&table.name)
        ))
        .await?;
    Ok(found.is_some())
}

/// The part `column` has in a key that the source holds under more than one
/// value: `None` where there is no such, or the condition under which a row
/// has one that a lookup by the replica's does not find.
///
/// A `TINYINT(1)` holds other numbers than 1 that are true, an ENUM the
/// number 0 beside an empty label, and a SET with an empty member values that
/// read as one without it.
fn read_alike_condition(column: &SourceColumn, part: &pintail_types::KeyPart) -> Option<String> {
    use pintail_types::KeyPart;
    let name = quote_identifier(&column.name);
    if column.pintail_type == pintail_types::DataType::Boolean {
        return (*part != KeyPart::UInt64(0)).then(|| format!("({name} < 0 OR {name} > 1)"));
    }
    let number = format!("CAST({name} AS UNSIGNED)");
    match column.mysql_data_type.to_ascii_lowercase().as_str() {
        "enum" => matches!(part, KeyPart::Utf8(label) if label.is_empty())
            .then(|| format!("{number} = 0")),
        "set" => pintail_types::declaration_labels(&column.mysql_column_type, "set")?
            .iter()
            .position(String::is_empty)
            .map(|place| format!("({number} & {}) <> 0", 1_u64 << place)),
        _ => None,
    }
}

/// Whether the source can hold rows of its own for `key` under another value.
fn may_be_shared(columns: &[&SourceColumn], key: &PrimaryKey) -> bool {
    columns
        .iter()
        .zip(key.parts())
        .any(|(column, part)| read_alike_condition(column, part).is_some())
}

/// Under each of these the source has a row that another can be one with here:
/// it holds a value that reads as another does which it can hold too.
fn read_alike_conditions(table: &SourceTable) -> Result<Vec<String>, PollError> {
    use pintail_types::KeyPart;
    let mut conditions = Vec::new();
    for column in key_columns(table)? {
        let part = if column.pintail_type == pintail_types::DataType::Boolean {
            KeyPart::UInt64(1)
        } else {
            KeyPart::Utf8(String::new())
        };
        // Nothing but the number 0 reads as nothing without an empty label.
        let alone = column.mysql_data_type.eq_ignore_ascii_case("enum")
            && !pintail_types::declaration_labels(&column.mysql_column_type, "enum")
                .is_some_and(|labels| labels.iter().any(String::is_empty));
        if !alone {
            conditions.extend(read_alike_condition(column, &part));
        }
    }
    Ok(conditions)
}

/// The keys here of the source's rows that others can be one with, or `None`
/// where there are more than `most` such rows.
async fn keys_read_alike(
    connection: &mut Conn,
    database: &str,
    table: &SourceTable,
    most: usize,
) -> Result<Option<BTreeSet<PrimaryKey>>, PollError> {
    let conditions = read_alike_conditions(table)?;
    if conditions.is_empty() {
        return Ok(Some(BTreeSet::new()));
    }
    let rows: Vec<Row> = connection
        .query(format!(
            "SELECT {} FROM {} WHERE {} LIMIT {}",
            key_projection(table),
            qualified(database, &table.name),
            conditions.join(" OR "),
            most.saturating_add(1)
        ))
        .await?;
    if rows.len() > most {
        return Ok(None);
    }
    let keys = rows.into_iter().map(|row| decode_key(table, row));
    keys.collect::<Result<_, _>>().map(Some)
}

/// Keys looked up at once by [`rows_read_alike`]: many source rows can answer
/// to each.
const READ_ALIKE_BATCH: usize = 500;

/// The source's rows for those of `keys` that it holds under another value
/// that reads the same (see [`read_alike_condition`]). Asked by the key's own
/// parts such a row is not found, and it is there. The last in the source's
/// order stands where several have one key, those found by the key's own parts
/// among them when `or_as_named`.
async fn rows_read_alike(
    connection: &mut Conn,
    database: &str,
    table: &SourceTable,
    keys: &[&PrimaryKey],
    or_as_named: bool,
    version: u64,
) -> Result<BTreeMap<PrimaryKey, StoredRow>, PollError> {
    let mut found = BTreeMap::new();
    let columns = key_columns(table)?;
    // By which of its columns a key can be another here: the rest find it.
    let mut kinds = BTreeMap::<Vec<Option<String>>, Vec<&PrimaryKey>>::new();
    for key in keys {
        let kind = columns
            .iter()
            .zip(key.parts())
            .map(|(column, part)| read_alike_condition(column, part))
            .collect::<Vec<_>>();
        if kind.iter().any(Option::is_some) {
            kinds.entry(kind).or_default().push(key);
        }
    }
    for (kind, keys) in kinds {
        let alike = kind.iter().flatten().cloned().collect::<Vec<_>>();
        let alike = format!("({})", alike.join(" OR "));
        let (rest, positions): (Vec<_>, Vec<_>) = columns
            .iter()
            .enumerate()
            .filter(|(position, _)| kind[*position].is_none())
            .map(|(position, column)| (column.name.clone(), position))
            .unzip();
        for batch in keys.chunks(READ_ALIKE_BATCH) {
            let (mut condition, mut parameters) = (format!(" WHERE {alike}"), Vec::new());
            if !rest.is_empty() {
                let parts = batch
                    .iter()
                    .map(|key| {
                        let parts = positions.iter().map(|&at| key.parts()[at].clone());
                        PrimaryKey::new(parts.collect())
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let (membership, values) = column_membership_condition(&rest, &parts);
                condition = format!("{membership} AND {alike}");
                parameters = values;
            }
            if or_as_named {
                let batch = batch.iter().copied().cloned().collect::<Vec<_>>();
                let (named, values) = key_membership_condition(table, &batch);
                condition = format!("{named} OR ({})", &condition[" WHERE ".len()..]);
                parameters = values.into_iter().chain(parameters).collect();
            }
            let rows = fetch_rows_page(
                connection,
                database,
                table,
                &condition,
                parameters,
                &poll_order(table),
                usize::MAX,
                0,
            )
            .await?;
            let asked = batch.iter().copied().collect::<BTreeSet<_>>();
            for row in rows {
                let decoded = decode_row(table, row, 0, version, false)?;
                if asked.contains(decoded.key()) {
                    found.insert(decoded.key().clone(), decoded);
                }
            }
        }
    }
    Ok(found)
}

/// The key columns of a whole source row, as they were read.
fn key_as_read(table: &SourceTable, row: &Row) -> Vec<MysqlValue> {
    table
        .key
        .columns
        .iter()
        .map(|name| {
            table
                .columns
                .iter()
                .position(|column| column.name.eq_ignore_ascii_case(name))
                .and_then(|index| row.as_ref(index))
                .cloned()
                .unwrap_or(MysqlValue::NULL)
        })
        .collect()
}

/// A replica row with its key already built.
type KeyedRow = (PrimaryKey, Vec<Value>);

/// The replica streamed once in key order, handed out in step with the
/// source's pages: rows through a key on request, the rest at the end.
/// One chunk is decoded at a time and nothing is decoded twice.
struct ReplicaCursor<'a> {
    source: &'a SourceTable,
    chunks: Option<ProjectedChunks>,
    buffered: VecDeque<KeyedRow>,
}

impl<'a> ReplicaCursor<'a> {
    fn open(
        snapshot: &pintail_store::TableSnapshot,
        source: &'a SourceTable,
    ) -> Result<Self, PollError> {
        let column_ids = snapshot
            .schema()
            .columns()
            .iter()
            .map(pintail_types::Column::id)
            .collect::<Vec<_>>();
        let chunks = match snapshot.key_bounds() {
            Some((first, last)) => {
                Some(ProjectedChunks::open(snapshot, &first, &last, &column_ids)?)
            }
            None => None,
        };
        Ok(Self {
            source,
            chunks,
            buffered: VecDeque::new(),
        })
    }

    /// Buffers the next chunk; `false` once the replica is exhausted.
    fn fill(&mut self) -> Result<bool, PollError> {
        let Some(chunks) = self.chunks.as_mut() else {
            return Ok(false);
        };
        let Some(rows) = chunks.next()? else {
            self.chunks = None;
            return Ok(false);
        };
        for values in rows {
            let key = physical_key(self.source, &values)?;
            self.buffered.push_back((key, values));
        }
        Ok(true)
    }

    /// Every buffered or not-yet-decoded row whose key is at most `through`.
    fn take_through(&mut self, through: &PrimaryKey) -> Result<Vec<KeyedRow>, PollError> {
        let mut taken = Vec::new();
        loop {
            while let Some((key, _)) = self.buffered.front() {
                if key > through {
                    return Ok(taken);
                }
                taken.extend(self.buffered.pop_front());
            }
            if !self.fill()? {
                return Ok(taken);
            }
        }
    }

    /// Whatever the replica still holds past everything taken so far.
    fn next_rest(&mut self) -> Result<Option<Vec<KeyedRow>>, PollError> {
        if self.buffered.is_empty() && !self.fill()? {
            return Ok(None);
        }
        Ok(Some(self.buffered.drain(..).collect()))
    }
}

// Every repair a reconciliation ingests is a row the pass has already
// compared against the replica, so it goes through the plain ingest: the
// scan ingest's no-op suppression would look each row up again, and two
// million tombstones cost two million block decodes that way.
/// Full-row compare by merge: the replica streamed once in key order, in
/// step with the source's pages. Replica rows up to a page's last key that
/// the page lacks are gone from the source; rows the page has with other
/// content are stale; what remains in the page is new; and the replica's
/// tail past the last source key is gone. Returns (refreshed or inserted,
/// tombstoned, source rows).
///
/// A source with other numbers than 0 and 1 in a `TINYINT(1)` key column does
/// not order its rows as the replica does. `by_truth` has it sort them by the
/// truth values instead, which no index gives it. Without that the answer is
/// `None` at the first such number, and what was stored until then may have
/// to be corrected.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn reconcile_by_merge(
    connection: &mut Conn,
    source_database: &str,
    target: &mut PollTarget,
    walk: &SourceWalk,
    snapshot: &pintail_store::TableSnapshot,
    version: u64,
    chunk_rows: usize,
    by_truth: bool,
    before_repair: &mut BeforeRepair<'_>,
) -> Result<Option<(usize, usize, u64)>, PollError> {
    let source = target.source.clone();
    let flags = flags_in_key(&source);
    let mut columns = quoted_key(&source);
    let mut order = columns.clone();
    if by_truth {
        for (column, _) in columns.iter_mut().zip(&flags).filter(|(_, flag)| **flag) {
            *column = format!("({column} <> 0)");
        }
        // Of rows with one key here the last stands, on whichever page.
        order.splice(0..0, columns.iter().cloned());
    }
    let order = format!(" ORDER BY {}", order.join(","));
    let mut replica = ReplicaCursor::open(snapshot, &source)?;
    let mut ingested = 0;
    let mut tombstones = 0;
    let mut source_count = 0_u64;
    let mut last_key: Option<Vec<MysqlValue>> = None;
    loop {
        let (condition, parameters) = keyset_condition(&columns, last_key.as_deref());
        let mut transaction = connection.start_transaction(TxOpts::default()).await?;
        let rows = fetch_rows_page(
            &mut transaction,
            source_database,
            &target.source,
            &condition,
            parameters,
            &order,
            chunk_rows,
            0,
        )
        .await?;
        walk.still(&mut transaction).await?;
        transaction.commit().await?;
        let fetched = rows.len();
        if !by_truth
            && flags.contains(&true)
            && rows.iter().any(|row| {
                key_as_read(&source, row)
                    .iter()
                    .zip(&flags)
                    .any(|(read, flag)| {
                        *flag && !matches!(read, MysqlValue::Int(0 | 1) | MysqlValue::UInt(0 | 1))
                    })
            })
        {
            return Ok(None);
        }
        let mut page = BTreeMap::new();
        let mut alike = 0;
        for row in rows {
            source_count = source_count
                .checked_add(1)
                .ok_or_else(|| PollError::Decode("source row count exceeds UInt64".to_owned()))?;
            let decoded = decode_row(&target.source, row, source_count, version, false)?;
            let key = decoded.key().clone();
            alike = if page.insert(key, decoded).is_some() {
                alike + 1
            } else {
                1
            };
        }
        if by_truth && fetched == chunk_rows {
            // More rows may have the key the page ends on: they are read
            // together with it, by the next page or, where no other key is on
            // this one, by themselves.
            let Some((key, _)) = page.pop_last() else {
                break;
            };
            if page.is_empty() {
                let parts = key.parts().iter().map(key_part_mysql_value);
                let parts = parts.collect::<Vec<_>>();
                let same = columns.iter().map(|column| format!("{column} = ?"));
                let same = same.collect::<Vec<_>>().join(" AND ");
                let mut transaction = connection.start_transaction(TxOpts::default()).await?;
                let rows = fetch_rows_page(
                    &mut transaction,
                    source_database,
                    &source,
                    &format!(" WHERE {same}"),
                    parts.clone(),
                    &order,
                    usize::MAX,
                    0,
                )
                .await?;
                walk.still(&mut transaction).await?;
                transaction.commit().await?;
                let Some(row) = rows.into_iter().next_back() else {
                    // Gone since; the walk goes on after it.
                    last_key = Some(parts);
                    continue;
                };
                let decoded = decode_row(&source, row, source_count, version, false)?;
                page.insert(key, decoded);
            } else {
                source_count -= alike;
            }
        }
        let Some(page_last) = page.keys().next_back().cloned() else {
            break;
        };
        let mut repairs = Vec::new();
        for (key, values) in replica.take_through(&page_last)? {
            if let Some(decoded) = page.remove(&key) {
                if decoded.values() != values.as_slice() {
                    ingested += 1;
                    repairs.push(decoded);
                }
            } else {
                tombstones += 1;
                repairs.push(StoredRow::new(key, values, version, true));
            }
        }
        ingested += page.len();
        repairs.extend(page.into_values());
        if !repairs.is_empty() {
            before_repair.stores(connection, true).await?;
            target.store.ingest(repairs)?;
        }
        last_key = Some(page_last.parts().iter().map(key_part_mysql_value).collect());
        if fetched < chunk_rows {
            break;
        }
    }
    while let Some(rest) = replica.next_rest()? {
        let repairs = rest
            .into_iter()
            .map(|(key, values)| StoredRow::new(key, values, version, true))
            .collect::<Vec<_>>();
        tombstones += repairs.len();
        before_repair.stores(connection, true).await?;
        target.store.ingest(repairs)?;
    }
    Ok(Some((ingested, tombstones, source_count)))
}

/// Full-row compare for keys the two sides order differently: a point
/// lookup per source row, then the replica's keys verified against the
/// source in batches. Returns (refreshed or inserted, tombstoned, source
/// rows).
async fn reconcile_by_lookup(
    connection: &mut Conn,
    source_database: &str,
    target: &mut PollTarget,
    snapshot: &pintail_store::TableSnapshot,
    version: u64,
    chunk_rows: usize,
    before_repair: &mut BeforeRepair<'_>,
) -> Result<(usize, usize, u64), PollError> {
    let source = target.source.clone();
    let places = places_of(&source, &key_columns(&source)?);
    let walk =
        SourceWalk::open(connection, source_database, &source, key_columns(&source)?).await?;
    let columns = key_columns(&source)?;
    // The last of the rows that share a key stands, as in a copy, and they can
    // be pages apart. They are held to the end where they are no more than a
    // page. Where they are more, each page is compared with what the ones
    // before it left: rows that share a key can then be written in turns.
    let alike = keys_read_alike(connection, source_database, &source, chunk_rows).await?;
    let mut shared = BTreeMap::new();
    let differs = |row: &StoredRow| -> Result<bool, PollError> {
        let stored = snapshot.get(row.key())?;
        Ok(stored.is_none_or(|stored| stored.values() != row.values()))
    };
    let mut ingested = 0;
    let mut source_count = 0_u64;
    let mut last_key: Option<Vec<MysqlValue>> = None;
    loop {
        let rows = walk
            .page(
                connection,
                &source_projection(&source),
                last_key.as_deref(),
                None,
                chunk_rows,
            )
            .await?;
        let fetched = rows.len();
        let mut mutations = Vec::new();
        let mut on_page = BTreeMap::new();
        for row in rows {
            source_count = source_count
                .checked_add(1)
                .ok_or_else(|| PollError::Decode("source row count exceeds UInt64".to_owned()))?;
            last_key = Some(walk.place(&row, &places, source.columns.len()));
            let decoded = decode_row(&target.source, row, source_count, version, false)?;
            let held = match &alike {
                Some(alike) => alike.contains(decoded.key()).then_some(&mut shared),
                None => may_be_shared(&columns, decoded.key()).then_some(&mut on_page),
            };
            if let Some(held) = held {
                held.insert(decoded.key().clone(), decoded);
            } else if differs(&decoded)? {
                mutations.push(decoded);
            }
        }
        if !on_page.is_empty() {
            let now = target.store.snapshot();
            for row in on_page.into_values() {
                let stored = now.get(row.key())?;
                if stored.is_none_or(|stored| stored.values() != row.values()) {
                    mutations.push(row);
                }
            }
        }
        if fetched < chunk_rows {
            for row in std::mem::take(&mut shared).into_values() {
                if differs(&row)? {
                    mutations.push(row);
                }
            }
        }
        ingested += mutations.len();
        if !mutations.is_empty() {
            before_repair.stores(connection, true).await?;
            target.store.ingest(mutations)?;
        }
        if fetched < chunk_rows {
            break;
        }
    }
    let tombstones = tombstone_absent_keys(
        connection,
        source_database,
        target,
        snapshot,
        version,
        before_repair,
    )
    .await?;
    Ok((ingested, tombstones, source_count))
}

fn validate_configuration(
    report: &ProbeReport,
    targets: &[PollTarget],
    options: &PollOptions,
) -> Result<(), PollError> {
    if targets.is_empty() {
        return Err(PollError::InvalidConfiguration(
            "polling requires at least one target".to_owned(),
        ));
    }
    if options.chunk_rows == 0 {
        return Err(PollError::InvalidConfiguration(
            "polling chunk size must be non-zero".to_owned(),
        ));
    }
    let mut names = BTreeSet::new();
    for target in targets {
        if !names.insert(in_any_case(&target.source.name)) {
            return Err(PollError::InvalidConfiguration(format!(
                "duplicate polling target {}",
                target.source.name
            )));
        }
        if !report
            .tables
            .iter()
            .any(|table| report.names().same(&table.name, &target.source.name))
        {
            return Err(PollError::InvalidConfiguration(format!(
                "target {} is absent from the probe report",
                target.source.name
            )));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn poll_table(
    connection: &mut Conn,
    metadata: &mut MetaStore,
    database_id: &str,
    source_database: &str,
    target: &mut PollTarget,
    options: &PollOptions,
    at_once: bool,
) -> Result<TablePollOutcome, PollError> {
    let previous = metadata.poll_state(database_id, &target.source.name)?;
    let cursor = select_cursor(&target.source, options)?;
    let strategy = if target.source.key.mode == KeyMode::AppendRowId {
        PollStrategy::AppendRebuild
    } else if cursor.is_some() {
        PollStrategy::Cursor
    } else {
        PollStrategy::KeyedChecksum
    };
    let mut token =
        cheap_probe(connection, source_database, &target.source, cursor.as_ref()).await?;
    let previous_token = previous.as_ref().and_then(ProbeToken::of_state);
    token.once_more = previous_token.as_ref().is_some_and(|token| token.once_more);
    let mut token_json = token.encode()?;
    let token_changed = options.force
        || previous
            .as_ref()
            .and_then(|state| state.source_token_json.as_deref())
            != Some(token_json.as_str());
    // What an earlier release read in other defaults may be stored wrong,
    // and its cursor names another moment here. One full comparison settles
    // both; it is recorded only when it is done.
    let read_otherwise =
        previous.is_some() && previous_token.is_none() && !options.source_defaults_agree;
    if read_otherwise {
        pintail_log::log_info!(
            "poll db={database_id} table={} was read in the source's own time zone and character \
             set by an earlier release; comparing it in full once",
            target.source.name
        );
    }
    // A comparison that its walk did not bring to the end goes on from there,
    // asked for again or not. Started over each time it might never end. One
    // that stopped among the rows without a cursor has no place to go on from
    // and begins again.
    let goes_on = previous_token.as_ref().is_some_and(|token| token.comparing);
    let resumed = match (&cursor, &previous_token) {
        (Some(cursor), Some(token)) if goes_on => {
            previous_cursor(previous.as_ref(), Some(token), cursor)?
        }
        _ => None,
    };
    let in_pieces = resumed.is_some();
    let reconcile_requested = goes_on
        || read_otherwise
        || options.reconcile
        || contains_case_insensitive(&options.reconcile_tables, &target.source.name);
    let version = next_poll_version(
        previous.as_ref().map_or(0, |state| state.version),
        &target.store,
    )?;

    let soft_delete = option_for_table(&options.soft_delete_columns, &target.source.name)
        .map(|column| resolve_column(&target.source, column))
        .transpose()?
        .cloned();
    let mut cursor_json = previous
        .as_ref()
        .and_then(|state| state.cursor_json.clone());
    // After an upgrade every row can differ, in a table of any size, and the
    // tables after it wait. Both sides are streamed by key then, a page at a
    // time; reading the whole table into memory is for what that cannot do. The
    // checksums below find the rows right already.
    let streamed = if read_otherwise
        && strategy != PollStrategy::AppendRebuild
        && soft_delete.is_none()
        && !flags_in_key(&target.source).contains(&true)
        && let Some(walk) = merges(connection, source_database, &target.source).await?
    {
        let snapshot = target.store.snapshot();
        reconcile_by_merge(
            connection,
            source_database,
            target,
            &walk,
            &snapshot,
            version,
            options.chunk_rows,
            false,
            // Polling owes no cascade: it reads each table below by itself.
            &mut BeforeRepair::default(),
        )
        .await?
        .map(|(ingested, gone, _)| (ingested, gone))
    } else {
        None
    };
    let mut stopped_early = false;
    let mut sync = match strategy {
        PollStrategy::Cursor => {
            let cursor = cursor.as_ref().expect("cursor strategy");
            // The inclusive boundary only sees rows whose cursor has kept
            // pace. Reconciliation must also repair unchanged or backdated
            // cursor values, using the same value/soft-delete comparison.
            let (ingested, soft_tombstones, reached) = if streamed.is_some() {
                (0, 0, None)
            } else {
                let previous_cursor = if reconcile_requested {
                    resumed
                } else {
                    previous_cursor(previous.as_ref(), previous_token.as_ref(), cursor)?
                };
                sync_cursor_rows(
                    connection,
                    source_database,
                    target,
                    cursor,
                    previous_cursor,
                    soft_delete.as_ref(),
                    version,
                    options.chunk_rows,
                    token.count,
                )
                .await?
            };
            stopped_early = reached.is_some();
            if let Some(reached) = reached {
                token.maximum = reached;
                token.comparing = reconcile_requested && !at_once;
                token.once_more |= token.comparing;
                token_json = token.encode()?;
            }
            // An earlier release, started again on this directory, would read
            // the cursor in the source's own time zone and pass over hours of
            // changes. Without one it reads the table from the start.
            cursor_json = match &token.maximum {
                CursorValue::Null => None,
                _ if !options.source_defaults_agree => None,
                maximum => Some(maximum.encode()?),
            };
            let collisions = unique_collision_keys(target)?;
            let repaired =
                repair_unique_collisions(connection, source_database, target, &collisions, version)
                    .await?;
            // At its beginning and at its end, not in every cycle between.
            let missing =
                if reconcile_requested && streamed.is_none() && !(goes_on && stopped_early) {
                    reconcile_missing_keys(
                        connection,
                        source_database,
                        target,
                        version,
                        options.chunk_rows,
                    )
                    .await?
                } else {
                    0
                };
            TableSync {
                ingested,
                tombstones: soft_tombstones + repaired + missing,
                // A repaired clash looked at the rows in it and no others.
                reconciled: reconcile_requested && !stopped_early,
                chunks: Vec::new(),
                chunks_scanned: 0,
                chunks_redumped: 0,
                unique_repairs: repaired,
            }
        }
        PollStrategy::KeyedChecksum => {
            // A checksum made in the other session vouches for nothing.
            let previous_chunks = if read_otherwise {
                Vec::new()
            } else {
                metadata.poll_chunk_states(database_id, &target.source.name)?
            };
            sync_checksum_table(
                connection,
                source_database,
                target,
                soft_delete.as_ref(),
                version,
                options.chunk_rows,
                &previous_chunks,
                reconcile_requested && streamed.is_none(),
            )
            .await?
        }
        PollStrategy::AppendRebuild => {
            let (ingested, tombstones) =
                sync_append_table(connection, source_database, target, version).await?;
            TableSync {
                ingested,
                tombstones,
                reconciled: true,
                chunks: Vec::new(),
                chunks_scanned: 0,
                chunks_redumped: 0,
                unique_repairs: 0,
            }
        }
    };
    if let Some((ingested, gone)) = streamed {
        sync.ingested += ingested;
        sync.tombstones += gone;
    }
    if sync.ingested > 0 || sync.tombstones > 0 {
        pintail_failpoint::hit("poll.after_ingest").map_err(|source| StoreError::Io {
            action: "recovery failpoint".to_owned(),
            source,
        })?;
    }
    // Not only after a cycle that wrote: the rows one that failed left in
    // the log are found unchanged by the next, which records the cursor past
    // them.
    make_durable(&mut target.store)?;
    pintail_failpoint::hit("poll.before_state_commit").map_err(|source| StoreError::Io {
        action: "recovery failpoint".to_owned(),
        source,
    })?;
    if reconcile_requested {
        pintail_failpoint::hit("poll.reconcile.before_state_commit").map_err(|source| {
            StoreError::Io {
                action: "recovery failpoint".to_owned(),
                source,
            }
        })?;
    }
    let update = PollStateUpdate {
        cursor_column: cursor.as_ref().map(|column| column.name.as_str()),
        cursor_json: cursor_json.as_deref(),
        source_token_json: Some(&token_json),
        source_count: token.count,
        version,
        reconciled: sync.reconciled,
    };
    let now = Utc::now().to_rfc3339();
    if strategy == PollStrategy::KeyedChecksum {
        let chunks = sync
            .chunks
            .iter()
            .map(|chunk| PollChunkStateUpdate {
                chunk_id: &chunk.chunk_id,
                source_count: chunk.source_count,
                source_checksum: &chunk.source_checksum,
                replica_checksum: &chunk.replica_checksum,
            })
            .collect::<Vec<_>>();
        pintail_failpoint::hit("poll.checksum.before_chunk_commit").map_err(|source| {
            StoreError::Io {
                action: "recovery failpoint".to_owned(),
                source,
            }
        })?;
        metadata.commit_poll_state_with_chunks(
            database_id,
            &target.source.name,
            &update,
            &chunks,
            &now,
        )?;
    } else {
        metadata.commit_poll_state(database_id, &target.source.name, &update, &now)?;
    }
    Ok(TablePollOutcome {
        table: target.source.name.clone(),
        strategy,
        changed: token_changed || sync.ingested > 0 || sync.tombstones > 0,
        ingested: sync.ingested,
        tombstones: sync.tombstones,
        source_count: token.count,
        version,
        reconciled: sync.reconciled,
        compared_in_full: reconcile_requested && !stopped_early,
        verified: strategy != PollStrategy::Cursor,
        stopped_early,
        in_pieces,
        chunks_scanned: sync.chunks_scanned,
        chunks_redumped: sync.chunks_redumped,
        unique_repairs: sync.unique_repairs,
    })
}

fn select_cursor(
    table: &SourceTable,
    options: &PollOptions,
) -> Result<Option<SourceColumn>, PollError> {
    if table.key.mode == KeyMode::AppendRowId {
        return Ok(None);
    }
    if let Some(override_name) = option_for_table(&options.cursor_overrides, &table.name) {
        let column = resolve_column(table, override_name)?;
        // The source sorts these by a number that no change moves on, and
        // takes the text of the first two for their greatest.
        let by_number = ["enum", "set", "bit"]
            .iter()
            .any(|data_type| column.mysql_data_type.eq_ignore_ascii_case(data_type));
        return Ok((!by_number).then(|| column.clone()));
    }
    for candidate in ["updated_at", "updatedAt", "modified_at", "created_at"] {
        if let Some(column) = table
            .columns
            .iter()
            .find(|column| column.name.eq_ignore_ascii_case(candidate) && !column.nullable)
        {
            return Ok(Some(column.clone()));
        }
    }
    Ok(table
        .columns
        .iter()
        .find(|column| {
            column.auto_increment
                && table
                    .key
                    .columns
                    .iter()
                    .any(|key| key.eq_ignore_ascii_case(&column.name))
        })
        .cloned())
}

fn resolve_column<'a>(table: &'a SourceTable, column: &str) -> Result<&'a SourceColumn, PollError> {
    table
        .columns
        .iter()
        .find(|candidate| candidate.name.eq_ignore_ascii_case(column))
        .ok_or_else(|| {
            PollError::InvalidConfiguration(format!(
                "{} cursor/delete column {column} does not exist",
                table.name
            ))
        })
}

async fn cheap_probe(
    connection: &mut Conn,
    database: &str,
    table: &SourceTable,
    cursor: Option<&SourceColumn>,
) -> Result<ProbeToken, PollError> {
    let maximum = cursor
        .map(|column| quote_identifier(&column.name))
        .or_else(|| {
            table
                .key
                .columns
                .first()
                .map(|column| quote_identifier(column))
        })
        .map_or_else(|| "NULL".to_owned(), |column| format!("MAX({column})"));
    let sql = format!(
        "SELECT COUNT(*), {maximum} FROM {}.{}",
        quote_identifier(database),
        quote_identifier(&table.name)
    );
    let (count, maximum): (u64, MysqlValue) = connection
        .query_first(sql)
        .await?
        .ok_or_else(|| PollError::Decode("cheap probe returned no row".to_owned()))?;
    Ok(ProbeToken {
        count,
        maximum: maximum.into(),
        session: Some(SESSION.to_owned()),
        comparing: false,
        once_more: false,
    })
}

/// Whether a full comparison of the table was begun and is not at its end.
/// Every cycle goes on with it, so that none has to be asked for.
///
/// # Errors
///
/// Returns an error when the polling state cannot be read.
pub fn comparison_under_way(
    metadata: &MetaStore,
    database_id: &str,
    table: &str,
) -> Result<bool, PollError> {
    Ok(metadata
        .poll_state(database_id, table)?
        .and_then(|state| ProbeToken::of_state(&state))
        .is_some_and(|token| token.comparing))
}

/// Where the last read ended. The token has it too, and says which session
/// it was read in: `17:30` in a server's own time zone is not `17:30` here.
fn previous_cursor(
    previous: Option<&PollStateRecord>,
    token: Option<&ProbeToken>,
    cursor: &SourceColumn,
) -> Result<Option<MysqlValue>, PollError> {
    let Some(previous) = previous else {
        return Ok(None);
    };
    if !previous
        .cursor_column
        .as_deref()
        .is_some_and(|column| column.eq_ignore_ascii_case(&cursor.name))
    {
        return Ok(None);
    }
    if let Some(token) = token {
        return Ok(match &token.maximum {
            CursorValue::Null => None,
            maximum => Some(maximum.clone().into_mysql()),
        });
    }
    previous
        .cursor_json
        .as_deref()
        .map(CursorValue::decode)
        .transpose()
        .map(|cursor| cursor.map(CursorValue::into_mysql))
}

/// The version of the rows a cycle writes: above the last committed cycle's
/// and above every row the table holds. A cycle that failed after storing
/// rows committed no version; the cycle after it may read other values for
/// the same keys, and at the same version nothing would say which are newer.
///
/// The control plane keeps versions as signed integers, so one past
/// `i64::MAX` is refused here, before the cycle stores any row at it.
fn next_poll_version(committed: u64, store: &TableStore) -> Result<u64, PollError> {
    committed
        .max(store.applied_version())
        .checked_add(1)
        .filter(|version| i64::try_from(*version).is_ok())
        .ok_or_else(|| {
            PollError::Decode(
                "the table's rows are at versions above those polling can write; \
                 copy the table again"
                    .to_owned(),
            )
        })
}

/// The version a repair of a CDC table is written at: above every row the
/// table holds and above the last repair's.
fn repair_version(
    snapshot: &pintail_store::TableSnapshot,
    store: &TableStore,
    recorded: u64,
) -> Result<u64, PollError> {
    snapshot
        .max_row_version()
        .unwrap_or(0)
        .max(store.commit_version())
        .max(recorded)
        .checked_add(1)
        .ok_or_else(|| PollError::Decode("reconcile version exceeds UInt64".to_owned()))
}

/// What the control plane records of a repair's version. It keeps versions
/// as signed integers, and one from a binlog numbered 32768 or higher does
/// not fit: a repair whose rows were written then failed to be recorded, was
/// due again at once and failed for ever. Zero says nothing is recorded; the
/// next repair takes its version from the rows the table holds, which are at
/// least as high.
fn recorded_version(version: u64) -> u64 {
    if i64::try_from(version).is_ok() {
        version
    } else {
        0
    }
}

/// Puts the rows a table's log holds on disk. The control plane synchronizes
/// what it records by itself, so this comes before recording that a table
/// was read or repaired: a machine that fails in between would otherwise
/// come back with the record and without the rows.
fn make_durable(store: &mut TableStore) -> Result<(), PollError> {
    if store.has_unsynced_rows() {
        store.checkpoint()?;
    }
    Ok(())
}

/// Reads the rows from `previous_cursor` on and stores what changed. Returns
/// (live rows, tombstones) written, and where the read stopped if that was
/// before the end: the next cycle goes on from there.
#[allow(clippy::too_many_arguments)]
async fn sync_cursor_rows(
    connection: &mut Conn,
    database: &str,
    target: &mut PollTarget,
    cursor: &SourceColumn,
    previous_cursor: Option<MysqlValue>,
    soft_delete: Option<&SourceColumn>,
    version: u64,
    chunk_rows: usize,
    source_count: u64,
) -> Result<(usize, usize, Option<CursorValue>), PollError> {
    let (rows, reached) = fetch_from_cursor(
        connection,
        database,
        &target.source,
        cursor,
        previous_cursor,
        chunk_rows,
        source_count,
    )
    .await?;
    let current = target
        .store
        .snapshot()
        .scan()?
        .into_iter()
        .map(|row| (row.key().clone(), row))
        .collect::<BTreeMap<_, _>>();
    let soft_delete_index = soft_delete.and_then(|column| {
        target
            .source
            .columns
            .iter()
            .position(|candidate| candidate.id == column.id)
    });
    let mut changes = ReadChanges::default();
    for (index, source_row) in rows.into_iter().enumerate() {
        let decoded = decode_row(
            &target.source,
            source_row,
            u64::try_from(index + 1).map_err(|error| PollError::Decode(error.to_string()))?,
            version,
            false,
        )?;
        let deleted =
            soft_delete_index.is_some_and(|column| soft_delete_value(&decoded.values()[column]));
        let stored = current.get(decoded.key());
        changes.read(decoded, deleted, stored);
    }
    // Compared with the stored rows already: looking each up again took longer
    // than reading them where most of a table changed.
    target.store.ingest(changes.rows)?;
    Ok((changes.ingested, changes.tombstones, reached))
}

/// What the rows read from a source table change in its replica.
///
/// A table is read in pages, each a query of its own, so a row the source
/// moved in between can be read twice, with other values. The later read is
/// how the source stands: it is written even when it equals the stored row,
/// which the earlier one is about to replace.
#[derive(Default)]
struct ReadChanges {
    rows: Vec<StoredRow>,
    written: BTreeSet<PrimaryKey>,
    ingested: usize,
    tombstones: usize,
}

impl ReadChanges {
    /// Takes a row as read, `deleted` when the source marks it so, over the
    /// row `stored` for its key.
    fn read(&mut self, row: StoredRow, deleted: bool, stored: Option<&StoredRow>) {
        let rewritten = self.written.contains(row.key());
        let changes = rewritten
            || if deleted {
                stored.is_some()
            } else {
                stored.is_none_or(|stored| stored.values() != row.values())
            };
        if !changes {
            return;
        }
        if !rewritten {
            self.written.insert(row.key().clone());
        }
        if deleted {
            self.tombstones += 1;
            self.rows.push(StoredRow::new(
                row.key().clone(),
                row.values().to_vec(),
                row.version(),
                true,
            ));
        } else {
            self.ingested += 1;
            self.rows.push(row);
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn sync_checksum_table(
    connection: &mut Conn,
    database: &str,
    target: &mut PollTarget,
    soft_delete: Option<&SourceColumn>,
    version: u64,
    chunk_rows: usize,
    previous_chunks: &[PollChunkStateRecord],
    reconcile_requested: bool,
) -> Result<TableSync, PollError> {
    let source_chunks = source_chunks(connection, database, &target.source, chunk_rows).await?;
    let previous = previous_chunks
        .iter()
        .map(|chunk| (chunk.chunk_id.as_str(), chunk))
        .collect::<BTreeMap<_, _>>();
    let current_rows = target.store.snapshot().scan()?;
    let current = current_rows
        .iter()
        .map(|row| (row.key().clone(), row))
        .collect::<BTreeMap<_, _>>();
    let soft_delete_index = soft_delete.and_then(|column| {
        target
            .source
            .columns
            .iter()
            .position(|candidate| candidate.id == column.id)
    });
    let mut changes = ReadChanges::default();
    let mut redumped = 0;
    for chunk in &source_chunks {
        let local_checksum = checksum_slice(&current_rows, chunk, chunk_rows);
        let unchanged = previous.get(chunk.chunk_id.as_str()).is_some_and(|prior| {
            prior.source_count == chunk.source_count
                && prior.source_checksum == chunk.source_checksum
                && prior.replica_checksum == local_checksum
        });
        if unchanged {
            continue;
        }
        redumped += 1;
        let rows = fetch_rows_page(
            connection,
            database,
            &target.source,
            "",
            Vec::new(),
            &poll_order(&target.source),
            chunk_rows,
            chunk.offset,
        )
        .await?;
        for (index, row) in rows.into_iter().enumerate() {
            let decoded = decode_row(
                &target.source,
                row,
                u64::try_from(chunk.offset.saturating_add(index).saturating_add(1))
                    .map_err(|error| PollError::Decode(error.to_string()))?,
                version,
                false,
            )?;
            let deleted = soft_delete_index
                .is_some_and(|column| soft_delete_value(&decoded.values()[column]));
            let stored = current.get(decoded.key()).copied();
            changes.read(decoded, deleted, stored);
        }
    }
    let ReadChanges {
        rows,
        ingested,
        mut tombstones,
        ..
    } = changes;
    // As in `sync_cursor_rows`: only rows that differ are left.
    target.store.ingest(rows)?;
    let reconcile = redumped > 0 || reconcile_requested;
    if reconcile {
        tombstones +=
            reconcile_missing_keys(connection, database, target, version, chunk_rows).await?;
    }
    let final_rows = target.store.snapshot().scan()?;
    let chunks = source_chunks
        .iter()
        .map(|chunk| PollChunkCheckpoint {
            chunk_id: chunk.chunk_id.clone(),
            source_count: chunk.source_count,
            source_checksum: chunk.source_checksum.clone(),
            replica_checksum: checksum_slice(&final_rows, chunk, chunk_rows),
        })
        .collect();
    Ok(TableSync {
        ingested,
        tombstones,
        reconciled: reconcile,
        chunks,
        chunks_scanned: source_chunks.len(),
        chunks_redumped: redumped,
        unique_repairs: 0,
    })
}

fn checksum_slice(rows: &[StoredRow], chunk: &SourceChunk, chunk_rows: usize) -> String {
    let start = chunk.offset.min(rows.len());
    let end = start.saturating_add(chunk_rows).min(rows.len());
    replica_checksum(&rows[start..end])
}

async fn sync_append_table(
    connection: &mut Conn,
    database: &str,
    target: &mut PollTarget,
    version: u64,
) -> Result<(usize, usize), PollError> {
    let stored = store_append_changes(connection, database, target, version).await;
    if stored.is_err() {
        target.store.discard_staged();
    }
    stored
}

async fn store_append_changes(
    connection: &mut Conn,
    database: &str,
    target: &mut PollTarget,
    version: u64,
) -> Result<(usize, usize), PollError> {
    // Rows with the same values are the same: each one of the source's keeps
    // one that is here, and only what is left on either side is written.
    let snapshot = target.store.snapshot();
    let mut held = HeldRows::read(&snapshot)?;
    let mut next_id = match snapshot.key_bounds() {
        Some((_, last)) => match last.parts() {
            [pintail_types::KeyPart::UInt64(id)] => id.checked_add(1),
            _ => None,
        },
        None => Some(1),
    };
    let mut changes = AppendChanges::default();
    // One statement: nothing says where a second would have to go on, and a
    // row deleted between two of them had another passed over.
    let sql = format!(
        "SELECT {} FROM {}",
        source_projection(&target.source),
        qualified(database, &target.source.name)
    );
    let mut rows = connection.exec_iter(sql, ()).await?;
    while let Some(row) = rows.next().await? {
        // The number only makes a key, and the row is given another.
        let row = decode_row(&target.source, row, 1, version, false)?;
        if held.keep(row.values()) {
            continue;
        }
        let id = next_id
            .ok_or_else(|| PollError::Decode("the table has no row identity left".into()))?;
        next_id = id.checked_add(1);
        let row = StoredRow::new(
            PrimaryKey::new(vec![pintail_types::KeyPart::UInt64(id)])?,
            row.values().to_vec(),
            version,
            false,
        );
        changes.add(&mut target.store, row)?;
    }
    drop(rows);
    let ingested = changes.count;
    for id in held.left() {
        let key = PrimaryKey::new(vec![pintail_types::KeyPart::UInt64(id)])?;
        let values = tombstone_values(snapshot.schema(), &target.source, &key);
        changes.add(
            &mut target.store,
            StoredRow::new(key, values, version, true),
        )?;
    }
    let tombstones = changes.count - ingested;
    pintail_failpoint::hit("poll.append.after_reset").map_err(|source| StoreError::Io {
        action: "recovery failpoint".to_owned(),
        source,
    })?;
    changes.publish(&mut target.store)?;
    Ok((ingested, tombstones))
}

/// What a table without a key has to be given to be as its source is. A
/// reader has the table as it was or as it is: many rows are written as they
/// come, where no reader sees them, and published at once.
#[derive(Default)]
struct AppendChanges {
    rows: Vec<StoredRow>,
    bytes: usize,
    count: usize,
}

impl AppendChanges {
    /// The rows held in memory before they are written.
    const HELD_BYTES: usize = 64 * 1024 * 1024;

    fn add(&mut self, store: &mut TableStore, row: StoredRow) -> Result<(), PollError> {
        self.bytes = self.bytes.saturating_add(row.estimated_bytes());
        self.rows.push(row);
        self.count += 1;
        if self.bytes >= Self::HELD_BYTES {
            store.stage_cdc(std::mem::take(&mut self.rows))?;
            self.bytes = 0;
        }
        Ok(())
    }

    fn publish(self, store: &mut TableStore) -> Result<(), PollError> {
        if store.has_staged() {
            store.stage_cdc(self.rows)?;
            store.publish_staged()?;
        } else {
            store.ingest_cdc(self.rows)?;
        }
        Ok(())
    }
}

/// The rows a table without a key holds: for each what its values hash to and
/// its number, 24 bytes, and not the values.
struct HeldRows {
    /// In order.
    rows: Vec<((u64, u64), u64)>,
    /// How many of those that are alike were kept, at the first of them.
    kept: Vec<u32>,
    text: String,
    #[cfg(test)]
    blocks: usize,
}

impl HeldRows {
    /// Reads the rows as they are stored, a block at a time. Their numbers say
    /// nothing about how many there are or how large: a copy and a poll number
    /// rows one after the other, and a row that came with the change stream
    /// has its place there for a number, millions past the one before.
    fn read(snapshot: &pintail_store::TableSnapshot) -> Result<Self, PollError> {
        let mut held = Self {
            rows: Vec::new(),
            kept: Vec::new(),
            text: String::new(),
            #[cfg(test)]
            blocks: 0,
        };
        let mut rows = snapshot.visible_rows()?;
        while let Some(row) = rows.next_row()? {
            let [pintail_types::KeyPart::UInt64(id)] = row.key().parts() else {
                return Err(PollError::Decode(
                    "a row of a table without a key has no number".to_owned(),
                ));
            };
            let hash = Self::hash(&mut held.text, row.values());
            held.rows.push((hash, *id));
        }
        #[cfg(test)]
        {
            held.blocks = rows.blocks_decoded();
        }
        held.rows.sort_unstable();
        held.kept = vec![0; held.rows.len()];
        Ok(held)
    }

    /// Two hashes: among many millions of rows one alone can meet another's.
    fn hash(text: &mut String, values: &[Value]) -> (u64, u64) {
        use std::{
            fmt::Write as _,
            hash::{DefaultHasher, Hash as _, Hasher as _},
        };
        text.clear();
        write!(text, "{values:?}").expect("write to a string");
        let hash = |seed: u8| {
            let mut hasher = DefaultHasher::new();
            (seed, &*text).hash(&mut hasher);
            hasher.finish()
        };
        (hash(0), hash(1))
    }

    /// Whether a row with these values is held that none was kept for yet.
    fn keep(&mut self, values: &[Value]) -> bool {
        let hash = Self::hash(&mut self.text, values);
        let first = self.rows.partition_point(|(other, _)| *other < hash);
        let Some(kept) = self.kept.get_mut(first) else {
            return false;
        };
        let next = usize::try_from(*kept)
            .ok()
            .and_then(|kept| first.checked_add(kept));
        let found = next
            .and_then(|next| self.rows.get(next))
            .is_some_and(|(other, _)| *other == hash);
        *kept += u32::from(found);
        found
    }

    /// The numbers of the rows that none was kept for.
    fn left(self) -> impl Iterator<Item = u64> {
        let mut first = 0;
        let mut previous = None;
        let (rows, kept) = (self.rows, self.kept);
        rows.into_iter()
            .enumerate()
            .filter_map(move |(at, (hash, id))| {
                if previous != Some(hash) {
                    (first, previous) = (at, Some(hash));
                }
                (at - first >= kept[first] as usize).then_some(id)
            })
    }
}

async fn reconcile_missing_keys(
    connection: &mut Conn,
    database: &str,
    target: &mut PollTarget,
    version: u64,
    chunk_rows: usize,
) -> Result<usize, PollError> {
    let source_keys = fetch_source_keys(connection, database, &target.source, chunk_rows).await?;
    let tombstones = tombstones_absent_from(
        &target.store.snapshot(),
        &target.source,
        &source_keys,
        version,
    )?;
    let count = tombstones.len();
    target.store.ingest(tombstones)?;
    Ok(count)
}

/// The key's columns, as a statement names them.
fn quoted_key(table: &SourceTable) -> Vec<String> {
    table
        .key
        .columns
        .iter()
        .map(|column| quote_identifier(column))
        .collect()
}

/// The key's columns, in its order.
fn key_columns(table: &SourceTable) -> Result<Vec<&SourceColumn>, PollError> {
    table
        .key
        .columns
        .iter()
        .map(|name| resolve_column(table, name))
        .collect()
}

/// Where `columns` are in a row of `table`.
fn places_of(table: &SourceTable, columns: &[&SourceColumn]) -> Vec<usize> {
    columns
        .iter()
        .filter_map(|column| table.columns.iter().position(|other| other.id == column.id))
        .collect()
}

fn qualified(database: &str, table: &str) -> String {
    format!("{}.{}", quote_identifier(database), quote_identifier(table))
}

/// The `WHERE` clause and parameters that continue a key-ordered walk of a
/// source table after `last_key`, each in the order of `columns`, or nothing
/// for the first page.
fn keyset_condition(
    columns: &[String],
    last_key: Option<&[MysqlValue]>,
) -> (String, Vec<MysqlValue>) {
    let Some(key) = last_key else {
        return (String::new(), Vec::new());
    };
    let placeholders = vec!["?"; columns.len()];
    let comparison = if columns.len() == 1 {
        format!("{} > ?", columns[0])
    } else {
        format!("({}) > ({})", columns.join(","), placeholders.join(","))
    };
    (format!(" WHERE {comparison}"), key.to_vec())
}

/// Key-ordered projected rows of a replica range, a bounded chunk at a
/// time. The store declines to stream a small range whose rows need
/// visibility resolution and expects the caller to read it whole; that
/// case is a single chunk here, so every reconciliation pass reads a range
/// the same way whether it lives in segments or in the memtable.
enum ProjectedChunks {
    Stream(Box<pintail_store::ProjectedScanStream>),
    Whole(Option<Vec<Vec<Value>>>),
}

impl ProjectedChunks {
    fn open(
        snapshot: &pintail_store::TableSnapshot,
        start: &PrimaryKey,
        end: &PrimaryKey,
        column_ids: &[u32],
    ) -> Result<Self, PollError> {
        if let Some(stream) = snapshot.scan_projected_range_stream(start, end, column_ids)? {
            return Ok(Self::Stream(Box::new(stream)));
        }
        let scan = snapshot.scan_projected_range(start, end, column_ids)?;
        Ok(Self::Whole(Some(
            scan.into_rows()
                .into_iter()
                .map(pintail_store::ProjectedRow::into_values)
                .collect(),
        )))
    }

    fn next(&mut self) -> Result<Option<Vec<Vec<Value>>>, PollError> {
        match self {
            Self::Stream(stream) => Ok(stream
                .next_chunk(RECONCILE_SCAN_MEMORY)?
                .map(pintail_store::ProjectedValueChunk::into_rows)),
            Self::Whole(rows) => Ok(rows.take()),
        }
    }
}

/// Memory a reconciliation lets one streamed replica chunk hold.
const RECONCILE_SCAN_MEMORY: usize = 64 * 1024 * 1024;

/// Tombstones every visible replica row the source no longer holds, found
/// by streaming the replica's keys in order and asking the source about
/// each batch of them. Returns the count after ingesting.
async fn tombstone_absent_keys(
    connection: &mut Conn,
    source_database: &str,
    target: &mut PollTarget,
    snapshot: &pintail_store::TableSnapshot,
    version: u64,
    before_repair: &mut BeforeRepair<'_>,
) -> Result<usize, PollError> {
    let Some((first, last)) = snapshot.key_bounds() else {
        return Ok(0);
    };
    let key_columns = target.source.key.columns.clone();
    let column_ids = column_ids_named(snapshot, &target.source.name, &key_columns)?;
    let mut chunks = ProjectedChunks::open(snapshot, &first, &last, &column_ids)?;
    let positions = (0..key_columns.len()).collect::<Vec<_>>();
    let mut count = 0;
    while let Some(rows) = chunks.next()? {
        let keys = rows
            .iter()
            .filter_map(|values| key_at(values, &positions))
            .collect::<Vec<_>>();
        // The rows still at the source are written again as they are, which
        // is no repair.
        let (_, tombstoned) = repair_candidates(
            connection,
            source_database,
            target,
            snapshot,
            &keys,
            version,
            None,
            before_repair,
            true,
        )
        .await?;
        count += tombstoned;
    }
    Ok(count)
}

/// Tombstones for every visible replica row whose key `source_keys` lacks,
/// found by streaming the replica in key order within a memory bound rather
/// than materializing it.
fn tombstones_absent_from(
    snapshot: &pintail_store::TableSnapshot,
    source: &SourceTable,
    source_keys: &BTreeSet<PrimaryKey>,
    version: u64,
) -> Result<Vec<StoredRow>, PollError> {
    let mut tombstones = Vec::new();
    let Some((first, last)) = snapshot.key_bounds() else {
        return Ok(tombstones);
    };
    let column_ids = column_ids_of(snapshot);
    let mut chunks = ProjectedChunks::open(snapshot, &first, &last, &column_ids)?;
    while let Some(rows) = chunks.next()? {
        for values in rows {
            let key = physical_key(source, &values)?;
            if !source_keys.contains(&key) {
                tombstones.push(StoredRow::new(key, values, version, true));
            }
        }
    }
    Ok(tombstones)
}

/// Every key the source has.
async fn fetch_source_keys(
    connection: &mut Conn,
    database: &str,
    table: &SourceTable,
    chunk_rows: usize,
) -> Result<BTreeSet<PrimaryKey>, PollError> {
    let columns = key_columns(table)?;
    let places = (0..columns.len()).collect::<Vec<_>>();
    let walk = SourceWalk::open(connection, database, table, columns).await?;
    let mut output = BTreeSet::new();
    let mut last_key: Option<Vec<MysqlValue>> = None;
    loop {
        let select = key_projection(table);
        let rows = walk
            .page(connection, &select, last_key.as_deref(), None, chunk_rows)
            .await?;
        let fetched = rows.len();
        for row in rows {
            last_key = Some(walk.place(&row, &places, places.len()));
            output.insert(decode_key(table, row)?);
        }
        if fetched < chunk_rows {
            break;
        }
    }
    Ok(output)
}

/// A walk of a source table that goes by how the source declares the columns
/// now, and not as they were probed, and ends with an error where they are
/// declared anew under it: one page would then go on in another order than the
/// last one had, and pass over rows.
struct SourceWalk {
    database: String,
    table: String,
    columns: Vec<SourceColumn>,
    declared: Vec<Declared>,
}

/// A column's name and what its order depends on: its type, its collation,
/// and the labels it may have.
type Declared = (String, String, Option<String>, Option<String>);

impl SourceWalk {
    async fn open(
        connection: &mut Conn,
        database: &str,
        table: &SourceTable,
        columns: Vec<&SourceColumn>,
    ) -> Result<Self, PollError> {
        let mut walk = Self {
            database: database.to_owned(),
            table: table.name.clone(),
            columns: columns.into_iter().cloned().collect(),
            declared: Vec::new(),
        };
        // Whatever the probe said they are: any of them can be one of labels
        // by now.
        walk.declared = walk.declared_now(connection).await?;
        for column in &mut walk.columns {
            if let Some((_, kind, ..)) = walk
                .declared
                .iter()
                .find(|(name, ..)| name.eq_ignore_ascii_case(&column.name))
            {
                column.mysql_data_type.clone_from(kind);
            }
        }
        Ok(walk)
    }

    /// Whether the columns are of the types they were probed with.
    fn as_probed(&self, table: &SourceTable) -> bool {
        self.columns.iter().all(|column| {
            let mut probed = table.columns.iter();
            probed.any(|probed| {
                probed.id == column.id
                    && probed
                        .mysql_data_type
                        .eq_ignore_ascii_case(&column.mysql_data_type)
            })
        })
    }

    /// Ends the walk where the columns are declared in another way by now.
    /// Asked in one transaction with a page, which keeps the source from
    /// changing them in between.
    async fn still<C: Queryable>(&self, connection: &mut C) -> Result<(), PollError> {
        if self.declared_now(connection).await? == self.declared {
            return Ok(());
        }
        Err(PollError::Decode(format!(
            "the source changed the key of {} while it was read",
            self.table
        )))
    }

    async fn declared_now<C: Queryable>(
        &self,
        connection: &mut C,
    ) -> Result<Vec<Declared>, PollError> {
        let mut declared: Vec<Declared> = connection
            .exec(
                "SELECT COLUMN_NAME, DATA_TYPE, COLLATION_NAME, \
                        IF(DATA_TYPE IN ('enum', 'set'), COLUMN_TYPE, NULL) \
                 FROM information_schema.COLUMNS \
                 WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? ORDER BY ORDINAL_POSITION",
                (&self.database, &self.table),
            )
            .await?;
        declared.retain(|(name, ..)| {
            let mut columns = self.columns.iter();
            columns.any(|column| column.name.eq_ignore_ascii_case(name))
        });
        Ok(declared)
    }

    fn walk(&self) -> Walk<'_> {
        Walk::new(self.columns.iter().collect())
    }

    /// See [`Walk::place`].
    fn place(&self, row: &Row, places: &[usize], width: usize) -> Vec<MysqlValue> {
        self.walk().place(row, places, width)
    }

    /// See [`Walk::page`].
    async fn page(
        &self,
        connection: &mut Conn,
        select: &str,
        last: Option<&[MysqlValue]>,
        first: Option<Seek>,
        rows: usize,
    ) -> Result<Vec<Row>, PollError> {
        let (walk, table) = (self.walk(), qualified(&self.database, &self.table));
        let mut transaction = connection.start_transaction(TxOpts::default()).await?;
        let page = walk
            .page(&mut transaction, select, &table, last, first, rows)
            .await?;
        self.still(&mut transaction).await?;
        transaction.commit().await?;
        Ok(page)
    }
}

fn unique_collision_keys(target: &PollTarget) -> Result<BTreeSet<PrimaryKey>, PollError> {
    if target.source.unique_keys.is_empty() {
        return Ok(BTreeSet::new());
    }
    let rows = target.store.snapshot().scan()?;
    let mut collisions = BTreeSet::new();
    for unique in &target.source.unique_keys {
        let indices = unique
            .iter()
            .map(|column| {
                target
                    .source
                    .columns
                    .iter()
                    .position(|candidate| candidate.name.eq_ignore_ascii_case(column))
                    .ok_or_else(|| {
                        PollError::Decode(format!(
                            "{} unique column {column} is absent",
                            target.source.name
                        ))
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut seen = BTreeMap::<Vec<String>, PrimaryKey>::new();
        for row in &rows {
            let key = indices
                .iter()
                .map(|index| format!("{:?}", row.values()[*index]))
                .collect::<Vec<_>>();
            if let Some(previous) = seen.insert(key, row.key().clone()) {
                collisions.insert(previous);
                collisions.insert(row.key().clone());
            }
        }
    }
    Ok(collisions)
}

async fn repair_unique_collisions(
    connection: &mut Conn,
    database: &str,
    target: &mut PollTarget,
    collisions: &BTreeSet<PrimaryKey>,
    version: u64,
) -> Result<usize, PollError> {
    if collisions.is_empty() {
        return Ok(0);
    }
    let current = target
        .store
        .snapshot()
        .scan()?
        .into_iter()
        .map(|row| (row.key().clone(), row))
        .collect::<BTreeMap<_, _>>();
    let condition = target
        .source
        .key
        .columns
        .iter()
        .map(|column| format!("{} <=> ?", quote_identifier(column)))
        .collect::<Vec<_>>()
        .join(" AND ");
    let sql = format!(
        "SELECT 1 FROM {}.{} WHERE {condition} LIMIT 1",
        quote_identifier(database),
        quote_identifier(&target.source.name)
    );
    let mut absent = Vec::new();
    for key in collisions {
        let parameters = key
            .parts()
            .iter()
            .map(key_part_mysql_value)
            .collect::<Vec<_>>();
        let exists: Option<u8> = connection
            .exec_first(&sql, Params::Positional(parameters))
            .await?;
        if exists.is_none() {
            absent.push(key);
        }
    }
    let present = rows_read_alike(
        connection,
        database,
        &target.source,
        &absent,
        false,
        version,
    )
    .await?;
    let mut tombstones = Vec::new();
    for key in absent {
        if !present.contains_key(key)
            && let Some(row) = current.get(key)
        {
            tombstones.push(StoredRow::new(
                key.clone(),
                row.values().to_vec(),
                version,
                true,
            ));
        }
    }
    let repaired = tombstones.len();
    target.store.ingest(tombstones)?;
    Ok(repaired)
}

fn key_part_mysql_value(part: &pintail_types::KeyPart) -> MysqlValue {
    match part {
        pintail_types::KeyPart::Int64(value) => MysqlValue::Int(*value),
        pintail_types::KeyPart::UInt64(value) => MysqlValue::UInt(*value),
        pintail_types::KeyPart::Utf8(value) => MysqlValue::Bytes(value.as_bytes().to_vec()),
        pintail_types::KeyPart::Binary(value) => MysqlValue::Bytes(value.clone()),
    }
}

/// The rows from `from` on, in the order of the cursor and then the key. Each
/// page begins after the last row of the one before, wherever the rows
/// between them went: a row that is changed meanwhile moves to the end and is
/// read there, once more if it was read already.
///
/// Rows can move there faster than they are read. The walk stops a page past
/// the `count` rows the table had, and then says which cursor it came to:
/// what it has not read has that one or a later one.
async fn fetch_from_cursor(
    connection: &mut Conn,
    database: &str,
    table: &SourceTable,
    cursor: &SourceColumn,
    from: Option<MysqlValue>,
    chunk_rows: usize,
    count: u64,
) -> Result<(Vec<Row>, Option<CursorValue>), PollError> {
    let mut columns = vec![cursor];
    for key in key_columns(table)? {
        if key.id != cursor.id {
            columns.push(key);
        }
    }
    let places = places_of(table, &columns);
    let walk = SourceWalk::open(connection, database, table, columns).await?;
    let select = source_projection(table);
    let mut first = from.map(|from| {
        let condition = format!("{} >= ?", quote_identifier(&cursor.name));
        (condition, vec![from])
    });
    let mut last: Option<Vec<MysqlValue>> = None;
    let enough = usize::try_from(count)
        .unwrap_or(usize::MAX)
        .saturating_add(chunk_rows);
    let mut output = Vec::new();
    loop {
        let rows = walk
            .page(
                connection,
                &select,
                last.as_deref(),
                first.take(),
                chunk_rows,
            )
            .await?;
        let fetched = rows.len();
        output.extend(rows);
        let Some(row) = output.last().filter(|_| fetched == chunk_rows) else {
            return Ok((output, None));
        };
        let place = walk.place(row, &places, table.columns.len());
        if output.len() > enough {
            let reached = place.into_iter().next().unwrap_or(MysqlValue::NULL);
            return Ok((output, Some(reached.into())));
        }
        last = Some(place);
    }
}

#[allow(clippy::too_many_arguments)]
async fn fetch_rows_page<C: Queryable>(
    connection: &mut C,
    database: &str,
    table: &SourceTable,
    condition: &str,
    parameters: Vec<MysqlValue>,
    order: &str,
    chunk_rows: usize,
    offset: usize,
) -> Result<Vec<Row>, PollError> {
    let sql = format!(
        "SELECT {} FROM {}.{}{}{} LIMIT {} OFFSET {}",
        source_projection(table),
        quote_identifier(database),
        quote_identifier(&table.name),
        condition,
        order,
        chunk_rows,
        offset
    );
    connection
        .exec(sql, Params::Positional(parameters))
        .await
        .map_err(PollError::Mysql)
}

fn poll_order(table: &SourceTable) -> String {
    if table.key.columns.is_empty() {
        String::new()
    } else {
        format!(" ORDER BY {}", quoted_key(table).join(","))
    }
}

fn soft_delete_value(value: &Value) -> bool {
    !matches!(
        value,
        Value::Null | Value::Boolean(false) | Value::Int64(0) | Value::UInt64(0)
    )
}

fn option_for_table<'a>(options: &'a BTreeMap<String, String>, table: &str) -> Option<&'a str> {
    options
        .iter()
        .find(|(name, _)| same_in_any_case(name, table))
        .map(|(_, value)| value.as_str())
}

fn contains_case_insensitive(values: &BTreeSet<String>, expected: &str) -> bool {
    values.iter().any(|value| same_in_any_case(value, expected))
}

#[cfg(test)]
mod tests {
    use super::{
        HeldRows, PollOptions, PollStrategy, PollTarget, contains_case_insensitive,
        soft_delete_value,
    };
    use pintail_probe::{SourceColumn, SourceKey, SourceTable};
    use pintail_store::{StoreOptions, TableStore};
    use pintail_types::{DataType, KeyMode, KeyPart, PrimaryKey, StoredRow, Value};

    /// Of rows that are alike as many are kept as the source has, and the
    /// others are the ones left.
    #[test]
    fn each_row_of_the_source_keeps_one_that_is_held() {
        let directory = tempfile::tempdir().expect("directory");
        let table = note_table();
        let mut store = TableStore::open(
            directory.path(),
            table.table_schema().expect("schema"),
            StoreOptions::default(),
        )
        .expect("store");
        let note = |text: &str| vec![Value::Utf8(text.to_owned())];
        // Far apart: a table that was filled anew many times.
        let rows = [(1, "a"), (2, "b"), (3, "a"), (90_000, "a"), (200_000, "c")];
        let rows = rows.map(|(id, text)| {
            let key = PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key");
            StoredRow::new(key, note(text), 1, false)
        });
        store.ingest_cdc(rows.to_vec()).expect("rows");
        store.flush().expect("flush");
        let mut held = HeldRows::read(&store.snapshot()).expect("read");
        let kept = ["a", "a", "c", "c", "d"].map(|text| held.keep(&note(text)));
        assert_eq!(kept, [true, true, true, false, false]);
        let mut left = held.left().collect::<Vec<_>>();
        left.sort_unstable();
        assert_eq!(left, [2, 90_000]);
    }

    /// The change stream numbers a row by its place in the log, which is
    /// millions past the one before it and more in the next file.
    #[test]
    fn rows_that_are_far_apart_are_read_once() {
        let directory = tempfile::tempdir().expect("directory");
        let table = note_table();
        let mut store = TableStore::open(
            directory.path(),
            table.table_schema().expect("schema"),
            StoreOptions::default(),
        )
        .expect("store");
        let copied = 0..120_000_u64;
        let by_transaction = (10_000..10_500_u64).map(|gno| gno << 24);
        let by_place =
            (3..5_u64).flat_map(|file| [(file << 48) | (157 << 16), (file << 48) | (900 << 16)]);
        let ids = copied
            .chain(by_transaction)
            .chain(by_place)
            .collect::<Vec<_>>();
        let rows = ids.iter().map(|id| {
            let key = PrimaryKey::new(vec![KeyPart::UInt64(*id)]).expect("key");
            StoredRow::new(key, vec![Value::Utf8(id.to_string())], 1, false)
        });
        store.bulk_ingest_snapshot(rows.collect()).expect("rows");
        let held = HeldRows::read(&store.snapshot()).expect("read");
        assert!(held.blocks < 80, "{} blocks", held.blocks);
        let mut left = held.left().collect::<Vec<_>>();
        left.sort_unstable();
        assert_eq!(left, ids);
    }

    /// Each block is read once, whatever it holds: one of the first size is
    /// 24 MB, one of the second 100 KB for each of its rows.
    #[test]
    fn wide_rows_are_read_a_block_at_a_time() {
        for (bytes, rows, most) in [(1_500, 40_000_u64, 3), (100_000, 400, 10)] {
            let directory = tempfile::tempdir().expect("directory");
            let mut store = TableStore::open(
                directory.path(),
                note_table().table_schema().expect("schema"),
                StoreOptions::default(),
            )
            .expect("store");
            let row = |id| {
                let key = PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key");
                let note = format!("{id} {}", "x".repeat(bytes));
                StoredRow::new(key, vec![Value::Utf8(note)], 1, false)
            };
            store
                .bulk_ingest_snapshot((0..rows).map(row).collect())
                .expect("rows");
            let held = HeldRows::read(&store.snapshot()).expect("read");
            assert!(
                held.blocks <= most,
                "{} blocks were read for {rows} rows of {bytes} bytes",
                held.blocks
            );
            assert_eq!(held.left().count() as u64, rows);
        }
    }

    fn note_table() -> SourceTable {
        SourceTable {
            name: "audit_log".to_owned(),
            engine: Some("InnoDB".to_owned()),
            estimated_rows: Some(1),
            rows_are_exact: false,
            columns: vec![SourceColumn {
                id: 1,
                name: "note".to_owned(),
                mysql_data_type: "varchar".to_owned(),
                mysql_column_type: "varchar(128)".to_owned(),
                pintail_type: DataType::Utf8,
                nullable: false,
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
            }],
            key: SourceKey {
                mode: KeyMode::AppendRowId,
                index_name: None,
                columns: Vec::new(),
            },
            unique_keys: Vec::new(),
            requires_reconciliation: false,
            foreign_keys: Vec::new(),
            secondary_indexes: Vec::new(),
            warnings: Vec::new(),
            source_column_count: 0,
        }
    }

    /// A store of [`note_table`] whose newest row is at `version`.
    fn store_at(directory: &std::path::Path, version: u64) -> TableStore {
        let mut store = TableStore::open(
            directory,
            note_table().table_schema().expect("schema"),
            StoreOptions::default(),
        )
        .expect("open store");
        store
            .ingest_cdc(vec![StoredRow::new(
                PrimaryKey::new(vec![KeyPart::UInt64(1)]).expect("key"),
                vec![Value::Utf8("note".to_owned())],
                version,
                false,
            )])
            .expect("ingest");
        store
    }

    #[test]
    fn a_cycle_after_a_failed_one_writes_above_the_rows_it_left() {
        let directory = tempfile::tempdir().expect("temp store directory");
        // The failed cycle stored rows at 8.
        let store = store_at(directory.path(), 8);
        assert_eq!(super::next_poll_version(7, &store).unwrap(), 9);
        assert_eq!(super::next_poll_version(8, &store).unwrap(), 9);
        assert_eq!(super::next_poll_version(11, &store).unwrap(), 12);
    }

    /// The rows a failed cycle left in the log are not known to be on disk
    /// after a restart, and are once made durable.
    #[test]
    fn rows_an_earlier_cycle_left_in_the_log_are_made_durable() {
        let directory = tempfile::tempdir().expect("temp store directory");
        drop(store_at(directory.path(), 8));
        let mut store = TableStore::open(
            directory.path(),
            note_table().table_schema().expect("schema"),
            StoreOptions::default(),
        )
        .expect("reopen");
        assert!(store.has_unsynced_rows());
        super::make_durable(&mut store).expect("sync");
        assert!(!store.has_unsynced_rows());
    }

    /// A repair above what the control plane can hold is recorded all the
    /// same, and the next one is still written above it.
    #[test]
    fn a_repair_above_the_recorded_versions_is_recorded() {
        let directory = tempfile::tempdir().expect("temp store directory");
        let newest = 32_768 << 48;
        let store = store_at(&directory.path().join("table"), newest);
        let version = super::repair_version(&store.snapshot(), &store, 7).expect("version");
        assert_eq!(version, newest + 1);
        let mut metadata =
            pintail_meta::MetaStore::open(&directory.path().join("meta.db")).expect("metadata");
        let now = "2026-07-30T00:00:00Z";
        metadata
            .upsert_database("db-1", "shop", b"secret", now)
            .expect("database");
        metadata
            .upsert_snapshot_table("db-1", "audit_log", None, None)
            .expect("table");
        let later = "2026-07-30T00:10:00Z";
        for (version, now) in [(9, now), (version, later)] {
            metadata
                .commit_cdc_reconciliation(
                    "db-1",
                    "audit_log",
                    1,
                    super::recorded_version(version),
                    now,
                )
                .expect("recorded");
        }
        let recorded = metadata
            .poll_state("db-1", "audit_log")
            .expect("state")
            .expect("recorded state")
            .version;
        assert_eq!(recorded, 9);
        // The rest of the bookkeeping is there: the table is not due again.
        assert_eq!(
            metadata.tables("db-1").expect("tables")[0]
                .last_reconcile_at
                .as_deref(),
            Some(later)
        );
        assert_eq!(
            super::repair_version(&store.snapshot(), &store, recorded).expect("version"),
            newest + 1
        );
    }

    /// A row read twice in one cycle, changed and changed back in between:
    /// the second read is written although the replica holds that value.
    #[test]
    fn the_later_of_two_reads_of_a_row_is_written() {
        let row = |body: &str| {
            StoredRow::new(
                PrimaryKey::new(vec![KeyPart::UInt64(1)]).expect("key"),
                vec![Value::Utf8(body.to_owned())],
                2,
                false,
            )
        };
        let read = |reads: &[(&str, bool)], stored: Option<&str>| {
            let stored = stored.map(row);
            let mut changes = super::ReadChanges::default();
            for (body, deleted) in reads {
                changes.read(row(body), *deleted, stored.as_ref());
            }
            changes
                .rows
                .iter()
                .map(|row| (row.values()[0].clone(), row.is_deleted()))
                .collect::<Vec<_>>()
        };
        let text = |body: &str| Value::Utf8(body.to_owned());
        assert!(read(&[("a", false), ("a", false)], Some("a")).is_empty());
        assert_eq!(
            read(&[("b", false), ("a", false)], Some("a")),
            [(text("b"), false), (text("a"), false)]
        );
        // Marked deleted after a first read of a row the replica lacks.
        assert_eq!(
            read(&[("b", false), ("b", true)], None),
            [(text("b"), false), (text("b"), true)]
        );
        assert!(read(&[("b", true)], None).is_empty());
    }

    #[test]
    fn rows_above_the_poll_versions_are_found_before_a_cycle_writes() {
        let last = u64::try_from(i64::MAX).expect("positive");
        for (newest, beyond) in [(last - 1, false), (last, true), (32_768 << 48, true)] {
            let directory = tempfile::tempdir().expect("temp store directory");
            let store = store_at(directory.path(), newest);
            assert_eq!(super::next_poll_version(0, &store).is_err(), beyond);
            let target = PollTarget::new(note_table(), store).expect("target");
            assert_eq!(target.is_beyond_poll_versions(), beyond, "{newest}");
        }
    }

    #[test]
    fn poll_target_accepts_stores_at_evolved_schema_versions() {
        let source = note_table();
        let directory = tempfile::tempdir().expect("temp store directory");
        let mut store = TableStore::open(
            directory.path(),
            source.table_schema().expect("schema"),
            StoreOptions::default(),
        )
        .expect("open store");
        // A live TRUNCATE or ALTER advances the durable schema version while
        // keeping the column layout; polling must still accept the store.
        store
            .evolve_schema(source.table_schema_with_version(2).expect("schema v2"))
            .expect("evolve schema");
        let target = PollTarget::new(source.clone(), store).expect("evolved store is accepted");
        let mut renamed = source;
        renamed.columns[0].name = "message".to_owned();
        renamed.key.columns = Vec::new();
        let Err(error) = PollTarget::new(renamed, target.into_store()) else {
            panic!("drifted column layout must be rejected");
        };
        assert!(error.to_string().contains("does not match"));
    }

    #[test]
    fn soft_delete_and_case_insensitive_options_are_deterministic() {
        assert!(!soft_delete_value(&Value::Null));
        assert!(!soft_delete_value(&Value::UInt64(0)));
        assert!(soft_delete_value(&Value::UInt64(1)));
        let options = PollOptions {
            reconcile_tables: ["Events".to_owned()].into_iter().collect(),
            ..PollOptions::default()
        };
        assert!(contains_case_insensitive(
            &options.reconcile_tables,
            "events"
        ));
        assert_eq!(PollStrategy::Cursor, PollStrategy::Cursor);
    }
}
