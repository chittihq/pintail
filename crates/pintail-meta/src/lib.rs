//! Pintail's SQLite-backed control plane.
//!
//! This crate stores configuration and replication metadata only. Analytical
//! row data belongs exclusively to `pintail-store`.

// Engine code reports through its result, its counters or the log; a line
// printed to the terminal is a leftover from debugging. The few traces an
// operator asks for by environment variable carry their own allowance.
#![cfg_attr(
    not(test),
    deny(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)
)]
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, Transaction, types::ValueRef};

mod backup;
mod control;
mod fences;
mod maintenance;

pub use backup::{
    BackupConfigRecord, BackupRecord, NewBackup, NewBackupConfig, RestoredCheckpoint,
    RestoredDatabase, RestoredSchemaVersion, RestoredTable,
};
pub use control::{
    ApiKeyRecord, AuditEventRecord, DatabaseRecord, DatabaseUpdate, DlqRecord, GoogleAdmission,
    InviteRecord, NewApiKey, NewAuditEvent, NewInvite, SyncRunRecord, TableRecord, UserRecord,
    WorkspaceMemberRecord, WorkspaceRecord,
};
pub use fences::{
    CopyMark, DoubtedServer, LogPlace, Owed, PlaceRead, PolledSource, SPELLINGS_REASON,
    SnapshotFence, SourceMark,
};
pub use maintenance::AgePrune;

const CURRENT_SCHEMA_VERSION: u32 = 26;

/// The change-capture decoder generation a table copy completed by this
/// binary records (`tables.copy_generation`).
///
/// Raise it when a decoding fix means rows a stream applied under an
/// earlier binary may be stored wrong while copied rows are right: every
/// table copied before the raise then reads as a candidate for a resync
/// until it is copied again.
///
/// 1: a negative signed `MEDIUMINT` keeps its sign, and a `BINARY(n)` value
/// keeps its trailing zero bytes.
/// 2: the copy itself reads its source in UTC and utf8mb4, whatever the
/// server's own defaults are.
/// 3: the copy goes from page to page of an ENUM or a SET key in the order the
/// source has.
pub const COPY_GENERATION: u32 = 3;

/// Counts the commits this process's stores have made: see
/// [`write_generation`].
static WRITE_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Frames a write-ahead log reaches before it is checkpointed, `SQLite`'s
/// own default.
const WAL_CHECKPOINT_FRAMES: std::ffi::c_int = 1000;

/// A number that moves whenever a [`MetaStore`] in this process commits a
/// write, to any metadata file, that changes more than the store's journal
/// rows.
///
/// It moves twice per commit: once as the commit begins, and once more
/// after it has been published to other connections (in write-ahead-log
/// mode, which every store this crate creates is in). So a reader that
/// takes this number, then reads the store, holds what it read against the
/// number it took: if a commit had been published before the number was
/// taken the read saw it, and one published later moves the number. For a
/// process that is the only writer of its metadata store, an unmoved number
/// therefore means unchanged rows, with no file to inspect. It says nothing
/// about what another process wrote.
///
/// The journal rows are the ones that record what happened and that
/// nothing decides by: an audit event, a sync run's start and finish, the
/// time an API key was last used. A commit that wrote only those - one of
/// the [`MetaStore`] methods that says so - leaves the number where it was,
/// so a request that is audited, and a run that is started or finished, do
/// not make every reader of the configuration read it again. The state a
/// replication cycle writes back when it ends is not a journal row, and
/// still moves it once a cycle.
#[must_use]
pub fn write_generation() -> u64 {
    WRITE_GENERATION.load(std::sync::atomic::Ordering::Acquire)
}

thread_local! {
    /// Set on a thread while it runs a statement that writes only journal
    /// rows; the commit hooks, which run on that thread, read it.
    static JOURNAL_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Journal-only commits this process has made: what the generation was
/// spared.
static JOURNAL_COMMITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many commits this process made that wrote only journal rows and so
/// left [`write_generation`] where it was.
#[must_use]
pub fn journal_commits() -> u64 {
    JOURNAL_COMMITS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether `error` is the store refusing a write because another
/// connection held its lock past the busy timeout: a failure of the moment
/// that every row would meet alike, as opposed to one row's own fault.
#[must_use]
pub fn is_lock_contention(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error_code)
            .is_some_and(|code| {
                matches!(
                    code,
                    rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                )
            })
    })
}

/// How long a statement waits for another connection's lock before it fails
/// with "database is locked".
const LOCK_WAIT: Duration = Duration::from_secs(5);

/// How often a waiting statement asks for the lock again.
const LOCK_POLL: Duration = Duration::from_millis(1);

/// Waits for another connection's lock, asking again at one steady pace.
///
/// `SQLite`'s own busy timeout asks after 1, 2, 5, 10 milliseconds and so on,
/// and from a quarter of a second in only every hundred. Under many writers
/// that turns the queue around: whoever came last asks most often and takes
/// the lock, while the statement that has waited longest sleeps through one
/// free moment after another, until it fails on a store that was committing
/// thousands of writes a second all along. Asking at one pace gives every
/// waiter the same chance at each release, and the limit is then met only
/// when the lock really is held for that long.
fn wait_for_lock(refusals: i32) -> bool {
    thread_local! {
        /// When this thread's statement was first refused. A connection
        /// waits on the thread that runs it, one statement at a time.
        static SINCE: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
    }
    let now = Instant::now();
    if refusals == 0 {
        SINCE.set(Some(now));
    }
    let since = SINCE.get().unwrap_or(now);
    if now.duration_since(since) >= LOCK_WAIT {
        return false;
    }
    std::thread::sleep(LOCK_POLL);
    true
}

fn count_write() {
    if JOURNAL_ONLY.get() {
        return;
    }
    WRITE_GENERATION.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}

/// After a commit has reached the write-ahead log and been published.
///
/// Registering a log hook replaces `SQLite`'s own, which is what
/// checkpoints the log once it passes a thousand frames; this one does the
/// same, the same way, after counting the commit. A checkpoint that cannot
/// run now - a reader is in the way - is left for a later commit, as
/// `SQLite`'s does.
// The signature a log hook is registered with.
#[allow(clippy::unnecessary_wraps)]
fn after_logged_commit(
    wal: &rusqlite::hooks::Wal,
    frames: std::ffi::c_int,
) -> rusqlite::Result<()> {
    count_write();
    if frames >= WAL_CHECKPOINT_FRAMES {
        let _ = wal.checkpoint();
    }
    Ok(())
}

/// Makes every commit on `connection` move [`write_generation`].
fn count_commits(connection: &Connection) {
    connection.commit_hook(Some(|| {
        if JOURNAL_ONLY.get() {
            JOURNAL_COMMITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        count_write();
        // Never turns a commit into a rollback.
        false
    }));
    connection.wal_hook(Some(after_logged_commit));
}

/// An initialized Pintail control-plane database.
pub struct MetaStore {
    connection: HeldConnection,
}

/// Connections left open by stores that were dropped, for the next store
/// opened on the same file.
///
/// A request opens the control plane two or three times - to authorize the
/// caller, to load the database it names - and each open made a new
/// connection, which reads and parses the whole schema before its first
/// statement: most of a millisecond, several times the read it was opened
/// for. A connection handed back here has done that once.
///
/// A connection is reused only for the file it was opened on, told by the
/// file's device and inode: a database restored or replaced under the same
/// path is a different file, and is opened, checked and migrated afresh.
/// A few are kept, so a burst of requests does not leave a descriptor open
/// per thread it ran on.
static IDLE_CONNECTIONS: Mutex<Vec<(PathBuf, FileIdentity, Connection)>> = Mutex::new(Vec::new());

/// Idle connections kept across every file.
const MAX_IDLE_CONNECTIONS: usize = 4;

/// What tells one file from another that took its path: device and inode.
type FileIdentity = (u64, u64);

#[cfg(unix)]
fn file_identity(path: &Path) -> Option<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.dev(), metadata.ino()))
}

/// Without an identity no connection is kept: every open is a new one.
#[cfg(not(unix))]
fn file_identity(_path: &Path) -> Option<FileIdentity> {
    None
}

/// Takes an idle connection to the file at `path`, closing any kept for a
/// file that no longer holds that path.
fn take_idle_connection(path: &Path, identity: FileIdentity) -> Option<Connection> {
    let mut idle = IDLE_CONNECTIONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    idle.retain(|(held, held_identity, _)| held != path || *held_identity == identity);
    let position = idle.iter().position(|(held, _, _)| held == path)?;
    Some(idle.swap_remove(position).2)
}

/// A store's connection, handed back for reuse when the store is dropped.
struct HeldConnection {
    connection: Option<Connection>,
    /// The file the connection is open on; `None` keeps it from reuse.
    home: Option<(PathBuf, FileIdentity)>,
}

impl std::ops::Deref for HeldConnection {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        self.connection
            .as_ref()
            .expect("a store holds its connection until it is dropped")
    }
}

impl std::ops::DerefMut for HeldConnection {
    fn deref_mut(&mut self) -> &mut Connection {
        self.connection
            .as_mut()
            .expect("a store holds its connection until it is dropped")
    }
}

impl Drop for HeldConnection {
    fn drop(&mut self) {
        let (Some(connection), Some((path, identity))) = (self.connection.take(), self.home.take())
        else {
            return;
        };
        // A connection dropped inside a transaction closes, which rolls
        // the transaction back; only one at rest is worth keeping.
        if !connection.is_autocommit() {
            return;
        }
        let mut idle = IDLE_CONNECTIONS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if idle.len() < MAX_IDLE_CONNECTIONS {
            idle.push((path, identity, connection));
        }
    }
}

/// A durable setting returned from an insert-if-absent operation.
#[derive(Debug, Eq, PartialEq)]
pub struct StoredSetting {
    value: String,
    inserted: bool,
}

/// Durable state of one source snapshot chunk.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SnapshotChunkStatus {
    /// Planned but not started.
    Pending,
    /// Currently being read and published.
    Running,
    /// Segment publication and metadata checkpoint both completed.
    Completed,
    /// The most recent attempt failed.
    Error,
}

impl SnapshotChunkStatus {
    fn parse(value: &str) -> Result<Self> {
        match value {
            "pending" => Ok(Self::Pending),
            "running" => Ok(Self::Running),
            "completed" => Ok(Self::Completed),
            "error" => Ok(Self::Error),
            other => bail!("unknown snapshot chunk status {other}"),
        }
    }
}

/// Persisted snapshot chunk progress.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnapshotChunkRecord {
    /// Stable chunk identifier.
    pub chunk_id: String,
    /// Serialized exclusive lower key bound.
    pub lo_key_json: Option<String>,
    /// Serialized inclusive upper key bound.
    pub hi_key_json: Option<String>,
    /// Durable execution state.
    pub status: SnapshotChunkStatus,
    /// Rows published by the completed chunk.
    pub rows: u64,
}

/// Source position that owns the snapshot-to-stream handoff.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnapshotCheckpointRecord {
    /// `gtid`, `filepos`, or `polling`.
    pub kind: String,
    /// Executed GTID set for GTID-capable sources.
    pub gtid_set: Option<String>,
    /// Binlog file captured with a GTID or file/position source.
    pub binlog_file: Option<String>,
    /// Binlog byte offset captured with a GTID or file/position source.
    pub binlog_pos: Option<u64>,
}

/// Durable polling position and cheap-probe token for one table.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PollStateRecord {
    /// Selected source cursor, absent for checksum-only tables.
    pub cursor_column: Option<String>,
    /// Serialized inclusive cursor boundary.
    pub cursor_json: Option<String>,
    /// Serialized row-count/MAX cheap-probe token.
    pub source_token_json: Option<String>,
    /// Source row count observed by the latest completed cycle.
    pub source_count: u64,
    /// Monotonic row version assigned to the latest completed poll cycle.
    pub version: u64,
    /// Last completed full primary-key reconciliation.
    pub last_reconcile_at: Option<String>,
}

/// Values committed after one polling WAL boundary.
pub struct PollStateUpdate<'a> {
    /// Selected source cursor, absent for checksum-only tables.
    pub cursor_column: Option<&'a str>,
    /// Serialized inclusive cursor boundary.
    pub cursor_json: Option<&'a str>,
    /// Serialized row-count/MAX cheap-probe token.
    pub source_token_json: Option<&'a str>,
    /// Source row count observed in this cycle.
    pub source_count: u64,
    /// Monotonic row version used by this cycle.
    pub version: u64,
    /// Whether this cycle completed a full delete reconciliation.
    pub reconciled: bool,
}

/// Persisted source/replica fingerprints for one polling chunk.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PollChunkStateRecord {
    /// Stable zero-based chunk identifier.
    pub chunk_id: String,
    /// Rows represented by the source aggregate.
    pub source_count: u64,
    /// Source-side aggregate checksum.
    pub source_checksum: String,
    /// Replica-side normalized checksum after the completed cycle.
    pub replica_checksum: String,
}

/// Values committed for one checksum chunk.
pub struct PollChunkStateUpdate<'a> {
    /// Stable zero-based chunk identifier.
    pub chunk_id: &'a str,
    /// Rows represented by the source aggregate.
    pub source_count: u64,
    /// Source-side aggregate checksum.
    pub source_checksum: &'a str,
    /// Replica-side normalized checksum after the completed cycle.
    pub replica_checksum: &'a str,
}

/// One persisted source-table schema generation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SchemaHistoryRecord {
    /// Monotonic table schema generation.
    pub version: u32,
    /// Source DDL that produced this generation, when available.
    pub ddl_text: Option<String>,
    /// Serialized probed source columns.
    pub columns_json: String,
    /// Time at which the generation was applied or quarantined.
    pub applied_at: String,
}

impl StoredSetting {
    /// Returns the durable value, whether newly inserted or previously stored.
    #[must_use]
    pub fn value(&self) -> &str {
        &self.value
    }

    /// Returns whether this call inserted the value.
    #[must_use]
    pub fn was_inserted(&self) -> bool {
        self.inserted
    }
}

/// Serializes schema migration across the connections of one process.
static MIGRATING: Mutex<()> = Mutex::new(());

/// One parent key queued for a flagged child table's cascade pass.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CascadeKeyRecord {
    /// The flagged child table whose rows may reference the key.
    pub child: String,
    /// The parent table the key belongs to.
    pub parent: String,
    /// The parent's primary key, as JSON. Empty asks for a full compare
    /// of the child instead: its parent changed in ways no key list names.
    pub key_json: String,
}

/// What a child table's cascade queue holds.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CascadePending {
    /// The last queue position read; a completed pass consumes through it.
    pub through: i64,
    /// The queue outgrew its cap, or a parent whose key is part of the
    /// child's was recopied: the child must be compared in full.
    pub full: bool,
    /// A parent was recopied, so the child is owed a sweep.
    pub sweep: bool,
    /// (parent table, key JSON) pairs, oldest first, possibly repeated.
    pub keys: Vec<(String, String)>,
}

/// Why a table is retired that the source answered it does not have, as
/// opposed to one a `DROP` in its log took away.
pub const SOURCE_LACKS_TABLE: &str = "the source no longer has this table";

/// The rows of `tables` that the name `?2` in the database `?1` means: the
/// one spelled so, and those in other letters unless the source has told a
/// probe that they are other tables. Every statement about one table finds
/// its row by this.
pub(crate) const NAMED: &str = "name = ?2 COLLATE NOCASE AND (name = ?2 OR COALESCE((\
     SELECT CASE WHEN json_valid(probe_json) \
       THEN json_extract(probe_json, '$.variables.lower_case_table_names') END \
     FROM databases WHERE id = ?1), '') != '0')";

/// A stored probe around the note of when it was read, which `pintail-cdc`
/// keeps behind the report: each later look at the source moves that, whether
/// it found anything new or not. Inside a string of the report its quotes
/// would be escaped.
fn without_when_it_was_read(probe: &[u8]) -> (&[u8], &[u8]) {
    const NOTE: &[u8] = b",\"read\":{\"process\":\"";
    let Some(at) = probe.windows(NOTE.len()).rposition(|part| part == NOTE) else {
        return (probe, &[]);
    };
    let end = probe[at..].iter().position(|byte| *byte == b'}');
    (&probe[..at], end.map_or(&[], |end| &probe[at + end + 1..]))
}

/// The name of the row that `name` means (see [`NAMED`]), its own spelling
/// first, or `name` itself where there is none. What is kept beside a row
/// refers to it by this.
fn stored_name(connection: &rusqlite::Connection, database_id: &str, name: &str) -> Result<String> {
    let stored = connection
        .query_row(
            &format!(
                "SELECT name FROM tables WHERE db_id = ?1 AND {NAMED} \
                 ORDER BY name = ?2 DESC LIMIT 1"
            ),
            (database_id, name),
            |row| row.get(0),
        )
        .optional()
        .with_context(|| format!("failed to look up the row of {database_id}.{name}"))?;
    Ok(stored.unwrap_or_else(|| name.to_owned()))
}

/// [`MetaStore::follow_name`], in the caller's transaction.
fn follow_name(
    connection: &rusqlite::Connection,
    database_id: &str,
    name: &str,
    now: &str,
) -> Result<()> {
    connection
        .execute(
            &format!(
                "UPDATE tables SET last_error = ?3 \
             WHERE db_id = ?1 AND {NAMED} AND orphaned_at IS NOT NULL"
            ),
            (database_id, name, SOURCE_LACKS_TABLE),
        )
        .with_context(|| format!("failed to follow the name {database_id}.{name}"))?;
    connection
        .execute(
            &format!(
                "INSERT INTO tables (db_id, name, state, schema_version, orphaned_at, last_error, \
               copy_complete, copy_pending) \
             SELECT ?1, ?2, 'excluded', 1, ?4, ?3, 0, 1 WHERE NOT EXISTS (\
               SELECT 1 FROM tables WHERE db_id = ?1 AND {NAMED})"
            ),
            (database_id, name, SOURCE_LACKS_TABLE, now),
        )
        .with_context(|| format!("failed to note the followed name {database_id}.{name}"))?;
    Ok(())
}

/// A checkpoint as one comparable string.
fn checkpoint_text(checkpoint: &SnapshotCheckpointRecord) -> String {
    format!(
        "{} {}:{} {}",
        checkpoint.kind,
        checkpoint.binlog_file.as_deref().unwrap_or(""),
        checkpoint.binlog_pos.unwrap_or(0),
        checkpoint.gtid_set.as_deref().unwrap_or("")
    )
}

/// A fact kept beside a table's schema generation, in the settings table so
/// that a release which does not know it opens the metadata as before and
/// simply leaves it stale; see [`MetaStore::generation_mark`].
///
/// # The rule every reader and writer keeps
///
/// **When a mark counts.** Only on the table's latest generation (the stamp
/// names it), only while `schema_marks_followed:<db>` equals the database's
/// checkpoint, and - for a table default read from the source after a copy
/// or at a stream's start - only for statements past the log end it
/// carries, read by a stream whose own connection answered as the server
/// that end names, from a log of the same base name.
///
/// **Who writes one.** The stream, in the checkpoint transaction of the
/// statement that establishes it, together with the followed record;
/// a generation it writes carries the marks on from the one before. A copy,
/// and the stream at the start of a pass for a table without a mark, read
/// the default from the source, then the log end, and write the mark with
/// that end - after [`MetaStore::follow_generation_marks`], which first
/// drops every mark not followed to the checkpoint. Nothing else writes one.
///
/// **Who drops one.** A copy forgets the marks of the table it copies; a
/// stream that starts at a checkpoint its marks did not follow - another
/// release moved it, or the followed record is missing - drops all of the
/// database's; a pass that finds a default's end on another server or log
/// drops that default, for every table, paused and blocked ones too; a
/// RENAME drops a default that does not count at the rename's own position,
/// since it was read under names the rename has not yet changed;
/// a copy found lying past a default's end - made by a release that
/// records no default - drops that default; a statement that sets the default in a way not read
/// leaves it absent; a generation written without it leaves it stale, which
/// reads as absent.
///
/// **Absent is always safe for the table default:** a text column a
/// statement declares without a character set is then not judged, and the
/// table is copied; the next pass marks it again. The statement position is
/// dropped only where no statement can be read again under it - a copy, or
/// a stream another release ran.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GenerationMark {
    /// The source position of the statement that made the generation.
    StatementPosition,
    /// The table's default character set as of the generation.
    TableCharset,
}

impl GenerationMark {
    /// The settings key of this mark for one table. Table names are
    /// compared without case, so the key holds the lower-cased name.
    #[must_use]
    pub fn key(self, database_id: &str, table_name: &str) -> String {
        let kind = match self {
            Self::StatementPosition => "schema_statement_position",
            Self::TableCharset => "schema_table_charset",
        };
        format!(
            "{kind}:{database_id}:{}",
            pintail_types::in_any_case(table_name)
        )
    }
}

/// Queued in place of a key by [`MetaStore::queue_cascade_sweep`]. No key is
/// written this way, and a version that does not know it skips it.
const CASCADE_SWEEP: &str = "sweep";

/// Queued in place of a key by [`MetaStore::hold_cascades`], before the place
/// in the source's log it names. A key is JSON and never begins this way; a
/// version that does not know it skips it.
const CASCADE_HOLD: &str = "after ";

/// A child table that no cascade pass may touch before the stream has passed
/// a place in the source's log.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CascadeHold {
    seq: i64,
    /// The child table.
    pub child: String,
    /// The place, as whoever holds the child wrote it.
    pub place: String,
}

/// Queued keys one child table may hold before its queue is replaced by a
/// full compare: a mass delete of parents is cheaper to repair by reading
/// the child than by looking up a million parents one batch at a time.
const CASCADE_QUEUE_CAP: i64 = 1_000_000;

/// Appends `cascade_keys` to their children's queues inside `transaction`,
/// collapsing a queue that passes the cap into one full-compare marker.
fn queue_cascade_keys(
    transaction: &Transaction<'_>,
    database_id: &str,
    cascade_keys: &[CascadeKeyRecord],
) -> Result<()> {
    if cascade_keys.is_empty() {
        return Ok(());
    }
    let mut children = BTreeSet::new();
    {
        let mut insert = transaction
            .prepare_cached(
                "INSERT INTO cascade_pending (db_id, child, parent, key_json) \
                 SELECT ?1, ?2, ?3, NULLIF(?4, '') WHERE NOT EXISTS (\
                   SELECT 1 FROM cascade_pending \
                   WHERE db_id = ?1 AND child = ?2 AND key_json IS NULL)",
            )
            .context("failed to prepare the cascade key queue")?;
        for record in cascade_keys {
            insert
                .execute((database_id, &record.child, &record.parent, &record.key_json))
                .context("failed to queue a cascade key")?;
            children.insert(record.child.as_str());
        }
    }
    for child in children {
        let queued: i64 = transaction
            .query_row(
                "SELECT COUNT(*) FROM cascade_pending WHERE db_id = ?1 AND child = ?2",
                (database_id, child),
                |row| row.get(0),
            )
            .context("failed to count queued cascade keys")?;
        if queued > CASCADE_QUEUE_CAP {
            transaction
                .execute(
                    "DELETE FROM cascade_pending WHERE db_id = ?1 AND child = ?2 \
                       AND (key_json IS NULL OR key_json NOT LIKE ?3 || '%')",
                    (database_id, child, CASCADE_HOLD),
                )
                .context("failed to collapse a cascade queue")?;
            transaction
                .execute(
                    "INSERT INTO cascade_pending (db_id, child, parent, key_json) \
                     VALUES (?1, ?2, '', NULL)",
                    (database_id, child),
                )
                .context("failed to mark a cascade queue for a full compare")?;
        }
    }
    Ok(())
}

/// Of the database `?1`: every table waits for its copy. Whatever reached the
/// source then mirrors nothing, and the database is not live.
pub(crate) const NO_WHOLE_TABLE: &str = "\
    EXISTS (SELECT 1 FROM tables WHERE db_id = ?1 AND state = 'needs_resync') \
    AND NOT EXISTS (SELECT 1 FROM tables \
      WHERE db_id = ?1 AND state != 'excluded' AND copy_complete = 1)";

/// Clears the cascade queue of `child`, or of every table of the database:
/// its rows are gone, or are being copied anew.
pub(crate) fn clear_cascade_queue(
    connection: &Connection,
    database_id: &str,
    child: Option<&str>,
) -> Result<()> {
    connection
        .execute(
            "DELETE FROM cascade_pending \
             WHERE db_id = ?1 AND (?2 IS NULL OR child = ?2 COLLATE NOCASE)",
            (database_id, child),
        )
        .with_context(|| format!("failed to clear the cascade queue of {database_id}"))?;
    Ok(())
}

/// The row versions a CDC apply is writing past the durable checkpoint.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CdcApplyIntent {
    /// The highest row version stored when the checkpoint was taken.
    pub floor: u64,
    /// The highest row version the apply writes.
    pub highest: u64,
    /// The checkpoint the apply starts from: its binlog file.
    pub binlog_file: String,
    /// The checkpoint the apply starts from: its position in that file.
    pub binlog_pos: u64,
}

/// What a table rename stores beside the moved rows.
#[derive(Clone, Copy)]
pub struct TableRename<'a> {
    /// Names the source statement and which of its renames this is.
    pub step: &'a str,
    /// The source as probed after the statement: the inventory a later run
    /// opens its tables from, which must know the new name from now on. Made
    /// in the transaction, from the names before the rename.
    pub probe_json: &'a dyn Fn() -> Result<String>,
    /// The statement gives the old name to another table, which is followed
    /// too: [`MetaStore::follow_name`], in the same transaction.
    pub old_name_followed: bool,
    /// Whether the source tells two names apart that differ only in case. A
    /// row in other letters is then of another table, and stays.
    pub tells_case_apart: bool,
    /// When.
    pub now: &'a str,
}

/// How a table stood before it was set aside for the time of its rename.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableStanding {
    state: String,
    last_error: Option<String>,
    copy_complete: bool,
    copy_pending: bool,
}

fn table_rename_key(database_id: &str) -> String {
    format!("cdc_table_rename:{database_id}")
}

fn cdc_apply_intent_key(database_id: &str) -> String {
    format!("cdc.apply_intent.{database_id}")
}

fn encode_cdc_apply_intent(intent: &CdcApplyIntent) -> String {
    format!(
        "{}:{}:{}:{}",
        intent.floor, intent.highest, intent.binlog_pos, intent.binlog_file
    )
}

fn cdc_version_carry_key(database_id: &str) -> String {
    format!("cdc.version_carry.{database_id}")
}

impl MetaStore {
    /// Opens a control-plane database and applies all pending migrations.
    ///
    /// # Errors
    ///
    /// Returns an error when `SQLite` cannot open or configure the database, or
    /// when a migration cannot be applied atomically.
    pub fn open(path: &Path) -> Result<Self> {
        prepare_private_database_file(path)?;
        let path = path
            .canonicalize()
            .with_context(|| format!("failed to resolve metadata database {}", path.display()))?;
        let identity = file_identity(&path);
        // A kept connection is configured already. The version is read on
        // it all the same: the file it is open on may have been set back
        // by another connection since, and a file behind the current
        // schema is migrated on a connection of its own, as it always was.
        let read_version = |connection: &Connection| -> Result<u32> {
            connection
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .context("failed to read metadata schema version")
        };
        let kept = identity
            .and_then(|identity| take_idle_connection(&path, identity))
            .map(|connection| read_version(&connection).map(|version| (connection, version)))
            .transpose()?
            .filter(|(_, version)| *version >= CURRENT_SCHEMA_VERSION);
        let (mut connection, version) = if let Some(kept) = kept {
            kept
        } else {
            let mut connection = Connection::open(&path)
                .with_context(|| format!("failed to open metadata database {}", path.display()))?;
            connection
                .busy_handler(Some(wait_for_lock))
                .context("failed to configure the SQLite lock wait")?;
            // Every transaction takes the write lock when it begins. A
            // deferred one starts as a reader and asks for the lock at its
            // first write; if another connection committed in between, its
            // snapshot is stale and SQLite refuses the upgrade at once with
            // "database is locked" - the busy timeout never applies to that
            // case. Most transactions here read a row and then write by it
            // while the replication cycle, the audit writer and request
            // handlers write the same file from their own connections, so
            // any of them could fail that way. Beginning with the lock makes
            // a contended transaction wait its turn instead.
            connection.set_transaction_behavior(rusqlite::TransactionBehavior::Immediate);
            connection
                .pragma_update(None, "foreign_keys", true)
                .context("failed to enable SQLite foreign keys")?;
            count_commits(&connection);
            // Only a file behind the current schema needs WAL set and
            // migrations run: re-running them on every open took write
            // locks on the live file for nothing. Reading the version each
            // time, rather than remembering a file as done, still upgrades
            // one restored or replaced under the same path.
            let version = read_version(&connection)?;
            (connection, version)
        };
        // A file a newer release migrated is refused here, before anything
        // reads or writes it. Only a file behind the current schema reaches
        // `migrate`, so the check there never saw one ahead: an older
        // binary started on an upgraded directory opened the metadata as
        // if it were its own, ran, and failed later table by table.
        refuse_newer_schema(version)?;
        if version < CURRENT_SCHEMA_VERSION {
            // One opener migrates at a time. Each migration reads the
            // version and then writes inside a transaction that starts as a
            // reader, so two connections opening a fresh file together both
            // saw it behind and both ran the same migration: the second
            // failed on the first one's columns or on a write lock it could
            // not wait for, and whichever request held that connection
            // failed with it. The version is read again under the lock, so
            // the opener that waited finds the work done.
            let _migrating = MIGRATING.lock().unwrap_or_else(PoisonError::into_inner);
            connection
                .pragma_update(None, "journal_mode", "WAL")
                .context("failed to enable SQLite WAL mode")?;
            migrate(&mut connection)?;
        }
        Ok(Self {
            connection: HeldConnection {
                connection: Some(connection),
                home: identity.map(|identity| (path, identity)),
            },
        })
    }

    /// Runs one autocommitted statement that writes only journal rows, so
    /// its commit leaves [`write_generation`] where it was.
    ///
    /// Inside a transaction the caller opened on this connection the
    /// statement commits nothing by itself, and the transaction's own
    /// commit is counted like any other.
    pub(crate) fn journal_write<T>(
        &self,
        write: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        /// Clears the mark however the statement ends.
        struct Unmark;
        impl Drop for Unmark {
            fn drop(&mut self) {
                JOURNAL_ONLY.set(false);
            }
        }
        if !self.connection.is_autocommit() {
            return write(&self.connection);
        }
        JOURNAL_ONLY.set(true);
        let _unmark = Unmark;
        write(&self.connection)
    }

    /// Returns the schema version applied to this database.
    ///
    /// # Errors
    ///
    /// Returns an error when `SQLite` cannot read the schema version pragma.
    pub fn schema_version(&self) -> Result<u32> {
        self.connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .context("failed to read metadata schema version")
    }

    /// Reads one setting value, when present.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings table cannot be queried.
    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        self.connection
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()
            .with_context(|| format!("failed to read metadata setting {key}"))
    }

    /// A signature of every metadata row a replica load reads: the database
    /// row, its table rows and their schema history, minus the bookkeeping
    /// columns that change without changing what a query sees. Two equal
    /// signatures mean the metadata gives a cached replica no reason to
    /// reload; the tables' own files decide the rest. Audit records, API-key
    /// touches, sessions and every other table are outside it by
    /// construction, which is the point: they used to move the metadata
    /// store's file stamp on every request and evict every warm replica.
    ///
    /// # Errors
    ///
    /// Returns an error when the rows cannot be read.
    pub fn replica_signature(&self, database_id: &str) -> Result<u64> {
        const EXCLUDED_COLUMNS: &[&str] = &[
            "updated_at",
            "mysql_dsn_encrypted",
            "rows_synced",
            "last_reconcile_at",
            "last_error",
        ];
        const QUERIES: &[&str] = &[
            "SELECT * FROM databases WHERE id = ?1",
            "SELECT * FROM tables WHERE db_id = ?1 ORDER BY name",
            "SELECT * FROM schema_history WHERE db_id = ?1 ORDER BY table_name, version",
        ];
        // FNV-1a over a self-delimiting byte stream: column name, value and
        // a row marker each contribute, so a value moving between columns
        // or rows cannot cancel out.
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        let mut feed = |bytes: &[u8]| {
            for byte in bytes {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(0x0100_0000_01b3);
            }
        };
        for sql in QUERIES {
            let mut statement = self
                .connection
                .prepare(sql)
                .context("failed to prepare the replica signature query")?;
            let names: Vec<String> = statement
                .column_names()
                .iter()
                .map(|name| (*name).to_owned())
                .collect();
            let mut rows = statement
                .query([database_id])
                .context("failed to read the replica signature rows")?;
            feed(sql.as_bytes());
            while let Some(row) = rows
                .next()
                .context("failed to step a replica signature row")?
            {
                feed(b"\x01row");
                for (index, name) in names.iter().enumerate() {
                    if EXCLUDED_COLUMNS.contains(&name.as_str()) {
                        continue;
                    }
                    feed(name.as_bytes());
                    feed(b"=");
                    match row
                        .get_ref(index)
                        .context("failed to read a replica signature column")?
                    {
                        ValueRef::Null => feed(b"\x00"),
                        ValueRef::Integer(value) => feed(&value.to_le_bytes()),
                        ValueRef::Real(value) => feed(&value.to_bits().to_le_bytes()),
                        ValueRef::Text(text) if name == "probe_json" => {
                            let (report, rest) = without_when_it_was_read(text);
                            feed(report);
                            feed(rest);
                        }
                        ValueRef::Text(text) => feed(text),
                        ValueRef::Blob(blob) => feed(blob),
                    }
                    feed(b"\x02");
                }
            }
        }
        Ok(hash)
    }

    /// Writes or replaces one setting value.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings row cannot be written.
    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.connection
            .execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                (key, value),
            )
            .with_context(|| format!("failed to write metadata setting {key}"))?;
        Ok(())
    }

    /// Deletes one setting when present.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings row cannot be removed.
    pub fn delete_setting(&self, key: &str) -> Result<()> {
        self.connection
            .execute("DELETE FROM settings WHERE key = ?1", [key])
            .with_context(|| format!("failed to delete metadata setting {key}"))?;
        Ok(())
    }

    /// Inserts a setting when absent and returns its durable value.
    ///
    /// An existing setting always wins over the supplied candidate. This
    /// supports one-time secret generation without replacing keys on restart.
    ///
    /// # Errors
    ///
    /// Returns an error when `SQLite` cannot insert or read the setting.
    pub fn get_or_insert_setting(&self, key: &str, candidate: &str) -> Result<StoredSetting> {
        let inserted = self
            .connection
            .execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2) \
                 ON CONFLICT(key) DO NOTHING",
                (key, candidate),
            )
            .with_context(|| format!("failed to initialize metadata setting {key}"))?
            == 1;
        let value = self
            .connection
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .with_context(|| format!("failed to read metadata setting {key}"))?;
        Ok(StoredSetting { value, inserted })
    }

    /// Registers or refreshes a source database for snapshot coordination.
    ///
    /// The encrypted DSN is treated as opaque control-plane data.
    ///
    /// # Errors
    ///
    /// Returns an error when the database row cannot be written.
    pub fn upsert_database(
        &self,
        id: &str,
        name: &str,
        encrypted_dsn: &[u8],
        now: &str,
    ) -> Result<()> {
        self.connection
            .execute(
                "INSERT INTO databases (\
                   id, name, mysql_dsn_encrypted, mode, effective_mode, state, \
                   created_at, updated_at\
                 ) VALUES (?1, ?2, ?3, 'auto', NULL, 'created', ?4, ?4) \
                 ON CONFLICT(id) DO UPDATE SET \
                   name = excluded.name, \
                   mysql_dsn_encrypted = excluded.mysql_dsn_encrypted, \
                   updated_at = excluded.updated_at",
                (id, name, encrypted_dsn, now),
            )
            .with_context(|| format!("failed to register source database {id}"))?;
        Ok(())
    }

    /// Creates a Pintail-owned LOCAL database: no source, no DSN, no probe,
    /// and no supervisor cycle (`docs/design/writable-mode.md`).
    ///
    /// `kind = 'local'` is the discriminator every replication path checks.
    /// The row is additionally written with `mode = 'paused'` as a backstop:
    /// supervisor eligibility already refuses a paused database, so a local
    /// database stays out of replication even if a future caller forgets the
    /// kind check.
    ///
    /// # Errors
    ///
    /// Returns an error when the database row cannot be written — including
    /// a name collision, which is a `UNIQUE` violation on `databases.name`.
    pub fn create_local_database(&self, id: &str, name: &str, now: &str) -> Result<()> {
        self.connection
            .execute(
                "INSERT INTO databases (\
                   id, name, mysql_dsn_encrypted, mode, effective_mode, state, \
                   kind, created_at, updated_at\
                 ) VALUES (?1, ?2, X'', 'paused', NULL, 'local', 'local', ?3, ?3)",
                (id, name, now),
            )
            .with_context(|| format!("failed to create local database {id}"))?;
        Ok(())
    }

    /// Whether `database_id` names a local (writable) database. A missing
    /// database answers `false`: callers turn that into their own not-found
    /// error, and no write path may treat an absent row as writable.
    ///
    /// # Errors
    ///
    /// Returns an error when the row cannot be read.
    pub fn is_local_database(&self, database_id: &str) -> Result<bool> {
        let kind: Option<String> = self
            .connection
            .query_row(
                "SELECT kind FROM databases WHERE id = ?1",
                [database_id],
                |row| row.get(0),
            )
            .optional()
            .with_context(|| format!("failed to read the kind of database {database_id}"))?;
        Ok(kind.as_deref() == Some("local"))
    }

    /// Registers a local table as `creating`, before its store directory and
    /// empty manifest exist.
    ///
    /// The catalog row lands first and flips to `ready` last, so a crash
    /// anywhere in between leaves a row recovery can identify and remove
    /// (see [`MetaStore::incomplete_local_tables`]). A table that already
    /// exists is an error rather than an upsert: `CREATE TABLE` on an
    /// existing name is `MySQL` error 1050, not a silent redefinition.
    ///
    /// # Errors
    ///
    /// Returns an error when the parent database is absent, the table
    /// already exists, or the row cannot be written.
    pub fn begin_local_table(
        &self,
        database_id: &str,
        table_name: &str,
        pk_json: &str,
    ) -> Result<()> {
        self.connection
            .execute(
                "INSERT INTO tables (db_id, name, state, pk_json, schema_version) \
                 VALUES (?1, ?2, 'creating', ?3, 1)",
                (database_id, table_name, pk_json),
            )
            .with_context(|| {
                format!("failed to register local table {database_id}.{table_name}")
            })?;
        Ok(())
    }

    /// Publishes a local table: `creating` becomes `ready` once its store
    /// directory and empty manifest are durable.
    ///
    /// # Errors
    ///
    /// Returns an error when the row cannot be updated or was not in
    /// `creating` — a table published twice, or published without being
    /// registered, is a bug rather than a retry.
    pub fn finish_local_table(&self, database_id: &str, table_name: &str) -> Result<()> {
        let updated = self
            .connection
            .execute(
                "UPDATE tables SET state = 'ready' \
                 WHERE db_id = ?1 AND name = ?2 AND state = 'creating'",
                (database_id, table_name),
            )
            .with_context(|| format!("failed to publish local table {database_id}.{table_name}"))?;
        if updated != 1 {
            bail!("local table {database_id}.{table_name} was not awaiting publication");
        }
        Ok(())
    }

    /// Local tables left mid-creation by a crash, oldest name first.
    ///
    /// # Errors
    ///
    /// Returns an error when the rows cannot be read.
    pub fn incomplete_local_tables(&self, database_id: &str) -> Result<Vec<String>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT name FROM tables \
                 WHERE db_id = ?1 AND state = 'creating' ORDER BY name",
            )
            .context("failed to prepare the incomplete local table query")?;
        let names = statement
            .query_map([database_id], |row| row.get(0))
            .context("failed to query incomplete local tables")?
            .collect::<rusqlite::Result<Vec<String>>>()
            .context("failed to decode incomplete local tables")?;
        Ok(names)
    }

    /// Removes a local table row. Recovery calls this after deleting the
    /// half-built store directory, in that order: a directory with no row is
    /// invisible, while a row with no directory fails every read.
    ///
    /// # Errors
    ///
    /// Returns an error when the row cannot be deleted.
    pub fn remove_local_table(&self, database_id: &str, table_name: &str) -> Result<()> {
        self.connection
            .execute(
                "DELETE FROM tables WHERE db_id = ?1 AND name = ?2",
                (database_id, table_name),
            )
            .with_context(|| format!("failed to remove local table {database_id}.{table_name}"))?;
        Ok(())
    }

    /// Forgets a replicated table the source no longer has: its row, and with
    /// it (by cascade) its schema history, copy chunks and polling state, plus
    /// its dead letters and snapshot fence. Sync-run history is kept. Returns
    /// the row's stored name, or `None` when no row matched.
    ///
    /// # Errors
    ///
    /// Returns an error when the control-plane transaction cannot commit.
    pub fn remove_table(&self, database_id: &str, table_name: &str) -> Result<Option<String>> {
        self.remove_table_leaving(database_id, table_name, None)
    }

    /// Notes that whatever table has `name` is followed, though none of it is
    /// here: its row waits, retired for [`SOURCE_LACKS_TABLE`], until the
    /// statement is read that says what became of it. A live row says as much
    /// already and is left alone. One retired by a `DROP` keeps its rows.
    ///
    /// # Errors
    ///
    /// Returns an error when the control-plane transaction cannot commit.
    pub fn follow_name(&self, database_id: &str, name: &str, now: &str) -> Result<()> {
        let transaction = self
            .connection
            .unchecked_transaction()
            .context("failed to begin following a name")?;
        follow_name(&transaction, database_id, name, now)?;
        transaction
            .commit()
            .context("failed to commit following a name")
    }

    /// [`Self::remove_table`] and [`Self::follow_name`] in one step: the table
    /// goes, and another one of its name is followed.
    ///
    /// # Errors
    ///
    /// Returns an error when the control-plane transaction cannot commit.
    pub fn remove_table_following_its_name(
        &self,
        database_id: &str,
        table_name: &str,
        now: &str,
    ) -> Result<Option<String>> {
        self.remove_table_leaving(database_id, table_name, Some(now))
    }

    fn remove_table_leaving(
        &self,
        database_id: &str,
        table_name: &str,
        name_followed: Option<&str>,
    ) -> Result<Option<String>> {
        let transaction = self
            .connection
            .unchecked_transaction()
            .context("failed to begin removing a table")?;
        let Some(name) = Self::superseded_name(&transaction, database_id, table_name, false)?
        else {
            return Ok(None);
        };
        transaction
            .execute(
                "DELETE FROM dlq WHERE db_id = ?1 AND table_name = ?2 COLLATE NOCASE",
                (database_id, &name),
            )
            .with_context(|| format!("failed to clear dead letters of {database_id}.{name}"))?;
        fences::remove(&transaction, database_id, &name)?;
        clear_cascade_queue(&transaction, database_id, Some(&name))?;
        transaction
            .execute(
                "DELETE FROM tables WHERE db_id = ?1 AND name = ?2",
                (database_id, &name),
            )
            .with_context(|| format!("failed to remove {database_id}.{name}"))?;
        if let Some(now) = name_followed {
            follow_name(&transaction, database_id, &name, now)?;
        }
        transaction
            .commit()
            .context("failed to commit removing a table")?;
        Ok(Some(name))
    }

    /// Assigns a database to a workspace. Set once, immediately after
    /// [`MetaStore::upsert_database`] creates the row via the HTTP API; a
    /// database never moves workspaces afterward.
    ///
    /// # Errors
    ///
    /// Returns an error when the database row cannot be updated.
    pub fn set_database_workspace(&self, id: &str, workspace_id: &str) -> Result<()> {
        self.connection
            .execute(
                "UPDATE databases SET workspace_id = ?2 WHERE id = ?1",
                (id, workspace_id),
            )
            .with_context(|| format!("failed to assign database {id} to a workspace"))?;
        Ok(())
    }

    /// Registers a table before its snapshot chunks are journaled. One that
    /// was retired is followed again: the source has it, and it is copied.
    ///
    /// # Errors
    ///
    /// Returns an error when the parent database is absent or the table row
    /// cannot be written.
    pub fn upsert_snapshot_table(
        &self,
        database_id: &str,
        table_name: &str,
        pk_json: Option<&str>,
        sort_key_json: Option<&str>,
    ) -> Result<()> {
        self.connection
            .execute(
                "INSERT INTO tables (\
                   db_id, name, state, pk_json, sort_key_json, schema_version, copy_pending\
                 ) VALUES (?1, ?2, 'snapshotting', ?3, ?4, 1, 1) \
                 ON CONFLICT(db_id, name) DO UPDATE SET \
                   state = CASE \
                     WHEN tables.state IN ('streaming', 'polling') THEN tables.state \
                     ELSE 'snapshotting' \
                   END, \
                   copy_pending = CASE WHEN tables.state IN ('streaming', 'polling') \
                     THEN tables.copy_pending ELSE 1 END, \
                   last_error = CASE WHEN tables.orphaned_at IS NULL \
                     THEN tables.last_error END, \
                   orphaned_at = NULL, \
                   pk_json = excluded.pk_json, \
                   sort_key_json = excluded.sort_key_json",
                (database_id, table_name, pk_json, sort_key_json),
            )
            .with_context(|| {
                format!("failed to register snapshot table {database_id}.{table_name}")
            })?;
        Ok(())
    }

    /// Persists the source position captured before snapshot transactions
    /// begin.
    ///
    /// Exactly one of `gtid_set` or `binlog_file`/`binlog_pos` should be
    /// populated according to `kind`.
    ///
    /// # Errors
    ///
    /// Returns an error when the checkpoint cannot be written.
    pub fn upsert_snapshot_checkpoint(
        &self,
        database_id: &str,
        kind: &str,
        gtid_set: Option<&str>,
        binlog_file: Option<&str>,
        binlog_pos: Option<u64>,
        now: &str,
    ) -> Result<()> {
        if !matches!(kind, "gtid" | "filepos") {
            bail!("snapshot checkpoint kind must be gtid or filepos");
        }
        let binlog_pos = binlog_pos
            .map(i64::try_from)
            .transpose()
            .context("binlog position exceeds i64")?;
        self.connection
            .execute(
                "INSERT INTO checkpoints (\
                   db_id, kind, gtid_set, binlog_file, binlog_pos, updated_at\
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                 ON CONFLICT(db_id) DO UPDATE SET \
                   kind = excluded.kind, gtid_set = excluded.gtid_set, \
                   binlog_file = excluded.binlog_file, \
                   binlog_pos = excluded.binlog_pos, \
                   updated_at = excluded.updated_at",
                (database_id, kind, gtid_set, binlog_file, binlog_pos, now),
            )
            .with_context(|| format!("failed to persist snapshot checkpoint for {database_id}"))?;
        Ok(())
    }

    /// Persists the first snapshot handoff position and leaves it unchanged on
    /// resume.
    ///
    /// A new full snapshot must explicitly replace or delete the checkpoint;
    /// a resumed snapshot must replay CDC from the original position so
    /// changes made while Pintail was stopped are not lost.
    ///
    /// # Errors
    ///
    /// Returns an error when the checkpoint is invalid or cannot be written.
    pub fn insert_snapshot_checkpoint_if_absent(
        &self,
        database_id: &str,
        kind: &str,
        gtid_set: Option<&str>,
        binlog_file: Option<&str>,
        binlog_pos: Option<u64>,
        now: &str,
    ) -> Result<()> {
        if !matches!(kind, "gtid" | "filepos" | "polling") {
            bail!("snapshot checkpoint kind must be gtid, filepos, or polling");
        }
        let binlog_pos = binlog_pos
            .map(i64::try_from)
            .transpose()
            .context("binlog position exceeds i64")?;
        let transaction = self
            .connection
            .unchecked_transaction()
            .context("failed to begin the first snapshot checkpoint")?;
        fences::settle_source_marks(&transaction, database_id)?;
        transaction
            .execute(
                "INSERT INTO checkpoints (\
                   db_id, kind, gtid_set, binlog_file, binlog_pos, updated_at\
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                 ON CONFLICT(db_id) DO NOTHING",
                (database_id, kind, gtid_set, binlog_file, binlog_pos, now),
            )
            .with_context(|| {
                format!("failed to initialize snapshot checkpoint for {database_id}")
            })?;
        fences::follow_source_marks(&transaction, database_id)?;
        transaction
            .commit()
            .context("failed to commit the first snapshot checkpoint")
    }

    /// When the database's replication checkpoint was last written, as an
    /// RFC 3339 time: a change-capture batch, a polling pass's table, or the
    /// copy that started either.
    ///
    /// # Errors
    ///
    /// Returns an error when the checkpoint cannot be read.
    pub fn checkpoint_updated_at(&self, database_id: &str) -> Result<Option<String>> {
        self.connection
            .query_row(
                "SELECT updated_at FROM checkpoints WHERE db_id = ?1",
                [database_id],
                |row| row.get(0),
            )
            .optional()
            .context("failed to read the checkpoint's time")
    }

    /// Returns the snapshot-to-stream handoff position, when initialized.
    ///
    /// # Errors
    ///
    /// Returns an error when the checkpoint cannot be read or decoded.
    pub fn snapshot_checkpoint(
        &self,
        database_id: &str,
    ) -> Result<Option<SnapshotCheckpointRecord>> {
        let raw = self
            .connection
            .query_row(
                "SELECT kind, gtid_set, binlog_file, binlog_pos \
                 FROM checkpoints WHERE db_id = ?1",
                [database_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                    ))
                },
            )
            .optional()
            .context("failed to read snapshot checkpoint")?;
        raw.map(|(kind, gtid_set, binlog_file, binlog_pos)| {
            let binlog_pos = binlog_pos
                .map(u64::try_from)
                .transpose()
                .context("snapshot checkpoint contains a negative binlog position")?;
            Ok(SnapshotCheckpointRecord {
                kind,
                gtid_set,
                binlog_file,
                binlog_pos,
            })
        })
        .transpose()
    }

    /// Returns one table's durable polling state.
    ///
    /// # Errors
    ///
    /// Returns an error when the row cannot be queried or contains negative
    /// counters.
    pub fn poll_state(
        &self,
        database_id: &str,
        table_name: &str,
    ) -> Result<Option<PollStateRecord>> {
        type RawPollState = (
            Option<String>,
            Option<String>,
            Option<String>,
            i64,
            i64,
            Option<String>,
        );
        let table_name = &stored_name(&self.connection, database_id, table_name)?;
        let raw: Option<RawPollState> = self
            .connection
            .query_row(
                "SELECT cursor_column, cursor_json, source_token_json, \
                        source_count, version, last_reconcile_at \
                 FROM poll_states WHERE db_id = ?1 AND table_name = ?2",
                (database_id, table_name),
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )
            .optional()
            .context("failed to read polling state")?;
        raw.map(
            |(
                cursor_column,
                cursor_json,
                source_token_json,
                source_count,
                version,
                last_reconcile_at,
            )| {
                Ok(PollStateRecord {
                    cursor_column,
                    cursor_json,
                    source_token_json,
                    source_count: u64::try_from(source_count)
                        .context("poll source count is negative")?,
                    version: u64::try_from(version).context("poll version is negative")?,
                    last_reconcile_at,
                })
            },
        )
        .transpose()
    }

    /// Returns durable checksum fingerprints for one table in chunk order.
    ///
    /// # Errors
    ///
    /// Returns an error when rows cannot be queried or contain negative
    /// counts.
    pub fn poll_chunk_states(
        &self,
        database_id: &str,
        table_name: &str,
    ) -> Result<Vec<PollChunkStateRecord>> {
        let table_name = &stored_name(&self.connection, database_id, table_name)?;
        let mut statement = self
            .connection
            .prepare(
                "SELECT chunk_id, source_count, source_checksum, replica_checksum \
                 FROM poll_chunk_states WHERE db_id = ?1 AND table_name = ?2 \
                 ORDER BY CAST(chunk_id AS INTEGER), chunk_id",
            )
            .context("failed to prepare polling chunk-state query")?;
        statement
            .query_map((database_id, table_name), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .context("failed to query polling chunk states")?
            .map(|row| {
                let (chunk_id, source_count, source_checksum, replica_checksum) =
                    row.context("failed to decode polling chunk state")?;
                Ok(PollChunkStateRecord {
                    chunk_id,
                    source_count: u64::try_from(source_count)
                        .context("poll chunk source count is negative")?,
                    source_checksum,
                    replica_checksum,
                })
            })
            .collect()
    }

    /// Commits one polling position after its table WAL is synchronized.
    ///
    /// # Errors
    ///
    /// Returns an error when counters exceed `SQLite`'s range or the
    /// control-plane transaction cannot commit.
    pub fn commit_poll_state(
        &mut self,
        database_id: &str,
        table_name: &str,
        update: &PollStateUpdate<'_>,
        now: &str,
    ) -> Result<()> {
        self.commit_poll_state_inner(database_id, table_name, update, None, now)
    }

    /// Atomically replaces checksum fingerprints and commits a polling
    /// position after the table WAL is synchronized.
    ///
    /// # Errors
    ///
    /// Returns an error when counters exceed `SQLite`'s range or the
    /// control-plane transaction cannot commit.
    pub fn commit_poll_state_with_chunks(
        &mut self,
        database_id: &str,
        table_name: &str,
        update: &PollStateUpdate<'_>,
        chunks: &[PollChunkStateUpdate<'_>],
        now: &str,
    ) -> Result<()> {
        self.commit_poll_state_inner(database_id, table_name, update, Some(chunks), now)
    }

    /// Records a CDC-side key reconciliation without changing the database's
    /// replication mode or binlog checkpoint.
    ///
    /// The caller synchronizes the table WAL before invoking this method.
    ///
    /// # Errors
    ///
    /// Returns an error when counters exceed `SQLite`'s range or the
    /// transaction cannot commit.
    pub fn commit_cdc_reconciliation(
        &mut self,
        database_id: &str,
        table_name: &str,
        source_count: u64,
        version: u64,
        now: &str,
    ) -> Result<()> {
        let source_count =
            i64::try_from(source_count).context("CDC reconciliation source count exceeds i64")?;
        let version = i64::try_from(version).context("CDC reconciliation version exceeds i64")?;
        let transaction = self
            .connection
            .transaction()
            .context("failed to begin CDC reconciliation checkpoint")?;
        let table_name = &stored_name(&transaction, database_id, table_name)?;
        transaction
            .execute(
                "INSERT INTO poll_states (\
                   db_id, table_name, source_count, version, last_reconcile_at, updated_at\
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?5) \
                 ON CONFLICT(db_id, table_name) DO UPDATE SET \
                   source_count = excluded.source_count, \
                   version = MAX(poll_states.version, excluded.version), \
                   last_reconcile_at = excluded.last_reconcile_at, \
                   updated_at = excluded.updated_at",
                (database_id, table_name, source_count, version, now),
            )
            .context("failed to persist CDC reconciliation state")?;
        transaction
            .execute(
                "UPDATE tables SET last_reconcile_at = ?3 \
                 WHERE db_id = ?1 AND name = ?2",
                (database_id, table_name, now),
            )
            .context("failed to update CDC table reconciliation time")?;
        transaction
            .commit()
            .context("failed to commit CDC reconciliation checkpoint")
    }

    fn commit_poll_state_inner(
        &mut self,
        database_id: &str,
        table_name: &str,
        update: &PollStateUpdate<'_>,
        chunks: Option<&[PollChunkStateUpdate<'_>]>,
        now: &str,
    ) -> Result<()> {
        let source_count =
            i64::try_from(update.source_count).context("poll source count exceeds i64")?;
        let version = i64::try_from(update.version).context("poll version exceeds i64")?;
        let reconcile_at = update.reconciled.then_some(now);
        let transaction = self
            .connection
            .transaction()
            .context("failed to begin polling checkpoint")?;
        let table_name = &stored_name(&transaction, database_id, table_name)?;
        if let Some(chunks) = chunks {
            transaction
                .execute(
                    "DELETE FROM poll_chunk_states WHERE db_id = ?1 AND table_name = ?2",
                    (database_id, table_name),
                )
                .context("failed to clear stale polling chunk states")?;
            for chunk in chunks {
                let chunk_count = i64::try_from(chunk.source_count)
                    .context("poll chunk source count exceeds i64")?;
                transaction
                    .execute(
                        "INSERT INTO poll_chunk_states (\
                           db_id, table_name, chunk_id, source_count, source_checksum, \
                           replica_checksum, updated_at\
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        (
                            database_id,
                            table_name,
                            chunk.chunk_id,
                            chunk_count,
                            chunk.source_checksum,
                            chunk.replica_checksum,
                            now,
                        ),
                    )
                    .context("failed to persist polling chunk state")?;
            }
        }
        transaction
            .execute(
                "INSERT INTO poll_states (\
                   db_id, table_name, cursor_column, cursor_json, source_token_json, \
                   source_count, version, last_reconcile_at, updated_at\
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
                 ON CONFLICT(db_id, table_name) DO UPDATE SET \
                   cursor_column = excluded.cursor_column, \
                   cursor_json = excluded.cursor_json, \
                   source_token_json = excluded.source_token_json, \
                   source_count = excluded.source_count, \
                   version = excluded.version, \
                   last_reconcile_at = COALESCE(\
                     excluded.last_reconcile_at, poll_states.last_reconcile_at\
                   ), \
                   updated_at = excluded.updated_at",
                (
                    database_id,
                    table_name,
                    update.cursor_column,
                    update.cursor_json,
                    update.source_token_json,
                    source_count,
                    version,
                    reconcile_at,
                    now,
                ),
            )
            .context("failed to persist polling state")?;
        transaction
            .execute(
                "INSERT INTO checkpoints (db_id, kind, poll_cursors_json, updated_at) \
                 VALUES (?1, 'polling', '{}', ?2) \
                 ON CONFLICT(db_id) DO UPDATE SET \
                   kind = 'polling', gtid_set = NULL, binlog_file = NULL, \
                   binlog_pos = NULL, poll_cursors_json = '{}', \
                   updated_at = excluded.updated_at",
                (database_id, now),
            )
            .context("failed to persist polling database checkpoint")?;
        transaction
            .execute(
                "UPDATE tables SET state = 'polling', last_error = NULL, \
                   last_reconcile_at = COALESCE(?3, last_reconcile_at) \
                 WHERE db_id = ?1 AND name = ?2",
                (database_id, table_name, reconcile_at),
            )
            .context("failed to mark table polling")?;
        // A checkpoint commit is not entitled to overwrite a mode switch
        // that landed while the cycle ran: an in-flight poll pass finishing
        // after an operator's polling-to-cdc switch wrote 'polling' back
        // and every later cycle read it and re-wrote it - the database
        // polled forever under mode cdc. The supervisor's completion write
        // carries this guard already; the checkpoint path is the one that
        // actually fired (three fast-cadence e2e runs in four).
        transaction
            .execute(
                "UPDATE databases SET state = 'polling', effective_mode = 'polling', \
                   updated_at = ?2 WHERE id = ?1 AND mode IN ('polling', 'auto')",
                (database_id, now),
            )
            .context("failed to mark database polling")?;
        pintail_failpoint::hit("meta.before_commit")?;
        transaction
            .commit()
            .context("failed to commit polling checkpoint")
    }

    /// Commits a CDC source checkpoint after every touched WAL has been
    /// synchronized.
    ///
    /// # Errors
    ///
    /// Returns an error when the position is invalid or the control-plane
    /// transaction cannot commit.
    pub fn commit_cdc_checkpoint(
        &mut self,
        database_id: &str,
        checkpoint: &SnapshotCheckpointRecord,
        touched_tables: &[String],
        now: &str,
    ) -> Result<()> {
        self.commit_cdc_checkpoint_carrying(database_id, checkpoint, touched_tables, now, None)
    }

    /// Commits a CDC source checkpoint together with the version carry the
    /// stream holds at that position, when the carry moved.
    ///
    /// A transaction with more row mutations than one version slot numbers
    /// runs on into the slots after it, and every later transaction is
    /// numbered that many slots further on. The count is part of where the
    /// stream is: a replay from this checkpoint has to number its
    /// transactions exactly as the first pass did, so it is stored in the
    /// transaction that stores the position.
    ///
    /// # Errors
    ///
    /// Returns an error when the position is invalid or the control-plane
    /// transaction cannot commit.
    pub fn commit_cdc_checkpoint_carrying(
        &mut self,
        database_id: &str,
        checkpoint: &SnapshotCheckpointRecord,
        touched_tables: &[String],
        now: &str,
        version_carry: Option<u64>,
    ) -> Result<()> {
        self.commit_cdc_checkpoint_leaving(
            database_id,
            checkpoint,
            touched_tables,
            now,
            version_carry,
            None,
        )
    }

    /// Commits a CDC source checkpoint and, in the same transaction, either
    /// clears the apply intent or replaces it with `unfinished`.
    ///
    /// A checkpoint normally covers every row the apply it ends wrote. A
    /// stream that resumed after a crash, though, is replaying rows the dead
    /// process already stored, and a checkpoint part-way through that replay
    /// still leaves stored rows above it. `unfinished` names them against
    /// the new checkpoint, so a process killed after this commit resumes
    /// from it as a replay too.
    ///
    /// # Errors
    ///
    /// Returns an error when the position is invalid or the control-plane
    /// transaction cannot commit.
    pub fn commit_cdc_checkpoint_leaving(
        &mut self,
        database_id: &str,
        checkpoint: &SnapshotCheckpointRecord,
        touched_tables: &[String],
        now: &str,
        version_carry: Option<u64>,
        unfinished: Option<&CdcApplyIntent>,
    ) -> Result<()> {
        self.commit_cdc_checkpoint_recording(
            database_id,
            checkpoint,
            touched_tables,
            now,
            version_carry,
            unfinished,
            &[],
            &[],
        )
    }

    /// [`Self::commit_cdc_checkpoint_leaving`] that also queues the parent
    /// keys the stored events deleted or moved for the cascade pass of the
    /// child tables that reference them. They are queued in the checkpoint's
    /// own transaction: a crash before it replays the events and queues them
    /// again, and none is lost after it.
    ///
    /// # Errors
    ///
    /// Returns an error when the position is invalid or the control-plane
    /// transaction cannot commit.
    #[allow(clippy::too_many_arguments)]
    pub fn commit_cdc_checkpoint_recording(
        &mut self,
        database_id: &str,
        checkpoint: &SnapshotCheckpointRecord,
        touched_tables: &[String],
        now: &str,
        version_carry: Option<u64>,
        unfinished: Option<&CdcApplyIntent>,
        cascade_keys: &[CascadeKeyRecord],
        settings: &[(String, String)],
    ) -> Result<()> {
        if !matches!(checkpoint.kind.as_str(), "gtid" | "filepos") {
            bail!("CDC checkpoint kind must be gtid or filepos");
        }
        let binlog_pos = checkpoint
            .binlog_pos
            .map(i64::try_from)
            .transpose()
            .context("binlog position exceeds i64")?;
        let transaction = self
            .connection
            .transaction()
            .context("failed to begin CDC checkpoint")?;
        fences::settle_source_marks(&transaction, database_id)?;
        transaction
            .execute(
                "INSERT INTO checkpoints (\
                   db_id, kind, gtid_set, binlog_file, binlog_pos, updated_at\
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                 ON CONFLICT(db_id) DO UPDATE SET \
                   kind = excluded.kind, gtid_set = excluded.gtid_set, \
                   binlog_file = excluded.binlog_file, \
                   binlog_pos = excluded.binlog_pos, \
                   updated_at = excluded.updated_at",
                (
                    database_id,
                    &checkpoint.kind,
                    checkpoint.gtid_set.as_deref(),
                    checkpoint.binlog_file.as_deref(),
                    binlog_pos,
                    now,
                ),
            )
            .context("failed to persist CDC checkpoint")?;
        fences::follow_source_marks(&transaction, database_id)?;
        // Facts the statements behind this checkpoint established, written
        // with it: a crash before the commit leaves both as they were.
        for (key, value) in settings {
            transaction
                .execute(
                    "INSERT INTO settings (key, value) VALUES (?1, ?2) \
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    (key, value),
                )
                .context("failed to write a setting with the CDC checkpoint")?;
        }
        for table_name in touched_tables {
            transaction
                .execute(
                    "UPDATE tables SET state = 'streaming', last_error = NULL \
                     WHERE db_id = ?1 AND name = ?2 AND state != 'needs_resync'",
                    (database_id, table_name),
                )
                .with_context(|| format!("failed to mark {database_id}.{table_name} streaming"))?;
        }
        // Mirror of the polling checkpoint's guard: a CDC checkpoint that
        // lands after a cdc-to-polling switch must not flip the mode back.
        transaction
            .execute(
                &format!(
                    "UPDATE databases SET effective_mode = 'cdc', updated_at = ?2, \
                       state = CASE WHEN {NO_WHOLE_TABLE} THEN 'error' ELSE 'streaming' END \
                     WHERE id = ?1 AND mode IN ('cdc', 'auto')"
                ),
                (database_id, now),
            )
            .context("failed to mark database streaming")?;
        // The rows this checkpoint covers are no longer an unfinished apply;
        // rows stored past it by an earlier process still are.
        if let Some(intent) = unfinished {
            transaction
                .execute(
                    "INSERT INTO settings (key, value) VALUES (?1, ?2) \
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    (
                        cdc_apply_intent_key(database_id),
                        encode_cdc_apply_intent(intent),
                    ),
                )
                .context("failed to carry the CDC apply intent")?;
        } else {
            transaction
                .execute(
                    "DELETE FROM settings WHERE key = ?1",
                    [cdc_apply_intent_key(database_id)],
                )
                .context("failed to clear the CDC apply intent")?;
        }
        if let Some(carry) = version_carry {
            transaction
                .execute(
                    "INSERT INTO settings (key, value) VALUES (?1, ?2) \
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    (cdc_version_carry_key(database_id), carry.to_string()),
                )
                .context("failed to persist the CDC version carry")?;
        }
        queue_cascade_keys(&transaction, database_id, cascade_keys)?;
        pintail_failpoint::hit("meta.before_commit")?;
        transaction
            .commit()
            .context("failed to commit CDC checkpoint")
    }

    /// Queues parent keys for the cascade pass of their child tables, outside
    /// a CDC checkpoint: the keys a cascade pass itself repaired in a table
    /// that is in turn the parent of another flagged table.
    ///
    /// # Errors
    ///
    /// Returns an error when the keys cannot be stored.
    pub fn queue_cascade_keys(
        &mut self,
        database_id: &str,
        cascade_keys: &[CascadeKeyRecord],
    ) -> Result<()> {
        if cascade_keys.is_empty() {
            return Ok(());
        }
        let transaction = self
            .connection
            .transaction()
            .context("failed to begin queueing cascade keys")?;
        queue_cascade_keys(&transaction, database_id, cascade_keys)?;
        transaction
            .commit()
            .context("failed to commit queued cascade keys")
    }

    /// Queues a sweep of `children`, whose parent `parent` was recopied: the
    /// copy left out the rows the source had deleted and no key was queued
    /// for them, so the children that went with them may still be here.
    ///
    /// # Errors
    ///
    /// Returns an error when the sweep cannot be stored.
    pub fn queue_cascade_sweep(
        &mut self,
        database_id: &str,
        parent: &str,
        children: Vec<String>,
    ) -> Result<()> {
        let sweeps = children
            .into_iter()
            .map(|child| CascadeKeyRecord {
                child,
                parent: parent.to_owned(),
                key_json: CASCADE_SWEEP.to_owned(),
            })
            .collect::<Vec<_>>();
        self.queue_cascade_keys(database_id, &sweeps)
    }

    /// Queues a full compare of `children`, whose parent `parent` was
    /// recopied, where a sweep would not find what the recopy hid.
    ///
    /// # Errors
    ///
    /// Returns an error when the marker cannot be stored.
    pub fn queue_cascade_compare(
        &mut self,
        database_id: &str,
        parent: &str,
        children: Vec<String>,
    ) -> Result<()> {
        let markers = children
            .into_iter()
            .map(|child| CascadeKeyRecord {
                child,
                parent: parent.to_owned(),
                key_json: String::new(),
            })
            .collect::<Vec<_>>();
        self.queue_cascade_keys(database_id, &markers)
    }

    /// Forgets what is queued for `child`, whose rows were just copied with
    /// everything the queue would have repaired.
    ///
    /// # Errors
    ///
    /// Returns an error when the queue cannot be cleared.
    pub fn clear_cascade_queue(&self, database_id: &str, child: &str) -> Result<()> {
        clear_cascade_queue(&self.connection, database_id, Some(child))
    }

    /// Keeps every cascade pass away from `children` until the stream has
    /// passed `place`, where their parent `parent` was copied. The copy is
    /// ahead of the stream: what a pass repaired now, an older change of the
    /// child could overwrite, and the parent's own change that would call for
    /// another pass is among those the stream skips.
    ///
    /// The hold is an entry of the child's queue, so the child counts as
    /// awaiting its repair, and it goes with the queue.
    ///
    /// # Errors
    ///
    /// Returns an error when a hold cannot be stored.
    pub fn hold_cascades(
        &self,
        database_id: &str,
        parent: &str,
        children: &[String],
        place: &str,
    ) -> Result<()> {
        for child in children {
            self.connection
                .execute(
                    "INSERT INTO cascade_pending (db_id, child, parent, key_json) \
                     VALUES (?1, ?2, ?3, ?4 || ?5)",
                    (database_id, child, parent, CASCADE_HOLD, place),
                )
                .with_context(|| format!("failed to hold {database_id}.{child}"))?;
        }
        Ok(())
    }

    /// The holds of [`Self::hold_cascades`] still in place.
    ///
    /// # Errors
    ///
    /// Returns an error when the queues cannot be read.
    pub fn cascade_holds(&self, database_id: &str) -> Result<Vec<CascadeHold>> {
        self.connection
            .prepare(
                "SELECT seq, child, substr(key_json, length(?2) + 1) FROM cascade_pending \
                 WHERE db_id = ?1 AND key_json LIKE ?2 || '%' ORDER BY seq",
            )
            .context("failed to prepare the held cascades")?
            .query_map((database_id, CASCADE_HOLD), |row| {
                Ok(CascadeHold {
                    seq: row.get(0)?,
                    child: row.get(1)?,
                    place: row.get(2)?,
                })
            })
            .context("failed to read the held cascades")?
            .collect::<rusqlite::Result<_>>()
            .context("failed to read a held cascade")
    }

    /// Ends `hold`, whose place the stream has passed.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot be deleted.
    pub fn release_cascade_hold(&self, hold: &CascadeHold) -> Result<()> {
        self.connection
            .execute("DELETE FROM cascade_pending WHERE seq = ?1", [hold.seq])
            .context("failed to release a held cascade")?;
        Ok(())
    }

    /// The tables with parent keys still queued for their cascade pass: the
    /// source has changed or deleted rows of theirs that the mirror still
    /// serves as they were.
    ///
    /// # Errors
    ///
    /// Returns an error when the queues cannot be read.
    pub fn tables_awaiting_cascade(&self, database_id: &str) -> Result<BTreeSet<String>> {
        self.connection
            .prepare(
                "SELECT name FROM tables WHERE db_id = ?1 AND EXISTS (\
                   SELECT 1 FROM cascade_pending \
                   WHERE db_id = ?1 AND child = tables.name)",
            )
            .context("failed to prepare the pending cascade tables")?
            .query_map([database_id], |row| row.get(0))
            .context("failed to read the pending cascade tables")?
            .collect::<rusqlite::Result<_>>()
            .context("failed to read a pending cascade table")
    }

    /// The parent keys queued for `child`'s cascade pass, oldest first.
    ///
    /// # Errors
    ///
    /// Returns an error when the queue cannot be read.
    pub fn cascade_pending(&self, database_id: &str, child: &str) -> Result<CascadePending> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT seq, parent, key_json FROM cascade_pending \
                 WHERE db_id = ?1 AND child = ?2 COLLATE NOCASE ORDER BY seq",
            )
            .context("failed to prepare the cascade queue read")?;
        let rows = statement
            .query_map((database_id, child), |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })
            .context("failed to read the cascade queue")?;
        let mut pending = CascadePending::default();
        for row in rows {
            let (seq, parent, key) = row.context("failed to read a queued cascade key")?;
            pending.through = pending.through.max(seq);
            match key {
                Some(key) if key == CASCADE_SWEEP => pending.sweep = true,
                Some(key) if key.starts_with(CASCADE_HOLD) => {}
                Some(key) => pending.keys.push((parent, key)),
                None => pending.full = true,
            }
        }
        if pending.full {
            pending.keys.clear();
        }
        Ok(pending)
    }

    /// Deletes `child`'s queued keys up to and including `through`, the last
    /// one a completed pass read.
    ///
    /// # Errors
    ///
    /// Returns an error when the queue cannot be updated.
    pub fn consume_cascade_pending(
        &self,
        database_id: &str,
        child: &str,
        through: i64,
    ) -> Result<()> {
        self.connection
            .execute(
                "DELETE FROM cascade_pending \
                 WHERE db_id = ?1 AND child = ?2 COLLATE NOCASE AND seq <= ?3 \
                   AND (key_json IS NULL OR key_json NOT LIKE ?4 || '%')",
                (database_id, child, through, CASCADE_HOLD),
            )
            .context("failed to consume queued cascade keys")?;
        Ok(())
    }

    /// Records, before a CDC apply writes any row, which row versions it is
    /// about to write past the durable checkpoint. The checkpoint commit
    /// clears it, so finding one at startup means the apply it describes did
    /// not finish and the rows it names may already be stored.
    ///
    /// # Errors
    ///
    /// Returns an error when the intent cannot be persisted.
    pub fn record_cdc_apply_intent(
        &self,
        database_id: &str,
        intent: &CdcApplyIntent,
    ) -> Result<()> {
        self.set_setting(
            &cdc_apply_intent_key(database_id),
            &encode_cdc_apply_intent(intent),
        )
    }

    /// The apply a CDC stream started and did not checkpoint, when there is
    /// one.
    ///
    /// # Errors
    ///
    /// Returns an error when the setting cannot be read.
    pub fn cdc_apply_intent(&self, database_id: &str) -> Result<Option<CdcApplyIntent>> {
        let Some(stored) = self.setting(&cdc_apply_intent_key(database_id))? else {
            return Ok(None);
        };
        let mut fields = stored.splitn(4, ':');
        let mut number = || fields.next().and_then(|field| field.parse::<u64>().ok());
        let (Some(floor), Some(highest), Some(binlog_pos)) = (number(), number(), number()) else {
            return Ok(None);
        };
        Ok(Some(CdcApplyIntent {
            floor,
            highest,
            binlog_pos,
            binlog_file: fields.next().unwrap_or_default().to_owned(),
        }))
    }

    /// Version slots the stream's earlier transactions used beyond their
    /// own, as of the durable checkpoint. Zero when none ever did.
    ///
    /// # Errors
    ///
    /// Returns an error when the setting cannot be read or is not a count.
    pub fn cdc_version_carry(&self, database_id: &str) -> Result<u64> {
        match self.setting(&cdc_version_carry_key(database_id))? {
            Some(stored) => stored
                .parse()
                .with_context(|| format!("CDC version carry {stored:?} is not a count")),
            None => Ok(0),
        }
    }

    /// Marks one table as requiring a new snapshot.
    ///
    /// # Errors
    ///
    /// Returns an error when the state cannot be persisted.
    pub fn mark_table_needs_resync(
        &self,
        database_id: &str,
        table_name: &str,
        error: &str,
    ) -> Result<()> {
        // Case-insensitive like every other per-table write: callers pass
        // the source's spelling, and a quarantine that matched no row
        // left the table skipped every cycle and never repaired.
        let changed = self
            .connection
            .execute(
                &format!(
                    "UPDATE tables SET state = 'needs_resync', last_error = ?3, copy_complete = 0 \
                 WHERE db_id = ?1 AND {NAMED}"
                ),
                (database_id, table_name, error),
            )
            .with_context(|| format!("failed to mark {database_id}.{table_name} for resnapshot"))?;
        if changed == 0 {
            bail!("cannot mark {database_id}.{table_name} for resnapshot: it is not tracked");
        }
        Ok(())
    }

    /// Renames a tracked table everywhere the metadata store keys by its
    /// name: the table row, its schema history, chunk journal, polling
    /// state and checksums, dead letters, sync runs and the CDC snapshot
    /// fence. One transaction, with the foreign keys that reference the
    /// name deferred to commit so the parent and its children can move
    /// together, and with the record that this step of the statement is
    /// done: read again after a crash, a swap would be swapped back.
    ///
    /// The table is set aside until [`Self::finish_table_rename`] says its
    /// files have moved too, with the standing this returns.
    ///
    /// # Errors
    ///
    /// Returns an error when the old name is not tracked, the new name is
    /// already tracked, or a row cannot be updated.
    #[allow(clippy::too_many_lines)] // one transaction over every table keyed by the name
    pub fn rename_table(
        &self,
        database_id: &str,
        old_name: &str,
        new_name: &str,
        rename: &TableRename<'_>,
    ) -> Result<TableStanding> {
        let transaction = self
            .connection
            .unchecked_transaction()
            .context("failed to begin table rename")?;
        transaction
            .pragma_update(None, "defer_foreign_keys", true)
            .context("failed to defer foreign keys for a table rename")?;
        let probe_json = (rename.probe_json)()?;
        // A name that only waited for its table has it now.
        transaction
            .execute(
                &format!(
                    "DELETE FROM tables WHERE db_id = ?1 AND {NAMED} \
                   AND orphaned_at IS NOT NULL AND last_error = ?3 AND copy_complete = 0"
                ),
                (database_id, new_name, SOURCE_LACKS_TABLE),
            )
            .context("failed to give a followed name its table")?;
        let taken: i64 = transaction
            .query_row(
                "SELECT COUNT(*) FROM tables WHERE db_id = ?1 AND name = ?2 COLLATE NOCASE \
                   AND (?3 = 0 OR name != ?4)",
                (database_id, new_name, rename.tells_case_apart, old_name),
                |row| row.get(0),
            )
            .context("failed to check the new table name")?;
        if taken > 0 {
            bail!("cannot rename {database_id}.{old_name}: {new_name} is already tracked");
        }
        // A second row, in other letters. Where the source has one name for
        // both it is this table's, registered beside the first by an earlier
        // release. Elsewhere it is another table's, and everything it has
        // stays with it.
        let mut letters = "COLLATE NOCASE";
        if rename.tells_case_apart {
            let exact: bool = transaction
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM tables WHERE db_id = ?1 AND name = ?2)",
                    (database_id, old_name),
                    |row| row.get(0),
                )
                .context("failed to look up the table to rename")?;
            if exact {
                letters = "";
            }
        } else {
            transaction
                .execute(
                    "DELETE FROM tables WHERE db_id = ?1 AND name = ?2 COLLATE NOCASE \
                       AND name != ?2 \
                       AND EXISTS (SELECT 1 FROM tables WHERE db_id = ?1 AND name = ?2)",
                    (database_id, old_name),
                )
                .context("failed to remove a table's second row")?;
        }
        let changed = transaction
            .execute(
                &format!("UPDATE tables SET name = ?3 WHERE db_id = ?1 AND name = ?2 {letters}"),
                (database_id, old_name, new_name),
            )
            .with_context(|| format!("failed to rename table {database_id}.{old_name}"))?;
        if changed == 0 {
            bail!("cannot rename {database_id}.{old_name}: it is not tracked");
        }
        for table in [
            "schema_history",
            "snapshot_chunks",
            "poll_states",
            "poll_chunk_states",
            "dlq",
            "sync_runs",
        ] {
            transaction
                .execute(
                    &format!(
                        "UPDATE {table} SET table_name = ?3 \
                         WHERE db_id = ?1 AND table_name = ?2 {letters}"
                    ),
                    (database_id, old_name, new_name),
                )
                .with_context(|| {
                    format!("failed to move {table} rows of {database_id}.{old_name}")
                })?;
        }
        // Cascade repairs queued for the table follow it, whichever side of
        // the foreign key it is on: left under the old name, a child's queue
        // was read by nobody and a parent's keys named a table that is gone.
        for column in ["child", "parent"] {
            transaction
                .execute(
                    &format!(
                        "UPDATE cascade_pending SET {column} = ?3 \
                         WHERE db_id = ?1 AND {column} = ?2 {letters}"
                    ),
                    (database_id, old_name, new_name),
                )
                .with_context(|| {
                    format!("failed to move queued cascade repairs of {database_id}.{old_name}")
                })?;
        }
        fences::rename_table_settings(&transaction, database_id, old_name, new_name)?;
        transaction
            .execute(
                "UPDATE databases SET probe_json = ?2, updated_at = ?3 WHERE id = ?1",
                (database_id, &probe_json, rename.now),
            )
            .context("failed to store the probe that names the renamed table")?;
        transaction
            .execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                (table_rename_key(database_id), rename.step),
            )
            .context("failed to record the rename")?;
        // The files move after this commit. Until they have, the table must
        // answer nobody and be owed a copy: opened where nothing is, it
        // would be empty.
        let whole = transaction
            .query_row(
                "SELECT state, last_error, copy_complete, copy_pending FROM tables \
                 WHERE db_id = ?1 AND name = ?2",
                (database_id, new_name),
                |row| {
                    Ok(TableStanding {
                        state: row.get(0)?,
                        last_error: row.get(1)?,
                        copy_complete: row.get(2)?,
                        copy_pending: row.get(3)?,
                    })
                },
            )
            .context("failed to read the renamed table")?;
        transaction
            .execute(
                "UPDATE tables SET state = 'needs_resync', copy_complete = 0, copy_pending = 1, \
                   last_error = 'it was renamed, and its files had not moved yet' \
                 WHERE db_id = ?1 AND name = ?2",
                (database_id, new_name),
            )
            .context("failed to set the renamed table aside")?;
        if rename.old_name_followed {
            follow_name(&transaction, database_id, old_name, rename.now)?;
        }
        transaction
            .commit()
            .context("failed to commit table rename")?;
        Ok(whole)
    }

    /// Gives a renamed table its standing back, once its files are where its
    /// name says.
    ///
    /// # Errors
    ///
    /// Returns an error when the state cannot be persisted.
    pub fn finish_table_rename(
        &self,
        database_id: &str,
        table: &str,
        standing: &TableStanding,
    ) -> Result<()> {
        self.connection
            .execute(
                "UPDATE tables SET state = ?3, last_error = ?4, copy_complete = ?5, \
                   copy_pending = ?6 \
                 WHERE db_id = ?1 AND name = ?2",
                (
                    database_id,
                    table,
                    &standing.state,
                    &standing.last_error,
                    standing.copy_complete,
                    standing.copy_pending,
                ),
            )
            .with_context(|| format!("failed to finish renaming {database_id}.{table}"))?;
        Ok(())
    }

    /// The last rename a stream applied whose checkpoint may not have
    /// followed: [`TableRename::step`], until [`Self::forget_table_renames`].
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be read.
    pub fn last_table_rename(&self, database_id: &str) -> Result<Option<String>> {
        self.setting(&table_rename_key(database_id))
    }

    /// Notes the renames of a statement up to `step` as applied, as
    /// [`Self::rename_table`] does for one that moves an open table.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be written.
    pub fn note_table_rename(&self, database_id: &str, step: &str) -> Result<()> {
        self.set_setting(&table_rename_key(database_id), step)
    }

    /// Forgets the renames of a statement the checkpoint has passed.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be written.
    pub fn forget_table_renames(&self, database_id: &str) -> Result<()> {
        self.delete_setting(&table_rename_key(database_id))
    }

    /// Puts one table into `snapshotting`, leaving the rest of the database
    /// alone.
    ///
    /// Deliberately narrower than [`MetaStore::reset_for_resnapshot`]: that one
    /// clears the database's chunk journal and source checkpoint, which every
    /// other table's stream is reading. A single-table resnapshot keeps both,
    /// and is made safe against replaying its own history by the per-table
    /// snapshot fence the caller records instead.
    ///
    /// # Errors
    ///
    /// Returns an error when the state cannot be persisted.
    pub fn begin_table_resnapshot(&self, database_id: &str, table_name: &str) -> Result<()> {
        let transaction = self
            .connection
            .unchecked_transaction()
            .context("failed to begin table resnapshot")?;
        // The chunk journal is how a snapshot resumes: chunks recorded
        // completed are skipped. Emptying the store without clearing it makes
        // the copy a no-op that still reports the previous run's totals - a
        // resnapshot that says it moved 200 rows and leaves the table empty.
        transaction
            .execute(
                "DELETE FROM snapshot_chunks WHERE db_id = ?1 AND table_name = ?2",
                (
                    database_id,
                    stored_name(&transaction, database_id, table_name)?,
                ),
            )
            .with_context(|| {
                format!("failed to clear the chunk journal for {database_id}.{table_name}")
            })?;
        // NOCASE, and loud when nothing matched: the API validates the table
        // name case-insensitively, so a name that differs only in case
        // reached here, updated zero rows, and left the table flagged
        // needs_resync while the snapshot itself ran and reported success.
        // A retired table that is copied is followed again: left retired, it
        // read as streaming once copied, and the stream passed it over.
        let changed = transaction
            .execute(
                &format!(
                    "UPDATE tables SET state = 'snapshotting', rows_synced = 0, \
                   last_error = NULL, orphaned_at = NULL, copy_complete = 0, copy_pending = 1 \
                 WHERE db_id = ?1 AND name = (\
                   SELECT name FROM tables WHERE db_id = ?1 AND {NAMED} \
                   ORDER BY name = ?2 DESC LIMIT 1)"
                ),
                (database_id, table_name),
            )
            .with_context(|| {
                format!("failed to start a resnapshot of {database_id}.{table_name}")
            })?;
        if changed == 0 {
            bail!("{database_id}.{table_name} is not a tracked table");
        }
        // How far polling had come in the rows this copy replaces says nothing
        // of the new ones: they can begin below it again.
        transaction
            .execute(
                "UPDATE poll_states SET cursor_json = NULL, source_token_json = NULL \
                 WHERE db_id = ?1 AND table_name = ?2",
                (
                    database_id,
                    stored_name(&transaction, database_id, table_name)?,
                ),
            )
            .with_context(|| format!("failed to reset the cursor of {database_id}.{table_name}"))?;
        transaction
            .commit()
            .context("failed to commit table resnapshot start")
    }

    /// Returns one table to a replicating state once its snapshot is durable.
    ///
    /// # Errors
    ///
    /// Returns an error when the state cannot be persisted.
    pub fn finish_table_resnapshot(
        &self,
        database_id: &str,
        table_name: &str,
        state: &str,
    ) -> Result<()> {
        let changed = self
            .connection
            .execute(
                &format!("UPDATE tables SET state = ?3, last_error = NULL, copy_complete = 1, copy_pending = 0, \
                   copy_generation = ?4 \
                 WHERE db_id = ?1 AND name = (\
                   SELECT name FROM tables WHERE db_id = ?1 AND {NAMED} \
                   ORDER BY name = ?2 DESC LIMIT 1)"),
                (database_id, table_name, state, COPY_GENERATION),
            )
            .with_context(|| {
                format!("failed to finish the resnapshot of {database_id}.{table_name}")
            })?;
        if changed == 0 {
            bail!("{database_id}.{table_name} is not a tracked table");
        }
        Ok(())
    }

    /// The tables an operator holds still. CDC passes their row events over
    /// and polling leaves them alone until they are resumed.
    ///
    /// # Errors
    ///
    /// Returns an error when the state cannot be read.
    pub fn paused_tables(&self, database_id: &str) -> Result<BTreeSet<String>> {
        let mut statement = self
            .connection
            .prepare("SELECT name FROM tables WHERE db_id = ?1 AND paused = 1 ORDER BY name")
            .context("failed to prepare paused table query")?;
        statement
            .query_map([database_id], |row| row.get(0))
            .context("failed to query paused tables")?
            .collect::<rusqlite::Result<BTreeSet<_>>>()
            .context("failed to decode paused tables")
    }

    /// Holds one table still. Pausing changes no other state: the table
    /// keeps its store, its copy flags and its checkpoint position, and only
    /// the stream and the poller skip it.
    ///
    /// # Errors
    ///
    /// Returns an error when the table is not tracked or the flag cannot be
    /// persisted.
    pub fn pause_table(&self, database_id: &str, table_name: &str) -> Result<()> {
        let changed = self
            .connection
            .execute(
                &format!(
                    "UPDATE tables SET paused = 1 \
                 WHERE db_id = ?1 AND {NAMED}"
                ),
                (database_id, table_name),
            )
            .with_context(|| format!("failed to pause {database_id}.{table_name}"))?;
        if changed == 0 {
            bail!("{database_id}.{table_name} is not a tracked table");
        }
        Ok(())
    }

    /// Records that the stream passed changes over for a paused table. One
    /// write per pause: the flag is idempotent, and the stream sets it the
    /// first time it skips a row event for the table in a run.
    ///
    /// # Errors
    ///
    /// Returns an error when the flag cannot be persisted.
    pub fn mark_table_paused_skipped(&self, database_id: &str, table_name: &str) -> Result<()> {
        let recorded = self
            .connection
            .execute(
                &format!(
                    "UPDATE tables SET paused_skipped = 1 \
                 WHERE db_id = ?1 AND {NAMED} AND paused = 1"
                ),
                (database_id, table_name),
            )
            .with_context(|| {
                format!("failed to record skipped changes for {database_id}.{table_name}")
            })?;
        if recorded > 0 {
            return Ok(());
        }
        // The table is no longer paused, so the resume that cleared the flag
        // could not have known this change was about to be passed over: the
        // stream decided from the paused set it read when the cycle began.
        // The row is gone and the checkpoint will advance past it, so the
        // table is stale and only a recopy can settle it. Quarantining here
        // is what stops a resume from reporting an ordinary resume over data
        // that silently lost a transaction.
        self.connection
            .execute(
                &format!(
                    "UPDATE tables SET state = 'needs_resync', paused_skipped = 0, \
                   last_error = 'a change was skipped as the table resumed; it is recopied' \
                 WHERE db_id = ?1 AND {NAMED} AND paused = 0 \
                   AND state != 'needs_resync'"
                ),
                (database_id, table_name),
            )
            .with_context(|| {
                format!("failed to quarantine {database_id}.{table_name} after a skipped change")
            })?;
        Ok(())
    }

    /// Lets a paused table move again. When the stream passed changes over
    /// while it was paused, those changes are gone, so the table is flagged
    /// for a recopy instead of resuming stale; returns whether it was.
    ///
    /// # Errors
    ///
    /// Returns an error when the table is not tracked or the state cannot be
    /// persisted.
    pub fn resume_table(&self, database_id: &str, table_name: &str) -> Result<bool> {
        let transaction = self
            .connection
            .unchecked_transaction()
            .context("failed to begin table resume")?;
        let skipped: Option<i64> = transaction
            .query_row(
                &format!(
                    "SELECT paused_skipped FROM tables \
                 WHERE db_id = ?1 AND {NAMED}"
                ),
                (database_id, table_name),
                |row| row.get(0),
            )
            .optional()
            .context("failed to read the paused table")?;
        let Some(skipped) = skipped else {
            bail!("{database_id}.{table_name} is not a tracked table");
        };
        let recopy = skipped != 0;
        if recopy {
            transaction
                .execute(
                    &format!("UPDATE tables SET paused = 0, paused_skipped = 0, state = 'needs_resync', \
                       last_error = 'changes were skipped while the table was paused; it is recopied' \
                     WHERE db_id = ?1 AND {NAMED}"),
                    (database_id, table_name),
                )
                .with_context(|| format!("failed to resume {database_id}.{table_name}"))?;
        } else {
            transaction
                .execute(
                    &format!(
                        "UPDATE tables SET paused = 0, paused_skipped = 0 \
                     WHERE db_id = ?1 AND {NAMED}"
                    ),
                    (database_id, table_name),
                )
                .with_context(|| format!("failed to resume {database_id}.{table_name}"))?;
        }
        transaction
            .commit()
            .context("failed to commit table resume")?;
        Ok(recopy)
    }

    /// Returns included tables whose CDC stream must wait for a new snapshot.
    ///
    /// # Errors
    ///
    /// Returns an error when the state cannot be queried.
    pub fn tables_needing_resync(&self, database_id: &str) -> Result<BTreeSet<String>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT name FROM tables \
                 WHERE db_id = ?1 AND state = 'needs_resync' ORDER BY name",
            )
            .context("failed to prepare resnapshot table query")?;
        statement
            .query_map([database_id], |row| row.get(0))
            .context("failed to query resnapshot tables")?
            .collect::<rusqlite::Result<BTreeSet<_>>>()
            .context("failed to decode resnapshot tables")
    }

    /// The quarantined tables the supervisor may repair: keyed tables and
    /// copies already started but not finished. Keyless mutation quarantine
    /// still needs its configured policy; resuming an interrupted copy does
    /// not require a new policy decision.
    ///
    /// # Errors
    ///
    /// Returns an error when the state cannot be read.
    pub fn tables_needing_auto_resync(&self, database_id: &str) -> Result<BTreeSet<String>> {
        self.tables_needing_auto_resync_under(database_id, false)
    }

    /// [`Self::tables_needing_auto_resync`], with quarantined keyless tables
    /// included when the database's keyless policy is `auto_resync`: the
    /// operator chose automatic repair for them.
    ///
    /// # Errors
    ///
    /// Returns an error when the state cannot be read.
    pub fn tables_needing_auto_resync_under(
        &self,
        database_id: &str,
        repair_keyless: bool,
    ) -> Result<BTreeSet<String>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT name FROM tables \
                 WHERE db_id = ?1 AND state = 'needs_resync' AND paused = 0 \
                   AND (?2 OR (pk_json IS NOT NULL AND pk_json != '[]') OR copy_pending = 1) \
                 ORDER BY name",
            )
            .context("failed to prepare auto-resync table query")?;
        statement
            .query_map(rusqlite::params![database_id, repair_keyless], |row| {
                row.get(0)
            })
            .context("failed to query auto-resync tables")?
            .collect::<rusqlite::Result<BTreeSet<_>>>()
            .context("failed to decode auto-resync tables")
    }

    /// Whether a previously started table copy still needs to finish.
    ///
    /// # Errors
    /// Returns an error if the table cannot be read.
    pub fn table_copy_pending(&self, database_id: &str, table_name: &str) -> Result<bool> {
        self.connection
            .query_row(
                &format!("SELECT copy_pending FROM tables WHERE db_id = ?1 AND {NAMED}"),
                (database_id, table_name),
                |row| row.get(0),
            )
            .context("failed to read pending table copy")
    }

    /// Owes a table a copy that was asked for and could not begin. Its rows
    /// are as they were, and are answered from until it does.
    ///
    /// # Errors
    ///
    /// Returns an error when the state cannot be persisted.
    pub fn owe_table_copy(&self, database_id: &str, table_name: &str, error: &str) -> Result<()> {
        self.connection
            .execute(
                &format!(
                    "UPDATE tables SET state = 'needs_resync', last_error = ?3, \
                       copy_pending = 1 WHERE db_id = ?1 AND {NAMED}"
                ),
                (database_id, table_name, error),
            )
            .context("failed to owe a table its copy")?;
        Ok(())
    }

    /// Records a failed copy, retaining retry intent unless a successful
    /// source probe established that the table no longer exists.
    ///
    /// # Errors
    /// Returns an error if the table cannot be updated.
    pub fn fail_table_copy(
        &self,
        database_id: &str,
        table_name: &str,
        error: &str,
        retry: bool,
    ) -> Result<()> {
        self.connection.execute(
            &format!("UPDATE tables SET state = 'needs_resync', last_error = ?3, copy_complete = 0, copy_pending = ?4 \
             WHERE db_id = ?1 AND {NAMED}"),
            (database_id, table_name, error, retry),
        ).context("failed to record interrupted table copy")?;
        Ok(())
    }

    /// Drops every dead-letter row for one table. A completed resnapshot
    /// supersedes them: the recopy carries the effects of the very events
    /// that could not be decoded, and keeping their tombstones reads as an
    /// outstanding problem after the repair already happened.
    ///
    /// The unbounded DELETE is safe because the caller still holds the
    /// database's job slot: the only DLQ writer is the CDC decode path,
    /// every `run_cdc` call site claims that same slot first, and the
    /// resnapshot flow purges before releasing it - so no dead letter can
    /// be recorded for the table between the copy's fence and this delete.
    ///
    /// # Errors
    ///
    /// Returns an error when the rows cannot be deleted.
    pub fn clear_dlq_for_table(&self, database_id: &str, table_name: &str) -> Result<()> {
        self.connection
            .execute(
                "DELETE FROM dlq WHERE db_id = ?1 AND table_name = ?2",
                (database_id, table_name),
            )
            .with_context(|| format!("failed to clear {database_id}.{table_name} dead letters"))?;
        Ok(())
    }

    /// Persists a table schema generation and advances the table catalog
    /// version in one transaction.
    ///
    /// Replaying the same generation is idempotent.
    ///
    /// # Errors
    ///
    /// Returns an error when the parent table is absent or the transaction
    /// cannot commit.
    pub fn record_schema_history(
        &mut self,
        database_id: &str,
        table_name: &str,
        version: u32,
        ddl_text: Option<&str>,
        columns_json: &str,
        applied_at: &str,
    ) -> Result<()> {
        self.record_schema_history_marked(
            database_id,
            table_name,
            version,
            ddl_text,
            columns_json,
            applied_at,
            &[],
        )
    }

    /// [`MetaStore::record_schema_history`] with facts about the generation
    /// written beside it in the same transaction, as generation marks: the
    /// source position of the statement that made it, the table's default
    /// character set as of it. See [`MetaStore::generation_mark`].
    ///
    /// # Errors
    ///
    /// As [`MetaStore::record_schema_history`].
    #[allow(clippy::too_many_arguments)]
    pub fn record_schema_history_marked(
        &mut self,
        database_id: &str,
        table_name: &str,
        version: u32,
        ddl_text: Option<&str>,
        columns_json: &str,
        applied_at: &str,
        marks: &[(GenerationMark, &str)],
    ) -> Result<()> {
        let stamp = format!("{version} {applied_at}");
        let version = i64::from(version);
        let transaction = self
            .connection
            .transaction()
            .context("failed to begin schema-history update")?;
        for (mark, value) in marks {
            transaction
                .execute(
                    "INSERT INTO settings (key, value) VALUES (?1, ?2) \
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    (
                        mark.key(database_id, table_name),
                        format!("{stamp} {value}"),
                    ),
                )
                .context("failed to record a generation mark")?;
        }
        transaction
            .execute(
                "INSERT INTO schema_history (\
                   db_id, table_name, version, ddl_text, columns_json, applied_at\
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                 ON CONFLICT(db_id, table_name, version) DO UPDATE SET \
                   ddl_text = excluded.ddl_text, \
                   columns_json = excluded.columns_json, \
                   applied_at = excluded.applied_at",
                (
                    database_id,
                    table_name,
                    version,
                    ddl_text,
                    columns_json,
                    applied_at,
                ),
            )
            .context("failed to persist schema history")?;
        transaction
            .execute(
                "UPDATE tables SET schema_version = MAX(schema_version, ?3) \
                 WHERE db_id = ?1 AND name = ?2",
                (database_id, table_name, version),
            )
            .context("failed to advance table schema version")?;
        transaction
            .commit()
            .context("failed to commit schema-history update")
    }

    /// Records `columns_json` as a table's first schema generation, when the
    /// table is registered and has no history yet; otherwise does nothing.
    /// A copy opens its store before it registers the table, and a table
    /// that already has history keeps it.
    ///
    /// # Errors
    ///
    /// Returns an error when the row cannot be written.
    pub fn record_first_schema_generation(
        &self,
        database_id: &str,
        table_name: &str,
        columns_json: &str,
        applied_at: &str,
    ) -> Result<()> {
        self.connection
            .execute(
                "INSERT INTO schema_history (\
                   db_id, table_name, version, ddl_text, columns_json, applied_at\
                 ) SELECT ?1, name, 1, NULL, ?3, ?4 FROM tables \
                 WHERE db_id = ?1 AND name = ?2 \
                   AND NOT EXISTS (SELECT 1 FROM schema_history \
                     WHERE db_id = ?1 AND table_name = tables.name)",
                (database_id, table_name, columns_json, applied_at),
            )
            .context("failed to record a first schema generation")?;
        Ok(())
    }

    /// Removes one schema generation that storage refused after it was
    /// recorded, so the history never names a generation no store took.
    ///
    /// # Errors
    ///
    /// Returns an error when the history row cannot be deleted.
    pub fn forget_schema_version(
        &mut self,
        database_id: &str,
        table_name: &str,
        version: u32,
    ) -> Result<()> {
        self.connection
            .execute(
                "DELETE FROM schema_history \
                 WHERE db_id = ?1 AND table_name = ?2 AND version = ?3",
                (database_id, table_name, i64::from(version)),
            )
            .context("failed to forget a refused schema generation")?;
        Ok(())
    }

    /// A fact recorded with a table's latest schema generation, or `None`
    /// when the latest generation was written without it - by a release that
    /// does not record it, by a path that does not know it, or after the mark
    /// was written. A mark names the version and time of the generation it
    /// was written with, and counts only while that is still the latest.
    ///
    /// # Errors
    ///
    /// Returns an error when the history or the setting cannot be read.
    pub fn generation_mark(
        &self,
        database_id: &str,
        table_name: &str,
        mark: GenerationMark,
    ) -> Result<Option<String>> {
        let Some(value) = self.setting(&mark.key(database_id, table_name))? else {
            return Ok(None);
        };
        let Some(latest) = self.schema_history(database_id, table_name)?.pop() else {
            return Ok(None);
        };
        let stamp = format!("{} {} ", latest.version, latest.applied_at);
        Ok(value.strip_prefix(&stamp).map(str::to_owned))
    }

    /// The settings entry that sets `mark` to `value` on the table's latest
    /// generation, for a caller that writes it in a transaction of its own -
    /// the checkpoint that passes the statement establishing it. `None` when
    /// the table has no history.
    ///
    /// # Errors
    ///
    /// Returns an error when the history cannot be read.
    pub fn stamped_generation_mark(
        &self,
        database_id: &str,
        table_name: &str,
        mark: GenerationMark,
        value: &str,
    ) -> Result<Option<(String, String)>> {
        Ok(self
            .schema_history(database_id, table_name)?
            .pop()
            .map(|latest| {
                (
                    mark.key(database_id, table_name),
                    format!("{} {} {value}", latest.version, latest.applied_at),
                )
            }))
    }

    /// The settings entry recording that this release's marks follow the
    /// stream up to `checkpoint`, for the checkpoint's own transaction.
    #[must_use]
    pub fn marks_followed_entry(
        database_id: &str,
        checkpoint: &SnapshotCheckpointRecord,
    ) -> (String, String) {
        (
            format!("schema_marks_followed:{database_id}"),
            checkpoint_text(checkpoint),
        )
    }

    /// Records that the marks follow the stream up to the database's
    /// checkpoint as it stands, for a path that writes marks outside the
    /// stream's own checkpoints: a copy. Marks not followed to it are dropped
    /// first, so the record never vouches for them.
    ///
    /// # Errors
    ///
    /// Returns an error when the checkpoint or the setting cannot be
    /// accessed.
    pub fn follow_generation_marks(&self, database_id: &str) -> Result<()> {
        // Never a claim for marks it has not seen followed: those go first.
        self.drop_unfollowed_generation_marks(database_id)
            .map(|_| ())
    }

    /// Drops a table's generation marks, for a path that describes the
    /// table afresh: a copy. What it records next is all that counts.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings cannot be written.
    pub fn forget_generation_marks(&self, database_id: &str, table_name: &str) -> Result<()> {
        for mark in [
            GenerationMark::StatementPosition,
            GenerationMark::TableCharset,
        ] {
            self.delete_setting(&mark.key(database_id, table_name))?;
        }
        self.delete_setting(&format!(
            "schema_table_charset_first:{database_id}:{}",
            pintail_types::in_any_case(table_name)
        ))
    }

    /// Drops every generation mark of a database whose checkpoint moved
    /// without them - another release ran the stream, and statements it
    /// read may have changed what the marks say. Returns whether it did.
    /// A database whose marks were never followed keeps them.
    ///
    /// # Errors
    ///
    /// Returns an error when the checkpoint or the settings cannot be
    /// accessed.
    pub fn drop_unfollowed_generation_marks(&self, database_id: &str) -> Result<bool> {
        let key = format!("schema_marks_followed:{database_id}");
        let Some(checkpoint) = self.snapshot_checkpoint(database_id)? else {
            return Ok(false);
        };
        // Without the key nothing says the marks followed the stream at all.
        if self.setting(&key)?.as_deref() == Some(checkpoint_text(&checkpoint).as_str()) {
            return Ok(false);
        }
        for kind in [
            "schema_statement_position",
            "schema_table_charset",
            "schema_table_charset_first",
        ] {
            let prefix = format!("{kind}:{database_id}:");
            self.connection
                .execute(
                    "DELETE FROM settings WHERE substr(key, 1, length(?1)) = ?1",
                    [&prefix],
                )
                .context("failed to drop generation marks")?;
        }
        self.set_setting(&key, &checkpoint_text(&checkpoint))?;
        Ok(true)
    }

    /// Rewrites a mark on a table's latest generation, for a fact a statement
    /// changes without writing a generation: a new table default character
    /// set. Does nothing when the table has no history.
    ///
    /// # Errors
    ///
    /// Returns an error when the history or the setting cannot be accessed.
    pub fn set_generation_mark(
        &self,
        database_id: &str,
        table_name: &str,
        mark: GenerationMark,
        value: &str,
    ) -> Result<()> {
        let Some(latest) = self.schema_history(database_id, table_name)?.pop() else {
            return Ok(());
        };
        self.set_setting(
            &mark.key(database_id, table_name),
            &format!("{} {} {value}", latest.version, latest.applied_at),
        )
    }

    /// Returns a table's persisted schema generations in version order.
    ///
    /// # Errors
    ///
    /// Returns an error when history cannot be queried or contains an invalid
    /// version.
    pub fn schema_history(
        &self,
        database_id: &str,
        table_name: &str,
    ) -> Result<Vec<SchemaHistoryRecord>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT version, ddl_text, columns_json, applied_at \
                 FROM schema_history WHERE db_id = ?1 AND table_name = ?2 \
                 ORDER BY version",
            )
            .context("failed to prepare schema-history query")?;
        statement
            .query_map((database_id, table_name), |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .context("failed to query schema history")?
            .map(|row| {
                let (version, ddl_text, columns_json, applied_at) =
                    row.context("failed to decode schema history")?;
                Ok(SchemaHistoryRecord {
                    version: u32::try_from(version)
                        .context("schema history contains an invalid version")?,
                    ddl_text,
                    columns_json,
                    applied_at,
                })
            })
            .collect()
    }

    /// [`Self::mark_table_orphaned`] for a source that tells names in other
    /// letters apart: a row in other letters is another table's and stays,
    /// unless it is the only one there is.
    ///
    /// # Errors
    ///
    /// As [`Self::mark_table_orphaned`].
    pub fn mark_table_orphaned_as_spelled(
        &self,
        database_id: &str,
        table_name: &str,
        ddl_text: &str,
        now: &str,
    ) -> Result<()> {
        let name = Self::superseded_name(&self.connection, database_id, table_name, false)?;
        let changed = self
            .connection
            .execute(
                "UPDATE tables SET state = 'excluded', orphaned_at = ?4, last_error = ?3 \
                 WHERE db_id = ?1 AND name = ?2",
                (database_id, &name, ddl_text, now),
            )
            .with_context(|| format!("failed to mark {database_id}.{table_name} orphaned"))?;
        if changed == 0 {
            bail!("{database_id}.{table_name} has no row to mark orphaned");
        }
        Ok(())
    }

    /// Marks a dropped source table as retained, read-only orphaned data.
    ///
    /// # Errors
    ///
    /// Returns an error when the table state cannot be persisted, or when
    /// no table of the database has the name, in any case.
    pub fn mark_table_orphaned(
        &self,
        database_id: &str,
        table_name: &str,
        ddl_text: &str,
        now: &str,
    ) -> Result<()> {
        // By the name in any case: a statement may spell it otherwise than
        // the row does, and a table left as it was keeps serving the rows of
        // a table the source no longer has.
        let changed = self
            .connection
            .execute(
                &format!(
                    "UPDATE tables SET state = 'excluded', orphaned_at = ?4, \
                   last_error = ?3 \
                 WHERE db_id = ?1 AND {NAMED}"
                ),
                (database_id, table_name, ddl_text, now),
            )
            .with_context(|| format!("failed to mark {database_id}.{table_name} orphaned"))?;
        if changed == 0 {
            bail!("{database_id}.{table_name} has no row to mark orphaned");
        }
        Ok(())
    }

    /// Follows a retired table again that the source has now: it is owed a
    /// copy. No excluded or paused table is touched. Returns whether it was a
    /// retired one.
    ///
    /// # Errors
    ///
    /// Returns an error when the table state cannot be persisted.
    pub fn take_table_back(&self, database_id: &str, table_name: &str) -> Result<bool> {
        let taken = self
            .connection
            .execute(
                &format!(
                    "UPDATE tables SET orphaned_at = NULL, state = 'needs_resync', \
                   copy_complete = 0, copy_pending = 1, \
                   last_error = 'the source has this table again; it is recopied' \
                 WHERE db_id = ?1 AND {NAMED} \
                   AND orphaned_at IS NOT NULL AND paused = 0"
                ),
                (database_id, table_name),
            )
            .with_context(|| format!("failed to take {database_id}.{table_name} back"))?;
        Ok(taken > 0)
    }

    /// Retires a table's previous generation because the source created a new
    /// table under the same name. Every row naming the old generation -
    /// schema history, copy chunks, polling state, dead letters and the
    /// snapshot fence - is removed, and the table row starts over at schema
    /// version 1 with no copy recorded, so the new table's snapshot and
    /// history are the only ones any reader finds. With `orphaned_only`, only
    /// a dropped table's retained row qualifies; it waits, as after
    /// [`Self::follow_name`], until the new table's copy registers it. Returns
    /// the row's stored name when one was reset.
    ///
    /// # Errors
    ///
    /// Returns an error when the control-plane transaction cannot commit.
    pub fn supersede_table_generation(
        &self,
        database_id: &str,
        table_name: &str,
        orphaned_only: bool,
    ) -> Result<Option<String>> {
        let transaction = self
            .connection
            .unchecked_transaction()
            .context("failed to begin superseding a table generation")?;
        let Some(name) =
            Self::superseded_name(&transaction, database_id, table_name, orphaned_only)?
        else {
            return Ok(None);
        };
        for table in [
            "schema_history",
            "snapshot_chunks",
            "poll_states",
            "poll_chunk_states",
            "dlq",
        ] {
            transaction
                .execute(
                    &format!(
                        "DELETE FROM {table} WHERE db_id = ?1 AND table_name IN (\
                           SELECT name FROM tables WHERE db_id = ?1 AND {NAMED})"
                    ),
                    (database_id, &name),
                )
                .with_context(|| format!("failed to clear {table} rows of {database_id}.{name}"))?;
        }
        fences::remove(&transaction, database_id, &name)?;
        clear_cascade_queue(&transaction, database_id, Some(&name))?;
        transaction
            .execute(
                // A retired one waits for its new table until the copy registers
                // it: a run that dies in between reads the statement again,
                // and must find the name followed.
                "UPDATE tables SET last_error = CASE WHEN orphaned_at IS NOT NULL THEN ?3 END, \
                   copy_complete = 0, copy_pending = 1, rows_synced = 0, schema_version = 1 \
                 WHERE db_id = ?1 AND name = ?2",
                (database_id, &name, SOURCE_LACKS_TABLE),
            )
            .context("failed to reset an orphaned table row")?;
        // The row is the new table's from here on, and spelled as it is: the
        // copy would register a second one beside it otherwise.
        transaction
            .execute(
                "UPDATE tables SET name = ?3 WHERE db_id = ?1 AND name = ?2 \
                   AND NOT EXISTS (SELECT 1 FROM tables WHERE db_id = ?1 AND name = ?3)",
                (database_id, &name, table_name),
            )
            .context("failed to spell a table as its new generation")?;
        transaction
            .commit()
            .context("failed to commit superseding an orphaned table")?;
        Ok(Some(name))
    }

    /// The stored name of the generation [`Self::supersede_table_generation`]
    /// would retire, without retiring it.
    ///
    /// The caller removes the old generation's files before committing the
    /// metadata, and the files live under this name, so it has to be known
    /// first. Reading it separately is safe: change capture is the only
    /// writer of these rows while a run is replaying.
    ///
    /// # Errors
    ///
    /// Returns an error when the control plane cannot be read.
    pub fn superseded_table_name(
        &self,
        database_id: &str,
        table_name: &str,
        orphaned_only: bool,
    ) -> Result<Option<String>> {
        Self::superseded_name(&self.connection, database_id, table_name, orphaned_only)
    }

    fn superseded_name(
        connection: &rusqlite::Connection,
        database_id: &str,
        table_name: &str,
        orphaned_only: bool,
    ) -> Result<Option<String>> {
        connection
            .query_row(
                "SELECT name FROM tables WHERE db_id = ?1 AND name = ?2 COLLATE NOCASE \
                   AND (?3 = 0 OR orphaned_at IS NOT NULL) \
                 ORDER BY name = ?2 DESC LIMIT 1",
                (database_id, table_name, orphaned_only),
                |row| row.get(0),
            )
            .optional()
            .context("failed to look up an orphaned table")
    }

    /// Clears prior snapshot progress and prepares a fresh source handoff.
    ///
    /// The caller resets table storage before invoking the snapshot engine.
    /// `server` is the one that passed the guard, and the only one the copy
    /// goes on from if it is cut short; `None` begins again what is owed.
    ///
    /// # Errors
    ///
    /// Returns an error when the control-plane transaction cannot commit.
    pub fn begin_resnapshot(
        &self,
        database_id: &str,
        server: Option<&str>,
        now: &str,
    ) -> Result<()> {
        // The copy may come from another server than those.
        let owed = fences::begun_from(self, database_id, server)?;
        let doubted = fences::doubted_but(self, database_id, server)?;
        let transaction = self
            .connection
            .unchecked_transaction()
            .context("failed to begin resnapshot reset")?;
        transaction
            .execute(
                "DELETE FROM snapshot_chunks WHERE db_id = ?1",
                [database_id],
            )
            .context("failed to clear snapshot chunk journal")?;
        transaction
            .execute("DELETE FROM checkpoints WHERE db_id = ?1", [database_id])
            .context("failed to clear source checkpoint")?;
        clear_cascade_queue(&transaction, database_id, None)?;
        fences::remove_all(&transaction, database_id)?;
        for (mark, kept) in [
            (SourceMark::UnnamedOn, owed),
            (SourceMark::Doubted, doubted),
        ] {
            if let Some(kept) = kept {
                let (key, kept) = mark.entry(database_id, kept);
                self.set_setting(&key, &kept)?;
                fences::follow_source_marks(&transaction, database_id)?;
            }
        }
        // How far polling had come at one server says nothing of the rows that
        // come from another.
        transaction
            .execute(
                "UPDATE poll_states SET cursor_json = NULL, source_token_json = NULL \
                 WHERE db_id = ?1",
                [database_id],
            )
            .context("failed to reset the cursors")?;
        self.set_source_wait(database_id, None)?;
        if let Some(server) = server {
            fences::copied_from(self, database_id, server)?;
        }
        transaction
            .execute(
                "UPDATE tables SET state = 'snapshotting', rows_synced = 0, \
                   last_error = NULL, copy_complete = 0, copy_pending = 1 \
                 WHERE db_id = ?1 AND state != 'excluded'",
                [database_id],
            )
            .context("failed to reset table snapshot state")?;
        let begun = transaction
            .execute(
                "UPDATE databases SET state = 'snapshotting', updated_at = ?2 \
                 WHERE id = ?1 AND mode != 'paused'",
                (database_id, now),
            )
            .context("failed to reset database snapshot state")?;
        if begun == 0 {
            bail!("the database was paused or deleted before its copy began");
        }
        transaction
            .commit()
            .context("failed to commit resnapshot reset")
    }

    /// Marks every included table as requiring a new snapshot.
    ///
    /// # Errors
    ///
    /// Returns an error when the state cannot be persisted.
    pub fn mark_database_needs_resync(&self, database_id: &str, error: &str) -> Result<()> {
        let transaction = self
            .connection
            .unchecked_transaction()
            .context("failed to begin resnapshot state update")?;
        transaction
            .execute(
                "UPDATE tables SET state = 'needs_resync', last_error = ?2 \
                 WHERE db_id = ?1 AND state != 'excluded'",
                (database_id, error),
            )
            .context("failed to mark tables for resnapshot")?;
        transaction
            .execute(
                "UPDATE databases SET state = 'needs_resync' WHERE id = ?1",
                [database_id],
            )
            .context("failed to mark database for resnapshot")?;
        transaction
            .commit()
            .context("failed to commit resnapshot state")
    }

    /// Adds a failed source event to the durable dead-letter queue.
    ///
    /// Replaying the same binlog position is idempotent.
    ///
    /// # Errors
    ///
    /// Returns an error when the DLQ record cannot be written.
    pub fn record_dlq(
        &self,
        id: &str,
        database_id: &str,
        table_name: Option<&str>,
        event_json: &str,
        error: &str,
        now: &str,
    ) -> Result<()> {
        self.connection
            .execute(
                "INSERT INTO dlq (id, db_id, table_name, event_json, error, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                 ON CONFLICT(id) DO UPDATE SET error = excluded.error",
                (id, database_id, table_name, event_json, error, now),
            )
            .context("failed to record CDC dead-letter event")?;
        Ok(())
    }

    /// Returns completed chunk identifiers for one table.
    ///
    /// # Errors
    ///
    /// Returns an error when progress cannot be read.
    pub fn completed_snapshot_chunks(
        &self,
        database_id: &str,
        table_name: &str,
    ) -> Result<BTreeSet<String>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT chunk_id FROM snapshot_chunks \
                 WHERE db_id = ?1 AND table_name = ?2 AND status = 'completed' \
                 ORDER BY chunk_id",
            )
            .context("failed to prepare completed snapshot chunk query")?;
        let chunks = statement
            .query_map((database_id, table_name), |row| row.get(0))
            .context("failed to query completed snapshot chunks")?
            .collect::<rusqlite::Result<BTreeSet<String>>>()
            .context("failed to decode completed snapshot chunks")?;
        Ok(chunks)
    }

    /// Takes back that the copy of one table is whole, or a part of it is
    /// here: its rows are about to be removed.
    ///
    /// # Errors
    ///
    /// Returns an error when the table's state cannot be written.
    pub fn start_table_copy_over(&self, database_id: &str, table_name: &str) -> Result<()> {
        self.connection
            .execute(
                "UPDATE tables SET rows_synced = 0, copy_complete = 0, copy_pending = 1 \
                 WHERE db_id = ?1 AND name = ?2",
                (database_id, table_name),
            )
            .with_context(|| format!("failed to start {database_id}.{table_name} over"))?;
        Ok(())
    }

    /// Forgets how far the copy of one table has come: it starts over.
    ///
    /// # Errors
    ///
    /// Returns an error when the chunk journal cannot be written.
    pub fn forget_snapshot_chunks(&self, database_id: &str, table_name: &str) -> Result<()> {
        self.connection
            .execute(
                "DELETE FROM snapshot_chunks WHERE db_id = ?1 AND table_name = ?2",
                (database_id, table_name),
            )
            .with_context(|| {
                format!("failed to clear the chunk journal for {database_id}.{table_name}")
            })?;
        Ok(())
    }

    /// Marks a chunk running, resetting a prior failed/interrupted attempt.
    ///
    /// # Errors
    ///
    /// Returns an error when the chunk checkpoint cannot be persisted.
    pub fn start_snapshot_chunk(
        &self,
        database_id: &str,
        table_name: &str,
        chunk_id: &str,
        lo_key_json: Option<&str>,
        hi_key_json: Option<&str>,
    ) -> Result<()> {
        self.connection
            .execute(
                "INSERT INTO snapshot_chunks (\
                   db_id, table_name, chunk_id, lo_key_json, hi_key_json, status, rows\
                 ) VALUES (?1, ?2, ?3, ?4, ?5, 'running', 0) \
                 ON CONFLICT(db_id, table_name, chunk_id) DO UPDATE SET \
                   lo_key_json = excluded.lo_key_json, \
                   hi_key_json = excluded.hi_key_json, \
                   status = 'running', rows = 0 \
                 WHERE snapshot_chunks.status != 'completed'",
                (database_id, table_name, chunk_id, lo_key_json, hi_key_json),
            )
            .with_context(|| {
                format!("failed to start snapshot chunk {database_id}.{table_name}/{chunk_id}")
            })?;
        Ok(())
    }

    /// Marks a durably published chunk completed and advances table progress.
    ///
    /// # Errors
    ///
    /// Returns an error if the two control-plane updates cannot commit
    /// atomically.
    pub fn complete_snapshot_chunk(
        &mut self,
        database_id: &str,
        table_name: &str,
        chunk_id: &str,
        rows: u64,
    ) -> Result<()> {
        let rows_i64 = i64::try_from(rows).context("snapshot chunk row count exceeds i64")?;
        let transaction = self
            .connection
            .transaction()
            .context("failed to begin snapshot chunk completion")?;
        let changed = transaction
            .execute(
                "UPDATE snapshot_chunks SET status = 'completed', rows = ?4 \
                 WHERE db_id = ?1 AND table_name = ?2 AND chunk_id = ?3 \
                   AND status != 'completed'",
                (database_id, table_name, chunk_id, rows_i64),
            )
            .context("failed to complete snapshot chunk")?;
        if changed == 0 {
            let status = transaction
                .query_row(
                    "SELECT status FROM snapshot_chunks \
                     WHERE db_id = ?1 AND table_name = ?2 AND chunk_id = ?3",
                    (database_id, table_name, chunk_id),
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .context("failed to inspect snapshot chunk state")?;
            if status.as_deref() == Some("completed") {
                return transaction
                    .commit()
                    .context("failed to commit idempotent snapshot chunk completion");
            }
            bail!("snapshot chunk {database_id}.{table_name}/{chunk_id} was not started");
        }
        transaction
            .execute(
                "UPDATE tables SET rows_synced = rows_synced + ?3 \
                 WHERE db_id = ?1 AND name = ?2",
                (database_id, table_name, rows_i64),
            )
            .context("failed to advance snapshot table progress")?;
        pintail_failpoint::hit("meta.before_commit")?;
        transaction
            .commit()
            .context("failed to commit snapshot chunk completion")
    }

    /// Marks the table snapshot complete.
    ///
    /// # Errors
    ///
    /// Returns an error if the table state cannot be updated.
    pub fn complete_snapshot_table(&self, database_id: &str, table_name: &str) -> Result<()> {
        self.connection
            .execute(
                "UPDATE tables SET state = 'pending', last_error = NULL, copy_complete = 1, copy_pending = 0, \
                   copy_generation = ?3 \
                 WHERE db_id = ?1 AND name = ?2",
                (database_id, table_name, COPY_GENERATION),
            )
            .with_context(|| {
                format!("failed to complete snapshot table {database_id}.{table_name}")
            })?;
        Ok(())
    }

    /// Tables whose copy has not reached its end - never copied, mid-copy,
    /// or flagged for a recopy - excluding tables the mirror leaves out.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails.
    pub fn tables_without_complete_copy(&self, database_id: &str) -> Result<BTreeSet<String>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT name FROM tables \
                 WHERE db_id = ?1 AND copy_complete = 0 AND state != 'excluded'",
            )
            .context("failed to prepare incomplete-copy query")?;
        let names = statement
            .query_map([database_id], |row| row.get::<_, String>(0))
            .context("failed to query incomplete copies")?
            .collect::<rusqlite::Result<BTreeSet<_>>>()
            .context("failed to decode incomplete copies")?;
        Ok(names)
    }

    /// Hands every fully copied table that a restart left mid-walk back to
    /// `state` (`streaming` or `polling`), and drops the chunk journal rows
    /// that walk left unfinished. Returns the tables it restored.
    ///
    /// A whole-database walk moves each table through snapshotting and
    /// pending before the handoff flips them all at once; a failed job marks
    /// them error. None of that changes the copy on disk, so after a restart
    /// the copy marker, not the state, says which tables need work.
    ///
    /// # Errors
    ///
    /// Returns an error if the update fails.
    pub fn restore_complete_tables(&self, database_id: &str, state: &str) -> Result<Vec<String>> {
        let transaction = self
            .connection
            .unchecked_transaction()
            .context("failed to begin table restore")?;
        let restored = {
            let mut statement = transaction
                .prepare(
                    "SELECT name FROM tables \
                     WHERE db_id = ?1 AND copy_complete = 1 \
                       AND state IN ('pending', 'snapshotting', 'error') \
                     ORDER BY name",
                )
                .context("failed to prepare table restore query")?;
            statement
                .query_map([database_id], |row| row.get::<_, String>(0))
                .context("failed to query tables to restore")?
                .collect::<rusqlite::Result<Vec<_>>>()
                .context("failed to decode tables to restore")?
        };
        for name in &restored {
            transaction
                .execute(
                    "DELETE FROM snapshot_chunks \
                     WHERE db_id = ?1 AND table_name = ?2 AND status != 'completed'",
                    (database_id, name),
                )
                .with_context(|| {
                    format!("failed to drop unfinished chunks of {database_id}.{name}")
                })?;
            transaction
                .execute(
                    "UPDATE tables SET state = ?3, last_error = NULL \
                     WHERE db_id = ?1 AND name = ?2",
                    (database_id, name, state),
                )
                .with_context(|| format!("failed to restore {database_id}.{name}"))?;
        }
        transaction
            .commit()
            .context("failed to commit table restore")?;
        Ok(restored)
    }

    /// Flags every table whose copy never reached its end but sits in
    /// `error` - a job that failed marked it so - for the automatic resync,
    /// which only looks at `needs_resync`. Returns the tables it flagged.
    ///
    /// # Errors
    ///
    /// Returns an error if the update fails.
    pub fn flag_incomplete_errors_for_resync(&self, database_id: &str) -> Result<Vec<String>> {
        let transaction = self
            .connection
            .unchecked_transaction()
            .context("failed to begin incomplete-table flagging")?;
        let flagged = {
            let mut statement = transaction
                .prepare(
                    "SELECT name FROM tables \
                     WHERE db_id = ?1 AND copy_complete = 0 AND state = 'error' ORDER BY name",
                )
                .context("failed to prepare incomplete-table query")?;
            statement
                .query_map([database_id], |row| row.get::<_, String>(0))
                .context("failed to query incomplete tables")?
                .collect::<rusqlite::Result<Vec<_>>>()
                .context("failed to decode incomplete tables")?
        };
        for name in &flagged {
            transaction
                .execute(
                    "UPDATE tables SET state = 'needs_resync', \
                       last_error = COALESCE(last_error, 'the copy did not complete before a restart') \
                     WHERE db_id = ?1 AND name = ?2",
                    (database_id, name),
                )
                .with_context(|| format!("failed to flag {database_id}.{name} for resync"))?;
        }
        transaction
            .commit()
            .context("failed to commit incomplete-table flagging")?;
        Ok(flagged)
    }

    /// Lifts a database out of `error` after its tables were restored, back
    /// to the state its effective mode implies. Touches no table row: the
    /// tables the restore left alone are the ones that still need work.
    ///
    /// # Errors
    ///
    /// Returns an error if the update fails.
    pub fn clear_database_error(&self, id: &str, effective_mode: &str, now: &str) -> Result<bool> {
        let state = match effective_mode {
            "cdc" => "streaming",
            "polling" => "polling",
            _ => bail!("effective database mode must be cdc or polling"),
        };
        let changed = self
            .connection
            .execute(
                "UPDATE databases SET state = ?2, updated_at = ?3 \
                 WHERE id = ?1 AND state = 'error'",
                (id, state, now),
            )
            .context("failed to clear the database error state")?;
        Ok(changed > 0)
    }

    /// Records a table-level snapshot error.
    ///
    /// # Errors
    ///
    /// Returns an error if the table state cannot be updated.
    pub fn fail_snapshot_table(
        &self,
        database_id: &str,
        table_name: &str,
        error: &str,
    ) -> Result<()> {
        self.connection
            .execute(
                "UPDATE tables SET state = 'error', last_error = ?3, copy_complete = 0 \
                 WHERE db_id = ?1 AND name = ?2",
                (database_id, table_name, error),
            )
            .with_context(|| format!("failed to record snapshot error for {table_name}"))?;
        Ok(())
    }

    /// Reads every chunk record for verification and progress surfaces.
    ///
    /// # Errors
    ///
    /// Returns an error when records cannot be queried or decoded.
    pub fn snapshot_chunks(
        &self,
        database_id: &str,
        table_name: &str,
    ) -> Result<Vec<SnapshotChunkRecord>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT chunk_id, lo_key_json, hi_key_json, status, rows \
                 FROM snapshot_chunks WHERE db_id = ?1 AND table_name = ?2 \
                 ORDER BY chunk_id",
            )
            .context("failed to prepare snapshot chunk query")?;
        let rows = statement
            .query_map((database_id, table_name), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, u64>(4)?,
                ))
            })
            .context("failed to query snapshot chunks")?;
        let mut chunks = Vec::new();
        for row in rows {
            let (chunk_id, lo_key_json, hi_key_json, status, rows) =
                row.context("failed to decode snapshot chunk")?;
            chunks.push(SnapshotChunkRecord {
                chunk_id,
                lo_key_json,
                hi_key_json,
                status: SnapshotChunkStatus::parse(&status)?,
                rows,
            });
        }
        Ok(chunks)
    }
}

#[cfg(unix)]
fn prepare_private_database_file(path: &Path) -> Result<()> {
    use std::{
        fs::{OpenOptions, Permissions},
        io::ErrorKind,
        os::unix::fs::{OpenOptionsExt, PermissionsExt},
    };

    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(file) => {
            drop(file);
            Ok(())
        }
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            // An existing database may already have SQLite connections open.
            std::fs::set_permissions(path, Permissions::from_mode(0o600)).with_context(|| {
                format!(
                    "failed to secure metadata database permissions {}",
                    path.display()
                )
            })
        }
        Err(error) => Err(error).with_context(|| {
            format!(
                "failed to create private metadata database {}",
                path.display()
            )
        }),
    }
}

#[cfg(not(unix))]
fn prepare_private_database_file(_path: &Path) -> Result<()> {
    Ok(())
}

/// Refuses a metadata file whose schema is ahead of this binary's.
fn refuse_newer_schema(found: u32) -> Result<()> {
    if found > CURRENT_SCHEMA_VERSION {
        bail!(
            "metadata schema version {found} is newer than this binary supports \
             ({CURRENT_SCHEMA_VERSION}): a newer Pintail release has upgraded this data \
             directory, and an older one cannot run on it; start the newer release, or \
             restore a copy of the data directory taken before the upgrade"
        );
    }
    Ok(())
}

fn migrate(connection: &mut Connection) -> Result<()> {
    let found: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .context("failed to read metadata schema version")?;
    refuse_newer_schema(found)?;

    if found == 0 {
        migration_v1(connection.transaction()?)?;
    }
    if found < 2 {
        migration_v2(connection.transaction()?)?;
    }
    if found < 3 {
        migration_v3(connection.transaction()?)?;
    }
    if found < 4 {
        migration_v4(connection.transaction()?)?;
    }
    if found < 5 {
        migration_v5(connection.transaction()?)?;
    }
    if found < 6 {
        migration_v6(connection.transaction()?)?;
    }
    if found < 7 {
        migration_v7(connection.transaction()?)?;
    }
    if found < 8 {
        migration_v8(connection)?;
    }
    if found < 9 {
        migration_v9(connection.transaction()?)?;
    }
    if found < 10 {
        migration_v10(connection.transaction()?)?;
    }
    if found < 11 {
        migration_v11(connection.transaction()?)?;
    }
    if found < 12 {
        migration_v12(connection.transaction()?)?;
    }
    if found < 13 {
        migration_v13(connection.transaction()?)?;
    }
    if found < 14 {
        migration_v14(connection.transaction()?)?;
    }
    if found < 15 {
        migration_v15(connection.transaction()?)?;
    }
    if found < 16 {
        migration_v16(connection.transaction()?)?;
    }
    if found < 17 {
        migration_v17(connection.transaction()?)?;
    }
    if found < 18 {
        migration_v18(connection)?;
    }
    if found < 19 {
        migration_v19(connection.transaction()?)?;
    }
    if found < 20 {
        migration_v20(connection.transaction()?)?;
    }
    if found < 21 {
        migration_v21(connection.transaction()?)?;
    }
    if found < 22 {
        migration_v22(connection.transaction()?)?;
    }
    if found < 23 {
        migration_v23(connection.transaction()?)?;
    }
    if found < 24 {
        migration_v24(connection.transaction()?)?;
    }
    if found < 25 {
        migration_v25(connection.transaction()?)?;
    }
    if found < 26 {
        migration_v26(connection.transaction()?)?;
    }
    Ok(())
}

fn migration_v26(transaction: Transaction<'_>) -> Result<()> {
    transaction
        .execute_batch(include_str!("../migrations/026_cascade_pending.sql"))
        .context("failed to apply metadata migration 26")?;
    transaction
        .commit()
        .context("failed to commit metadata migration 26")
}

fn migration_v25(transaction: Transaction<'_>) -> Result<()> {
    transaction
        .execute_batch(include_str!("../migrations/025_audit_log_created.sql"))
        .context("failed to apply metadata migration 25")?;
    transaction
        .commit()
        .context("failed to commit metadata migration 25")
}

fn migration_v24(transaction: Transaction<'_>) -> Result<()> {
    transaction
        .execute_batch(include_str!("../migrations/024_copy_generation.sql"))
        .context("failed to apply metadata migration 24")?;
    transaction
        .commit()
        .context("failed to commit metadata migration 24")
}

fn migration_v23(transaction: Transaction<'_>) -> Result<()> {
    transaction
        .execute_batch(include_str!("../migrations/023_restored_backup_age.sql"))
        .context("failed to apply metadata migration 23")?;
    transaction
        .commit()
        .context("failed to commit metadata migration 23")
}

fn migration_v22(transaction: Transaction<'_>) -> Result<()> {
    transaction
        .execute_batch(include_str!("../migrations/022_table_paused.sql"))
        .context("failed to apply metadata migration 22")?;
    transaction
        .commit()
        .context("failed to commit metadata migration 22")
}

fn migration_v21(transaction: Transaction<'_>) -> Result<()> {
    transaction
        .execute_batch(include_str!("../migrations/021_copy_pending.sql"))
        .context("failed to apply metadata migration 21")?;
    transaction
        .commit()
        .context("failed to commit metadata migration 21")
}

fn migration_v20(transaction: Transaction<'_>) -> Result<()> {
    transaction
        .execute_batch(include_str!("../migrations/020_copy_complete.sql"))
        .context("failed to apply metadata migration 20")?;
    transaction
        .commit()
        .context("failed to commit metadata migration 20")
}

fn migration_v1(transaction: Transaction<'_>) -> Result<()> {
    transaction
        .execute_batch(include_str!("../migrations/001_initial.sql"))
        .context("failed to apply metadata migration 1")?;
    transaction
        .commit()
        .context("failed to commit metadata migration 1")
}

fn migration_v2(transaction: Transaction<'_>) -> Result<()> {
    transaction
        .execute_batch(include_str!("../migrations/002_polling.sql"))
        .context("failed to apply metadata migration 2")?;
    transaction
        .commit()
        .context("failed to commit metadata migration 2")
}

fn migration_v3(transaction: Transaction<'_>) -> Result<()> {
    transaction
        .execute_batch(include_str!("../migrations/003_poll_checksums.sql"))
        .context("failed to apply metadata migration 3")?;
    transaction
        .commit()
        .context("failed to commit metadata migration 3")
}

fn migration_v4(transaction: Transaction<'_>) -> Result<()> {
    transaction
        .execute_batch(include_str!("../migrations/004_schema_tracking.sql"))
        .context("failed to apply metadata migration 4")?;
    transaction
        .commit()
        .context("failed to commit metadata migration 4")
}

fn migration_v5(transaction: Transaction<'_>) -> Result<()> {
    transaction
        .execute_batch(include_str!("../migrations/005_api_control.sql"))
        .context("failed to apply metadata migration 5")?;
    transaction
        .commit()
        .context("failed to commit metadata migration 5")
}

fn migration_v6(transaction: Transaction<'_>) -> Result<()> {
    transaction
        .execute_batch(include_str!("../migrations/006_wire_auth.sql"))
        .context("failed to apply metadata migration 6")?;
    transaction
        .commit()
        .context("failed to commit metadata migration 6")
}

fn migration_v7(transaction: Transaction<'_>) -> Result<()> {
    transaction
        .execute_batch(include_str!("../migrations/007_backups.sql"))
        .context("failed to apply metadata migration 7")?;
    transaction
        .commit()
        .context("failed to commit metadata migration 7")
}

fn migration_v8(connection: &mut Connection) -> Result<()> {
    connection
        .pragma_update(None, "foreign_keys", false)
        .context("failed to disable foreign keys for metadata migration 8")?;
    let migration = (|| {
        let transaction = connection.transaction()?;
        transaction
            .execute_batch(include_str!("../migrations/008_restored_tables.sql"))
            .context("failed to apply metadata migration 8")?;
        transaction
            .commit()
            .context("failed to commit metadata migration 8")
    })();
    let reenabled = connection
        .pragma_update(None, "foreign_keys", true)
        .context("failed to re-enable foreign keys after metadata migration 8");
    migration?;
    reenabled?;
    let violations: u64 = connection
        .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
            row.get(0)
        })
        .context("failed to verify metadata foreign keys after migration 8")?;
    if violations != 0 {
        bail!("metadata migration 8 left {violations} foreign key violations");
    }
    Ok(())
}

fn migration_v9(transaction: Transaction<'_>) -> Result<()> {
    transaction
        .execute_batch(include_str!("../migrations/009_backup_retention.sql"))
        .context("failed to apply metadata migration 9")?;
    transaction
        .commit()
        .context("failed to commit metadata migration 9")
}

fn migration_v10(transaction: Transaction<'_>) -> Result<()> {
    transaction
        .execute_batch(include_str!("../migrations/010_keyless_policy.sql"))
        .context("failed to apply metadata migration 10")?;
    transaction
        .commit()
        .context("failed to commit metadata migration 10")
}

fn migration_v11(transaction: Transaction<'_>) -> Result<()> {
    transaction
        .execute_batch(include_str!("../migrations/011_backup_verification.sql"))
        .context("failed to apply metadata migration 11")?;
    transaction
        .commit()
        .context("failed to commit metadata migration 11")
}

fn migration_v12(transaction: Transaction<'_>) -> Result<()> {
    transaction
        .execute_batch(include_str!("../migrations/012_backup_full_cadence.sql"))
        .context("failed to apply metadata migration 12")?;
    transaction
        .commit()
        .context("failed to commit metadata migration 12")
}

fn migration_v13(transaction: Transaction<'_>) -> Result<()> {
    transaction
        .execute_batch(include_str!("../migrations/013_caching_sha2.sql"))
        .context("failed to apply metadata migration 13")?;
    transaction
        .commit()
        .context("failed to commit metadata migration 13")
}

fn migration_v14(transaction: Transaction<'_>) -> Result<()> {
    transaction
        .execute_batch(include_str!("../migrations/014_database_kind.sql"))
        .context("failed to apply metadata migration 14")?;
    transaction
        .commit()
        .context("failed to commit metadata migration 14")
}

fn migration_v15(transaction: Transaction<'_>) -> Result<()> {
    transaction
        .execute_batch(include_str!("../migrations/015_workspaces.sql"))
        .context("failed to apply metadata migration 15")?;
    transaction
        .commit()
        .context("failed to commit metadata migration 15")
}

fn migration_v16(transaction: Transaction<'_>) -> Result<()> {
    transaction
        .execute_batch(include_str!("../migrations/016_oauth_invites_audit.sql"))
        .context("failed to apply metadata migration 16")?;
    transaction
        .commit()
        .context("failed to commit metadata migration 16")
}

/// Indexes the two tables that grow for the life of a deployment and are
/// read newest-first, so a dashboard load stops scanning them whole.
fn migration_v19(transaction: Transaction<'_>) -> Result<()> {
    transaction
        .execute_batch(include_str!("../migrations/019_activity_indexes.sql"))
        .context("failed to apply metadata migration 19")?;
    transaction
        .commit()
        .context("failed to commit metadata migration 19")
}

/// Widens `tables.state` for the two states only a local table has.
/// A CHECK constraint cannot be altered in place, so this rebuilds the
/// table exactly as migration 8 did — foreign keys off for the rename,
/// then a verifying `foreign_key_check` before the version advances.
fn migration_v18(connection: &mut Connection) -> Result<()> {
    connection
        .pragma_update(None, "foreign_keys", false)
        .context("failed to disable foreign keys for metadata migration 18")?;
    let migration = (|| {
        let transaction = connection.transaction()?;
        transaction
            .execute_batch(include_str!("../migrations/018_local_tables.sql"))
            .context("failed to apply metadata migration 18")?;
        transaction
            .commit()
            .context("failed to commit metadata migration 18")
    })();
    let reenabled = connection
        .pragma_update(None, "foreign_keys", true)
        .context("failed to re-enable foreign keys after metadata migration 18");
    migration?;
    reenabled?;
    let violations: u64 = connection
        .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
            row.get(0)
        })
        .context("failed to verify metadata foreign keys after migration 18")?;
    if violations > 0 {
        bail!("metadata migration 18 left {violations} foreign-key violation(s)");
    }
    Ok(())
}

fn migration_v17(transaction: Transaction<'_>) -> Result<()> {
    transaction
        .execute_batch(include_str!("../migrations/017_audit_client_ip.sql"))
        .context("failed to apply metadata migration 17")?;
    transaction
        .commit()
        .context("failed to commit metadata migration 17")
}

#[cfg(test)]
mod tests {
    use super::{CascadeKeyRecord, MetaStore};

    /// A mark counts only on the generation it was written with, and only
    /// while the stream that wrote it is the one that moved the checkpoint.
    #[test]
    fn a_mark_without_the_record_that_marks_follow_the_stream_counts_for_nothing() {
        use super::{GenerationMark, SnapshotCheckpointRecord};
        let directory = tempfile::tempdir().expect("directory");
        let mut store = MetaStore::open(&directory.path().join("meta.db")).expect("open");
        store
            .create_local_database("db-1", "app", "2026-12-22T00:00:00Z")
            .expect("database");
        store
            .begin_local_table("db-1", "orders", "[\"id\"]")
            .expect("table");
        store
            .record_schema_history_marked(
                "db-1",
                "orders",
                1,
                None,
                "[]",
                "2026-12-22T00:00:01Z",
                &[(GenerationMark::TableCharset, "latin1")],
            )
            .expect("generation");
        let checkpoint = SnapshotCheckpointRecord {
            kind: "filepos".to_owned(),
            gtid_set: None,
            binlog_file: Some("binlog.000001".to_owned()),
            binlog_pos: Some(100),
        };
        store
            .commit_cdc_checkpoint("db-1", &checkpoint, &[], "2026-12-22T00:00:02Z")
            .expect("checkpoint");
        assert!(
            store
                .drop_unfollowed_generation_marks("db-1")
                .expect("drop")
        );
        assert_eq!(
            store
                .generation_mark("db-1", "orders", GenerationMark::TableCharset)
                .expect("mark"),
            None
        );
        // Written now, the record keeps the next ones.
        assert!(
            !store
                .drop_unfollowed_generation_marks("db-1")
                .expect("again")
        );
    }

    #[test]
    fn a_generation_mark_counts_only_while_nothing_passed_it() {
        use super::{GenerationMark, SnapshotCheckpointRecord};
        let directory = tempfile::tempdir().expect("directory");
        let mut store = MetaStore::open(&directory.path().join("meta.db")).expect("open");
        store
            .create_local_database("db-1", "app", "2026-12-22T00:00:00Z")
            .expect("database");
        store
            .begin_local_table("db-1", "orders", "[\"id\"]")
            .expect("table");
        store
            .record_schema_history_marked(
                "db-1",
                "orders",
                1,
                None,
                "[]",
                "2026-12-22T00:00:01Z",
                &[(GenerationMark::TableCharset, "latin1")],
            )
            .expect("generation");
        let charset = |store: &MetaStore| {
            store
                .generation_mark("db-1", "orders", GenerationMark::TableCharset)
                .expect("mark")
        };
        assert_eq!(charset(&store).as_deref(), Some("latin1"));
        // A later generation written without it - another release, a path
        // that does not know it - leaves it absent.
        store
            .record_schema_history("db-1", "orders", 2, None, "[]", "2026-12-22T00:00:02Z")
            .expect("unmarked generation");
        assert_eq!(charset(&store), None);
        store
            .set_generation_mark("db-1", "orders", GenerationMark::TableCharset, "utf8mb4")
            .expect("mark again");
        assert_eq!(charset(&store).as_deref(), Some("utf8mb4"));
        // A checkpoint this release followed keeps the marks; one moved by
        // another release drops them.
        let checkpoint = |pos| SnapshotCheckpointRecord {
            kind: "filepos".to_owned(),
            gtid_set: None,
            binlog_file: Some("binlog.000001".to_owned()),
            binlog_pos: Some(pos),
        };
        store
            .commit_cdc_checkpoint_recording(
                "db-1",
                &checkpoint(100),
                &[],
                "2026-12-22T00:00:03Z",
                None,
                None,
                &[],
                &[MetaStore::marks_followed_entry("db-1", &checkpoint(100))],
            )
            .expect("followed checkpoint");
        assert!(
            !store
                .drop_unfollowed_generation_marks("db-1")
                .expect("check")
        );
        assert_eq!(charset(&store).as_deref(), Some("utf8mb4"));
        store
            .commit_cdc_checkpoint("db-1", &checkpoint(200), &[], "2026-12-22T00:00:04Z")
            .expect("a checkpoint another release moved");
        assert!(
            store
                .drop_unfollowed_generation_marks("db-1")
                .expect("check")
        );
        assert_eq!(charset(&store), None);
        // A copy forgets what was recorded before it.
        store
            .set_generation_mark("db-1", "orders", GenerationMark::TableCharset, "latin1")
            .expect("mark");
        store
            .forget_generation_marks("db-1", "orders")
            .expect("forget");
        assert_eq!(charset(&store), None);
    }

    /// A child table renamed with repairs still queued keeps them under its
    /// new name, and a parent's queued keys name the parent's new name.
    #[test]
    fn renaming_a_table_moves_its_queued_cascade_repairs() {
        let directory = tempfile::tempdir().expect("directory");
        let mut store = MetaStore::open(&directory.path().join("meta.db")).expect("open");
        store
            .create_local_database("db-1", "app", "2026-12-22T00:00:00Z")
            .expect("database");
        for table in ["orders", "order_lines"] {
            store
                .begin_local_table("db-1", table, "[\"id\"]")
                .expect("table");
        }
        store
            .queue_cascade_keys(
                "db-1",
                &[CascadeKeyRecord {
                    child: "order_lines".to_owned(),
                    parent: "orders".to_owned(),
                    key_json: "[1]".to_owned(),
                }],
            )
            .expect("queue");
        let rename = super::TableRename {
            step: "server:7#1",
            probe_json: &|| Ok("{}".to_owned()),
            old_name_followed: false,
            tells_case_apart: false,
            now: "2026-12-22T00:00:00Z",
        };
        store
            .rename_table("db-1", "order_lines", "lines", &rename)
            .expect("rename child");
        store
            .rename_table("db-1", "orders", "purchases", &rename)
            .expect("rename parent");
        assert!(
            store
                .cascade_pending("db-1", "order_lines")
                .expect("old name")
                .keys
                .is_empty()
        );
        assert_eq!(
            store
                .cascade_pending("db-1", "lines")
                .expect("new name")
                .keys,
            vec![("purchases".to_owned(), "[1]".to_owned())]
        );
    }

    /// A transaction that reads and then writes must not be failed by a
    /// write another connection commits between the two. It holds the write
    /// lock from its first statement, so the other writer waits instead.
    #[test]
    fn a_read_then_write_transaction_holds_the_write_lock_from_its_start() {
        let directory = tempfile::tempdir().expect("directory");
        let path = directory.path().join("meta.db");
        let store = MetaStore::open(&path).expect("open");
        store.set_setting("k", "0").expect("seed");
        let other = rusqlite::Connection::open(&path).expect("second connection");
        other
            .busy_timeout(std::time::Duration::ZERO)
            .expect("no waiting");

        let transaction = store.connection.unchecked_transaction().expect("begin");
        let read: String = transaction
            .query_row("SELECT value FROM settings WHERE key = 'k'", [], |row| {
                row.get(0)
            })
            .expect("read");
        // Under a deferred transaction this write would commit, and the
        // update below would then fail with "database is locked".
        let error = other
            .execute("UPDATE settings SET value = 'other' WHERE key = 'k'", [])
            .expect_err("the other writer waits for the transaction");
        assert!(error.to_string().contains("locked"), "{error}");
        transaction
            .execute(
                "UPDATE settings SET value = ?1 WHERE key = 'k'",
                [format!("{read}+1")],
            )
            .expect("the transaction's own write");
        transaction.commit().expect("commit");
        other
            .execute(
                "UPDATE settings SET value = value || '!' WHERE key = 'k'",
                [],
            )
            .expect("the other writer goes next");
        let value: String = other
            .query_row("SELECT value FROM settings WHERE key = 'k'", [], |row| {
                row.get(0)
            })
            .expect("value");
        assert_eq!(value, "0+1!");
    }
}
