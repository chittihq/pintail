mod beside;
#[cfg(test)]
mod handover_tests;
mod key_order;
#[cfg(test)]
mod key_shape_tests;
mod layer;
#[cfg(test)]
mod layer_tests;
#[cfg(test)]
mod lifecycle_tests;
mod merge_inputs;
mod pile;
#[cfg(test)]
mod reopen_tests;
mod scan;
pub(crate) mod side_index;
mod snapshot;
mod statistics;
#[cfg(test)]
mod tie_tests;

pub(crate) use layer::{LayerIndexSlot, MemtableImage};
pub use scan::{
    ColumnValidity, DecodedColumn, PrewhereRanges, PrewhereSelect, ProjectedColumnChunk,
    ProjectedRow, ProjectedScan, ProjectedScanStream, ProjectedValueChunk, ScanStats, ValidityIter,
};
pub use side_index::{
    IndexKey, IndexLookup, IndexProbe, TextKeyFn, TextKeyer, override_side_index,
    side_index_cache_default, side_index_cache_limit, side_index_cache_usage, side_index_enabled,
    side_index_note, side_index_totals, side_index_trace,
};
pub use snapshot::{BackupArtifacts, BackupSegment, GroupedFoldSpan, TableSnapshot, VisibleRows};

use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    ops::{Bound, RangeBounds},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, Weak, atomic::AtomicUsize},
};

use fs2::FileExt;
use pintail_types::{KeyMode, KeyPart, PrimaryKey, StoredRow, TableSchema};

pub(crate) use merge_inputs::decoded_of_one;
use merge_inputs::{MergeInputs, Open, OpenInputs};
use pile::Weight;

use crate::{
    StoreError,
    manifest::{self, Manifest},
    memtable::Memtable,
    publication::Publisher,
    segment,
    wal::{FoundLog, RecoveredBatch, Wal, WalColumn},
};

const WAL_FILE: &str = "table.wal";
/// Row bytes past which one batch is stored as segments rather than through
/// the log and the memtable. Both of those hold a batch whole, so a batch of
/// any size cost its size in memory twice over, and one whose record passed
/// the log's replay limit could not be recovered at all.
const DIRECT_INGEST_BYTES: usize = 32 * 1024 * 1024;
/// Row bytes one staged segment holds.
const STAGED_SEGMENT_BYTES: usize = 32 * 1024 * 1024;
/// Segment IDs set aside each time staging runs out of them.
const STAGED_SEGMENT_IDS: u64 = 1024;

#[derive(Clone, Copy)]
enum AppendKeyPolicy {
    Generate,
    Preserve,
}
pub(crate) const WRITER_LOCK_FILE: &str = ".writer.lock";
const DEFAULT_MEMTABLE_BYTES: usize = 64 * 1024 * 1024;
const DEFAULT_BLOCK_ROWS: usize = 16 * 1024;
const DEFAULT_COMPACTION_FAN_IN: usize = 4;
// One flush of a default memtable yields a segment of a few hundred thousand
// rows, so both compaction bounds have to sit well above that: an input bound
// below the natural segment size rejects every window and stops compaction
// entirely, and an output bound below it splits one merge into more segments
// than it consumed.
const DEFAULT_MAX_COMPACTION_INPUT_ROWS: u64 = 8_000_000;
const DEFAULT_MAX_COMPACTION_ROWS: u64 = 4_000_000;
const DEFAULT_MAX_COMPACTION_OUTPUT_BYTES: usize = 128 * 1024 * 1024;
const DEFAULT_COMPACTION_FILE_PRESSURE: usize = 16;
const DEFAULT_COMPACTION_DISK_RESERVE_BYTES: u64 = 64 * 1024 * 1024;
const SIZE_TIER_RATIO: u64 = 4;
/// Segments one size-tier pass takes at most when the tier holds more than
/// the fan-in.
const MAX_WIDENED_FAN_IN: usize = 64;
/// Segments whose size one plan reads from their files at most, where the
/// process does not know it yet, and the reads that may take. A small file
/// takes one or two, one of many blocks some for each of them.
const ASKED_PER_PLAN: usize = 2048;
const READS_PER_PLAN: usize = 2 * ASKED_PER_PLAN;
static PROJECTED_SCAN_POOL: OnceLock<Result<rayon::ThreadPool, String>> = OnceLock::new();

/// Threads available to decode projected column chunks.
///
/// Callers size their prefetch width from this. The decode runs in this pool,
/// so a width below its thread count leaves threads idle for the whole scan -
/// which is what a hardcoded width of eight did on a sixteen-thread host.
pub fn projected_scan_width() -> usize {
    projected_scan_pool().map_or(1, rayon::ThreadPool::current_num_threads)
}

/// The scan pool's width when `PINTAIL_SCAN_THREADS` sets one; `None`
/// leaves it at the CPU count.
#[must_use]
pub fn scan_threads_setting() -> Option<usize> {
    std::env::var("PINTAIL_SCAN_THREADS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|threads| *threads > 0)
}

fn projected_scan_pool() -> Result<&'static rayon::ThreadPool, StoreError> {
    PROJECTED_SCAN_POOL
        .get_or_init(|| {
            // Overridable, because it was not. This pool is separate from the
            // one the executor uses, so `RAYON_NUM_THREADS` never reached it -
            // every thread sweep taken against this engine held scans at full
            // width while believing it was varying them, and the serial
            // fractions that came out described only the operators above the
            // scan. It is also a real tuning knob: two pools each sized to the
            // machine put twice the core count of runnable threads on it
            // whenever aggregation overlaps scanning.
            //
            // Stays at the CPU count by default. e65 measured a doubled pool
            // winning under the CPU quota a typical container deployment
            // runs under; e88 reproduced no such gain on bare metal, only
            // added scheduling contention, so there is nothing here to
            // weigh against leaving it alone (docs/design/
            // production-hardening-todo.md, section H; experiments/
            // RESULTS.md e88). Deployments that want the container quota's
            // benefit can still opt in with the env var.
            //
            // A doubled pool did surface a wrong answer under `tests/e2e`
            // while this was measured, but it is not this default's to
            // avoid: the same check failed again with the pool back at the
            // CPU count, at a different row and value, so the width is not
            // the cause (G14, e90).
            let threads = scan_threads_setting().unwrap_or_else(|| {
                std::thread::available_parallelism().map_or(1, std::num::NonZero::get)
            });
            rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                // A scan evaluates conditions of the statement here, and
                // whether on a worker or inline on the caller is rayon's
                // decision.
                .stack_size(STATEMENT_STACK_BYTES)
                .thread_name(|index| format!("pintail-scan-{index}"))
                .build()
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(|error| {
            StoreError::FormatLimit(format!("cannot initialize projected scan pool: {error}"))
        })
}

/// Stack of every thread that runs a statement: the runtime's, its blocking
/// ones, the parallel workers and the scan's.
///
/// Binding, planning and evaluating an expression all call themselves, and
/// the limits on how deep a statement gets are made for this, several times
/// over. A thread takes memory only for the part it has used. All of them
/// have the same, or how deep a statement could go would depend on where a
/// piece of its work happened to run.
pub const STATEMENT_STACK_BYTES: usize = 128 * 1024 * 1024;

/// WAL durability policy.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WalSync {
    /// Synchronize every accepted batch before returning.
    Always,
    /// Synchronize when [`TableStore::checkpoint`] is called.
    #[default]
    Checkpoint,
    /// Do not explicitly synchronize WAL writes.
    Off,
}

/// Storage settings fixed for the lifetime of an open table.
/// WAL header length (`MAGIC` + version byte); the truncation floor when a
/// transactional log holds no commit record at all.
const HEADER_LENGTH_FOR_TRUNCATION: u64 = 6;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StoreOptions {
    /// Memtable bytes that request a flush.
    pub memtable_bytes: usize,
    /// Target rows per segment block.
    pub block_rows: usize,
    /// WAL synchronization policy.
    pub wal_sync: WalSync,
    /// Number of similarly sized overlapping segments merged in one pass.
    pub compaction_fan_in: usize,
    /// Maximum total input rows admitted to one compaction pass.
    pub max_compaction_input_rows: u64,
    /// Maximum rows retained in one compaction output buffer and segment.
    pub max_compaction_rows: u64,
    /// Maximum bytes retained in one compaction output buffer and segment.
    /// Whichever of this and [`Self::max_compaction_rows`] is reached first
    /// closes the output segment, so wide rows cannot make the buffer grow
    /// with the row bound.
    pub max_compaction_output_bytes: usize,
    /// Live segment count above which key-adjacent files in one size tier are
    /// merged even when their key ranges do not overlap. Append-only sources
    /// produce nothing but disjoint segments, and without this they would
    /// never consolidate.
    pub compaction_file_pressure: usize,
    /// Free bytes that must remain after a merge writes its output. A merge
    /// holds its inputs until the new segments are published, so it needs
    /// their size again transiently; below this floor the pass is deferred
    /// rather than risking a full volume mid-write.
    pub compaction_disk_reserve_bytes: u64,
    /// Whether size-tier merges run on a background thread instead of
    /// inline on the ingest path.
    pub background_compaction: bool,
    /// Local writable-table mode: rows become visible only through
    /// [`TableStore::commit`], and recovery replays exactly the committed
    /// WAL prefix (docs/design/writable-mode.md, phase 1).
    pub transactional: bool,
}

/// Whether a replicated table's files hold a change applied after its copy,
/// read without opening the table.
///
/// A copy stores every row at version zero and writes no log record; a
/// change the table applies afterwards carries a version above zero and
/// passes through the log until a flush moves it into a segment. So a
/// published manifest recording any version above zero, or a log holding
/// any record, means a change was applied; neither means the table is still
/// exactly its copy. A recopy resets both. Only the manifest is decoded and
/// only the log's length read, so a caller can ask it of many tables while
/// they are open elsewhere.
///
/// # Errors
///
/// Returns an error when the manifest is corrupt or a file cannot be read.
pub fn changes_applied_at_rest(directory: &Path) -> Result<bool, StoreError> {
    if crate::manifest::highest_version_at_rest(directory)?.is_some_and(|version| version > 0) {
        return Ok(true);
    }
    crate::wal::holds_records(&directory.join(WAL_FILE))
}

/// The sizes an operator may override for every table of the process:
/// `PINTAIL_MEMTABLE_KB` (memtable bytes that request a flush),
/// `PINTAIL_COMPACTION_INPUT_ROWS` and `PINTAIL_COMPACTION_OUTPUT_ROWS` (the
/// rows one merge reads and the rows one of its outputs holds). Read once.
/// Small values make a modest table walk through every flush and merge
/// shape, which is what a crash harness needs to reach them in seconds.
#[must_use]
pub fn size_overrides() -> (Option<usize>, Option<u64>, Option<u64>) {
    static OVERRIDES: OnceLock<(Option<usize>, Option<u64>, Option<u64>)> = OnceLock::new();
    fn read(name: &str) -> Option<u64> {
        std::env::var(name)
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|value| *value > 0)
    }
    *OVERRIDES.get_or_init(|| {
        (
            read("PINTAIL_MEMTABLE_KB")
                .and_then(|kilobytes| usize::try_from(kilobytes.saturating_mul(1024)).ok()),
            read("PINTAIL_COMPACTION_INPUT_ROWS"),
            read("PINTAIL_COMPACTION_OUTPUT_ROWS"),
        )
    })
}

impl Default for StoreOptions {
    fn default() -> Self {
        let (memtable_bytes, input_rows, output_rows) = size_overrides();
        Self {
            memtable_bytes: memtable_bytes.unwrap_or(DEFAULT_MEMTABLE_BYTES),
            transactional: false,
            block_rows: DEFAULT_BLOCK_ROWS,
            wal_sync: WalSync::Checkpoint,
            compaction_fan_in: DEFAULT_COMPACTION_FAN_IN,
            max_compaction_input_rows: input_rows.unwrap_or(DEFAULT_MAX_COMPACTION_INPUT_ROWS),
            max_compaction_rows: output_rows.unwrap_or(DEFAULT_MAX_COMPACTION_ROWS),
            max_compaction_output_bytes: DEFAULT_MAX_COMPACTION_OUTPUT_BYTES,
            compaction_file_pressure: DEFAULT_COMPACTION_FILE_PRESSURE,
            compaction_disk_reserve_bytes: DEFAULT_COMPACTION_DISK_RESERVE_BYTES,
            background_compaction: true,
        }
    }
}

/// Result of accepting one atomic WAL batch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IngestOutcome {
    sequence: u64,
    accepted_rows: usize,
    visible_rows: usize,
    should_flush: bool,
}

impl IngestOutcome {
    /// Returns the WAL sequence assigned to this batch.
    #[must_use]
    pub fn sequence(self) -> u64 {
        self.sequence
    }

    /// Returns the number of validated and logged rows.
    #[must_use]
    pub fn accepted_rows(self) -> usize {
        self.accepted_rows
    }

    /// Returns rows that replaced an older or absent in-memory version.
    #[must_use]
    pub fn visible_rows(self) -> usize {
        self.visible_rows
    }

    /// Returns whether the configured memtable limit has been reached.
    #[must_use]
    pub fn should_flush(self) -> bool {
        self.should_flush
    }
}

/// Result of publishing the current memtable as an immutable segment.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FlushOutcome {
    row_count: usize,
    segment_path: Option<PathBuf>,
}

/// Result of publishing a sorted snapshot chunk directly as a segment.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BulkIngestOutcome {
    row_count: usize,
    segment_path: Option<PathBuf>,
}

impl BulkIngestOutcome {
    /// Returns the number of rows published into the immutable segment.
    #[must_use]
    pub const fn row_count(&self) -> usize {
        self.row_count
    }

    /// Returns the published segment, or `None` for an empty chunk.
    #[must_use]
    pub fn segment_path(&self) -> Option<&Path> {
        self.segment_path.as_deref()
    }
}

impl FlushOutcome {
    /// Returns the number of latest row versions written to the segment.
    #[must_use]
    pub fn row_count(&self) -> usize {
        self.row_count
    }

    /// Returns the published segment, or `None` when the memtable was empty.
    #[must_use]
    pub fn segment_path(&self) -> Option<&Path> {
        self.segment_path.as_deref()
    }
}

/// Current amount of immutable data eligible for one compaction pass.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CompactionStatus {
    segment_count: usize,
    eligible_segments: usize,
    debt_bytes: u64,
}

/// Point-in-time values exported by the storage metrics surface.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StorageMetrics {
    memtable_bytes: usize,
    layer_index_bytes: usize,
    segment_count: usize,
    compaction_debt_bytes: u64,
}

impl StorageMetrics {
    /// Returns the current mutable-table byte estimate.
    #[must_use]
    pub fn memtable_bytes(self) -> usize {
        self.memtable_bytes
    }

    /// Returns the bytes of the key index scans keep for the newer segments
    /// layered over this table's bases: resolved by the first scan to need
    /// it, dropped with the manifest generation that names those segments.
    #[must_use]
    pub fn layer_index_bytes(self) -> usize {
        self.layer_index_bytes
    }

    /// Returns live immutable segment count.
    #[must_use]
    pub fn segment_count(self) -> usize {
        self.segment_count
    }

    /// Returns bytes eligible for the next bounded compaction pass.
    #[must_use]
    pub fn compaction_debt_bytes(self) -> u64 {
        self.compaction_debt_bytes
    }
}

impl CompactionStatus {
    /// Returns all live segments in the pinned manifest generation.
    #[must_use]
    pub fn segment_count(self) -> usize {
        self.segment_count
    }

    /// Returns segments selected by the next size-tier pass.
    #[must_use]
    pub fn eligible_segments(self) -> usize {
        self.eligible_segments
    }

    /// Returns bytes that the next compaction pass must rewrite.
    #[must_use]
    pub fn debt_bytes(self) -> u64 {
        self.debt_bytes
    }
}

/// Result of one bounded size-tier compaction pass.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompactionOutcome {
    input_segments: usize,
    output_rows: usize,
    output_path: Option<PathBuf>,
    deferred: Option<&'static str>,
}

impl CompactionOutcome {
    /// Returns the number of segments replaced by this pass.
    #[must_use]
    pub fn input_segments(&self) -> usize {
        self.input_segments
    }

    /// Returns rows retained after version and tombstone resolution.
    #[must_use]
    pub fn output_rows(&self) -> usize {
        self.output_rows
    }

    /// Returns the replacement segment, if the merge retained any rows.
    #[must_use]
    pub fn output_path(&self) -> Option<&Path> {
        self.output_path.as_deref()
    }

    /// Returns why an eligible merge was not run, when one was skipped.
    #[must_use]
    pub fn deferred_reason(&self) -> Option<&'static str> {
        self.deferred
    }
}

struct RetiredGeneration {
    readers: Weak<Manifest>,
    paths: Vec<PathBuf>,
}

/// The single-writer handle for one physical table.
/// Hands every open store an identity no other open in this process
/// shares.
///
/// A table's directory and manifest generation do not identify the table:
/// a directory can be reclaimed, and what replaces it starts from an empty
/// manifest and walks the same generations, so two tables can present the
/// same `(directory, generation)` pair. Anything caching a result against
/// that pair needs this alongside it.
pub(crate) static STORE_INSTANCE: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

pub struct TableStore {
    /// This writer's claim on the table: it holds the table's writer lock,
    /// and hands it back to the process - or lets it go - when dropped.
    publication: Publisher,
    /// Distinguishes this open from any other, including an earlier table
    /// at the same path. Never persisted: a reopen is a new instance, and
    /// caches keyed on it correctly stop recognizing their old entries.
    instance: u64,
    directory: PathBuf,
    schema: TableSchema,
    options: StoreOptions,
    wal: Wal,
    memtable: Memtable,
    manifest: Arc<Manifest>,
    retired: Vec<RetiredGeneration>,
    /// The merge of the table's pile as last planned, and of which manifest.
    planned_pile: Option<(u64, CompactionPlan)>,
    last_sequence: u64,
    /// Highest committed local-transaction version (transactional mode).
    commit_version: u64,
    next_append_row_id: u64,
    table_id: u64,
    truncate_wal_on_flush: bool,
    /// In-flight background merge, at most one. The thread only reads
    /// immutable input segments and writes chunk files nothing references
    /// yet; publication happens on this handle's thread.
    background: Option<BackgroundMerge>,
    /// The most recent background-merge failure, surfaced for diagnostics;
    /// the merge itself is retried by the next eligible pass.
    last_background_error: Option<String>,
    /// Set by whoever must not wait for this table's merges to finish.
    merge_yield: Arc<std::sync::atomic::AtomicBool>,
    /// Whether the table was behind on its merges when the last one
    /// started, so falling behind is logged once and not per merge.
    merges_behind: bool,
    /// Segments written for a batch too large for the log and not yet
    /// named by a manifest: no reader sees them, and an open that finds
    /// them sweeps them as orphans.
    staged: Vec<segment::SegmentMeta>,
    /// Segment IDs reserved for staging and not yet used.
    staged_ids: std::ops::Range<u64>,
}

/// One background size-tier merge in flight. Dropped, it is stopped, and its
/// thread waited for.
pub(crate) struct BackgroundMerge {
    /// Taken once it was waited for.
    worker: Option<std::thread::JoinHandle<()>>,
    /// The outputs: one group for a merge, one per input for an upgrade.
    receiver: std::sync::mpsc::Receiver<Result<Vec<Vec<segment::SegmentMeta>>, StoreError>>,
    /// Set to have it end early, with nothing to publish.
    stop: Arc<std::sync::atomic::AtomicBool>,
    /// Alive while its thread may write.
    writes: std::sync::Weak<()>,
    input_files: Vec<String>,
    /// Tells it from every other merge of this process.
    number: u64,
    /// The segment IDs reserved for what it writes.
    ids: std::ops::Range<u64>,
    /// The most inputs the rewrite holds open at one key.
    depth: usize,
    /// Set for the rewrite of old-format segments into the current format:
    /// the bytes it rewrites.
    upgrade: Option<u64>,
    /// It only makes fewer files.
    for_fewer_files: bool,
    /// It is the upgrade of segments the planner asked to divide.
    divides: bool,
}

impl BackgroundMerge {
    /// The number of a merge about to start.
    fn next_number() -> u64 {
        static STARTED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        STARTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    /// Asks it to end early.
    pub(crate) fn stop(&self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Something that is there for as long as its thread may write, whoever
    /// has taken the merge over meanwhile.
    pub(crate) fn writes(&self) -> std::sync::Weak<()> {
        std::sync::Weak::clone(&self.writes)
    }

    /// Whether its thread is done, so that nothing waits for it.
    fn has_ended(&self) -> bool {
        self.worker
            .as_ref()
            .is_none_or(std::thread::JoinHandle::is_finished)
    }

    /// Waits for its thread to end.
    fn join(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for BackgroundMerge {
    fn drop(&mut self) {
        self.stop();
        self.join();
    }
}

/// The crash-consistency boundaries of one kind of background rewrite.
struct RewriteSites {
    after_reserve: &'static str,
    before_publish: &'static str,
    after_publish: &'static str,
}

const MERGE_SITES: RewriteSites = RewriteSites {
    after_reserve: "store.merge.after_reserve",
    before_publish: "store.merge.before_publish",
    after_publish: "store.merge.after_publish",
};

const UPGRADE_SITES: RewriteSites = RewriteSites {
    after_reserve: "store.upgrade.after_reserve",
    before_publish: "store.upgrade.before_publish",
    after_publish: "store.upgrade.after_publish",
};

/// Segment IDs one background rewrite reserves through a manifest publish.
const RESERVED_SEGMENT_IDS: u64 = 65_536;
/// How often a wait for a merge looks whether it was asked to end.
const STOP_NOTICED_WITHIN: std::time::Duration = std::time::Duration::from_millis(20);
/// Segment file bytes one upgrade rewrites at most, unless its first segment
/// alone is larger, so that one is a few seconds of work.
const UPGRADE_GROUP_BYTES: u64 = 64 * 1024 * 1024;
/// The same for segments written again in smaller blocks: this takes the
/// place of a merge, which reads as much.
const DIVIDED_AT_ONCE: u64 = 1024 * 1024 * 1024;

/// Counts the segment files the manifest at rest in `directory` names, by
/// the format version each was written in. Reads the manifest and each
/// file's header only, holds no lock, and skips a file removed while it
/// looked (a merge retired it).
///
/// # Errors
///
/// Returns an error when the manifest is corrupt or a segment's header
/// cannot be read.
pub fn segment_formats_at_rest(directory: &Path) -> Result<BTreeMap<u8, usize>, StoreError> {
    let mut formats = BTreeMap::new();
    for file_name in manifest::segment_files_at_rest(directory)? {
        match segment::written_as(&directory.join(&file_name)) {
            Ok(written) => *formats.entry(written.version).or_default() += 1,
            Err(StoreError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            }
            Err(error) => return Err(error),
        }
    }
    Ok(formats)
}

/// Of `column_ids`, the ones some live row of the segments the manifest at
/// rest in `directory` names reads as NULL - a NULL stored, or a segment
/// written before the column existed when it has no fill. Reads only the
/// manifest's segment statistics; the log's unflushed rows are not looked
/// at.
///
/// # Errors
///
/// Returns an error when the manifest is corrupt or cannot be read.
pub fn columns_with_null_rows_at_rest(
    directory: &Path,
    column_ids: &[u32],
) -> Result<Vec<u32>, StoreError> {
    manifest::columns_with_null_rows_at_rest(directory, column_ids)
}

/// How often an open starts over because the table changed under it.
const OPEN_ATTEMPTS: usize = 8;

/// Reads what a writer opening the table at `directory` starts from: its
/// manifest, every segment of it verified, and its log. Changes nothing, so
/// a caller that finds the directory replaced meanwhile can let go of it.
fn read_verified(
    directory: &Path,
    wal_path: &Path,
    schema: &TableSchema,
) -> Result<(Arc<Manifest>, FoundLog, crate::wal::Recovery), StoreError> {
    #[cfg(test)]
    snapshot::reached(snapshot::OpenStep::Claimed);
    let lineage = crate::publication::lineage(directory);
    let manifest = manifest::load(directory, schema)?;
    if manifest.schema_version < schema.version() {
        for meta in &manifest.segments {
            segment::read(directory, meta, schema)?;
        }
    } else {
        segment::verify_all(directory, &manifest.segments, schema, lineage)?;
    }
    #[cfg(test)]
    snapshot::reached(snapshot::OpenStep::ManifestRead);
    let (log, recovery) = FoundLog::look(wal_path)?;
    #[cfg(test)]
    snapshot::reached(snapshot::OpenStep::LogRead);
    Ok((manifest, log, recovery))
}

/// A table's log is cut back only after a manifest naming the flushed rows is
/// published, so a log that no longer starts at the first write proves a
/// manifest existed. Without it the open used to start an empty table, sweep
/// the flushed segments as orphans and serve the log's tail as the whole
/// table - losing every flushed row without an error. The caller refuses
/// instead, before anything is swept.
fn refuse_a_lost_manifest(
    directory: &Path,
    truncate_wal_on_flush: bool,
    recovery: &crate::wal::Recovery,
    table_id: u64,
) -> Result<(), StoreError> {
    if !truncate_wal_on_flush || directory.join(manifest::FILE_NAME).exists() {
        return Ok(());
    }
    let first = recovery
        .batches
        .iter()
        .filter(|batch| batch.table_id == table_id)
        .map(|batch| batch.sequence)
        .min();
    if first.is_some_and(|first| first > 1) {
        return Err(StoreError::corrupt_manifest(
            0,
            "the manifest is missing but the write-ahead log starts after rows that were already \
             flushed",
        ));
    }
    Ok(())
}

impl Drop for TableStore {
    fn drop(&mut self) {
        // Nobody waits for a merge of minutes to close a table: every other
        // table of a replication stream closes with it, and its next cycle
        // begins once they have. Where the lock stays with the process, the
        // merge goes on under it, and the next writer takes it over.
        //
        // Elsewhere the lock is held until the merge has ended: a subsequent
        // writer's orphan sweep must never race the old worker's
        // temporary-file rename. One that finishes is published before the
        // lock goes: a writer that closes with its merge thrown away, and
        // whose successor starts the same merge again, never gets one done.
        if self.publication.keeps_lock()
            && !self.asked_to_yield()
            && self
                .background
                .as_ref()
                .is_some_and(|merge| !merge.has_ended())
        {
            self.publication.merge = self.background.take();
        }
        self.settle_background_merge();
    }
}

impl TableStore {
    fn asked_to_yield(&self) -> bool {
        self.merge_yield.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Whether a merge or an upgrade of this table runs, one an earlier
    /// writer of it started included. One that has ended is published first.
    pub fn still_merging(&mut self) -> bool {
        self.running_merge().is_some()
    }

    /// Which merge or upgrade of this table runs, if any: a number no other
    /// one of this process has. One that has ended is published first.
    pub fn running_merge(&mut self) -> Option<u64> {
        if self
            .background
            .as_ref()
            .is_some_and(BackgroundMerge::has_ended)
        {
            self.settle_background_merge();
        }
        self.background.as_ref().map(|merge| merge.number)
    }

    /// Waits for the merge in flight and publishes what it wrote. A merge
    /// asked to yield ends early with nothing to publish.
    fn settle_background_merge(&mut self) {
        let Some(mut merge) = self.background.take() else {
            return;
        };
        let outcome = loop {
            if self.asked_to_yield() {
                merge.stop();
            }
            match merge.receiver.recv_timeout(STOP_NOTICED_WITHIN) {
                Ok(outcome) => break Some(outcome),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break None,
            }
        };
        merge.join();
        let (inputs, depth) = (merge.input_files.len(), merge.depth);
        let is_upgrade = merge.upgrade.is_some() && !merge.divides;
        match outcome {
            Some(Ok(outputs)) => {
                let (upgrade, folds) = (merge.upgrade, !merge.for_fewer_files);
                if let Err(error) = self.publish_merge(&merge.input_files, outputs, upgrade, folds)
                {
                    self.note_failed_rewrite(&error, inputs, depth, is_upgrade);
                } else {
                    let _ = self.reclaim_obsolete_segments();
                }
            }
            Some(Err(error)) => {
                self.note_failed_rewrite(&error, inputs, depth, is_upgrade);
            }
            None => {
                self.note_failed_rewrite(&thread_ended(), inputs, depth, is_upgrade);
            }
        }
    }

    /// Has this table's background merges stop early once `flag` is set,
    /// so closing the table does not wait for one. What a stopped merge
    /// wrote is swept at the next open and the merge is planned again.
    pub fn yield_merges_to(&mut self, flag: Arc<std::sync::atomic::AtomicBool>) {
        self.merge_yield = flag;
    }

    /// Moves this table's compaction forward when no write does: publishes
    /// a finished merge and starts the next one the table's segments call
    /// for. Returns whether a merge is now running.
    ///
    /// A flush does the same, which is all a table under steady writes
    /// needs; one whose writes stopped is left with the segments its last
    /// flushes wrote unless something calls this.
    ///
    /// # Errors
    ///
    /// Returns an error when a manifest cannot be published or segment
    /// metadata cannot be read.
    pub fn maintain(&mut self) -> Result<bool, StoreError> {
        if !self.options.background_compaction {
            if self.compact()?.input_segments() > 0 {
                self.reclaim_obsolete_segments()?;
            }
            return Ok(false);
        }
        if self.poll_background_merge()? {
            self.reclaim_obsolete_segments()?;
        }
        if self.background.is_none() {
            self.spawn_background_merge()?;
        }
        Ok(self.background.is_some())
    }

    /// Opens a table, exclusively claims its writer lock, and replays its WAL.
    ///
    /// # Errors
    ///
    /// Returns an error for filesystem failures, a competing writer, corrupt
    /// WAL bytes, or recovered rows that do not match the supplied schema.
    pub fn open(
        directory: impl AsRef<Path>,
        schema: TableSchema,
        options: StoreOptions,
    ) -> Result<Self, StoreError> {
        let directory = directory.as_ref().to_path_buf();
        let wal_path = directory.join(WAL_FILE);
        Self::open_with_wal(&directory, &wal_path, 0, schema, options, true)
    }

    #[allow(clippy::needless_pass_by_value)] // each attempt keeps its own
    pub(crate) fn open_with_wal(
        directory: &Path,
        wal_path: &Path,
        table_id: u64,
        schema: TableSchema,
        options: StoreOptions,
        truncate_wal_on_flush: bool,
    ) -> Result<Self, StoreError> {
        validate_store_options(options)?;
        std::fs::create_dir_all(directory)
            .map_err(|error| StoreError::io("create table directory", error))?;
        let directory = std::fs::canonicalize(directory)
            .map_err(|error| StoreError::io("canonicalize table directory", error))?;
        // A directory replaced while it was being opened is let go of, its
        // lock included, and the one in its place opened from the start.
        for _ in 0..OPEN_ATTEMPTS {
            if let Some(opened) = Self::open_claimed(
                &directory,
                wal_path,
                table_id,
                &schema,
                options,
                truncate_wal_on_flush,
            )? {
                return Ok(opened);
            }
        }
        Err(StoreError::FormatLimit(format!(
            "table directory was replaced during {OPEN_ATTEMPTS} writer-open attempts"
        )))
    }

    /// One attempt at an open: `None` when the directory was replaced while
    /// it was read. The lock, the manifest and the log are of one directory
    /// before anything is written or removed: each is read by its name while
    /// the lock file is held open, and the lock file still being the one
    /// under its name says no other directory took this one's place.
    #[allow(clippy::too_many_lines)] // one linear recovery sequence
    fn open_claimed(
        directory: &Path,
        wal_path: &Path,
        table_id: u64,
        schema: &TableSchema,
        options: StoreOptions,
        truncate_wal_on_flush: bool,
    ) -> Result<Option<Self>, StoreError> {
        let lock_path = directory.join(WRITER_LOCK_FILE);
        let mut publication = Publisher::claim(directory, &lock_path, || {
            let writer_lock = open_lock(&lock_path)?;
            lock_writer(&writer_lock, "lock table writer")?;
            Ok(writer_lock)
        })?;
        // Recovery can truncate the log or rewrite the manifest, and then
        // publishes once the open ends; an open that changed nothing a
        // reader reads - the usual case, and every replication cycle's -
        // leaves the generation alone. Swept orphans are files no manifest
        // names, so no reader ever read them.
        let opening = publication.publishing();
        let mut changed = false;

        let read = read_verified(directory, wal_path, schema);
        if !publication.holds(&lock_path) {
            // Whatever was read, or failed to be, may be of two tables.
            return Ok(None);
        }
        let (mut manifest, log, mut recovery) = read?;
        let mut wal = log.take(wal_path, options.wal_sync)?;
        let schema_upgrade = manifest.schema_version < schema.version();
        refuse_a_lost_manifest(directory, truncate_wal_on_flush, &recovery, table_id)?;
        if collapse_identical_segments(directory, &mut manifest)? {
            changed = true;
        }
        let being_written = publication.merge.as_ref().map(|merge| merge.ids.clone());
        remove_orphan_segments(directory, &manifest, &being_written.unwrap_or_default())?;
        let mut commit_version = manifest.committed_version;
        if options.transactional {
            // Rows after the last commit record were never acknowledged;
            // drop them from replay and from the log itself.
            let committed = recovery.last_commit;
            let committed_batches = committed.map_or(0, |commit| commit.batches);
            if recovery.batches.len() > committed_batches {
                recovery.batches.truncate(committed_batches);
                let offset =
                    committed.map_or(HEADER_LENGTH_FOR_TRUNCATION, |commit| commit.end_offset);
                changed = true;
                wal.truncate_to(offset)?;
            }
            // The dropped records are gone from the log, so their sequences
            // must be free again. Keeping the highest sequence ever written
            // leaves a gap the next write starts after, and a gap at the
            // very start of the log is indistinguishable from rows that were
            // flushed and whose manifest was lost: the table then refuses
            // every open (`refuse_a_lost_manifest`).
            recovery.last_sequence = committed.map_or(0, |commit| commit.sequence);
            if let Some(commit) = committed {
                commit_version = commit_version.max(commit.version);
            }
        }
        let recovery_last_sequence = recovery.last_sequence;
        let recovered_batches = recovery
            .batches
            .iter()
            .any(|batch| batch.table_id == table_id);
        let mut memtable = Memtable::default();
        for batch in recovery.batches {
            let RecoveredBatch {
                sequence,
                table_id: recovered_table_id,
                columns,
                rows,
            } = batch;
            if recovered_table_id != table_id {
                continue;
            }
            if sequence <= manifest.flushed_sequence {
                continue;
            }
            for row in rows {
                let row = adapt_recovered_row(schema, &columns, &row)?;
                memtable.apply(&row);
            }
        }
        if truncate_wal_on_flush
            && recovered_batches
            && recovery_last_sequence <= manifest.flushed_sequence
        {
            changed = true;
            wal.reset()?;
        }
        if schema_upgrade {
            changed = true;
            publish_schema_upgrade(directory, &mut manifest, schema)?;
        }
        let next_append_row_id = find_next_append_row_id(&manifest, schema, &memtable)?;
        if !options.transactional {
            // A replicated table keeps here the highest row version it has
            // ever flushed: a merge that drops a delete takes the delete's
            // version out of every segment, and what the table has applied
            // must not look lower for it.
            commit_version = manifest
                .segments
                .iter()
                .map(|segment| segment.max_version)
                .fold(commit_version, u64::max);
        }
        if !changed {
            opening.unchanged();
        }

        let background = publication.merge.take();
        let mut opened = Self {
            publication,
            instance: STORE_INSTANCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            directory: directory.to_path_buf(),
            schema: schema.clone(),
            options,
            wal,
            memtable,
            last_sequence: recovery_last_sequence.max(manifest.flushed_sequence),
            manifest,
            retired: Vec::new(),
            planned_pile: None,
            next_append_row_id,
            table_id,
            truncate_wal_on_flush,
            commit_version,
            background,
            last_background_error: None,
            merge_yield: Arc::default(),
            merges_behind: false,
            staged: Vec::new(),
            staged_ids: 0..0,
        };
        // A table without writes may see nobody ask again before it closes.
        opened.still_merging();
        Ok(Some(opened))
    }

    /// The highest committed local-transaction version.
    #[must_use]
    pub const fn commit_version(&self) -> u64 {
        self.commit_version
    }

    /// Durably commits one local transaction: the row batch and a commit
    /// record reach the log, one fsync makes both durable, and only then
    /// do the rows become visible. Rows are stamped with the assigned
    /// commit version. Returns that version.
    ///
    /// # Errors
    ///
    /// Returns an error on a non-transactional store, on validation
    /// failure, or when WAL I/O fails; a failed commit leaves nothing
    /// visible.
    pub fn commit(&mut self, rows: Vec<StoredRow>) -> Result<u64, StoreError> {
        if !self.options.transactional {
            return Err(StoreError::FormatLimit(
                "commit requires a transactional store".into(),
            ));
        }
        let version = self
            .commit_version
            .checked_add(1)
            .ok_or(StoreError::SequenceOverflow)?;
        let rows: Vec<StoredRow> = rows
            .into_iter()
            .map(|row| {
                StoredRow::new(
                    row.key().clone(),
                    row.values().to_vec(),
                    version,
                    row.is_deleted(),
                )
            })
            .collect();
        for row in &rows {
            self.schema.validate_row(row)?;
        }
        let sequence = self
            .last_sequence
            .checked_add(1)
            .ok_or(StoreError::SequenceOverflow)?;
        let _published = self.publication.publishing();
        if !rows.is_empty() {
            self.wal
                .append(sequence, self.table_id, &self.schema, &rows)?;
        }
        let commit_sequence = sequence
            .checked_add(1)
            .ok_or(StoreError::SequenceOverflow)?;
        self.wal.append_commit(commit_sequence, version)?;
        self.wal.sync_force()?;
        // Durable: apply and publish.
        for row in &rows {
            self.memtable.apply(row);
        }
        self.last_sequence = commit_sequence;
        self.commit_version = version;
        if self.memtable.estimated_bytes() >= self.options.memtable_bytes {
            self.flush()?;
            self.advance_compaction()?;
            self.reclaim_obsolete_segments()?;
        }
        Ok(version)
    }

    /// Validates and durably orders one atomic row batch.
    ///
    /// The WAL append completes before any row becomes visible to a new
    /// snapshot.
    ///
    /// # Errors
    ///
    /// Returns an error when validation, encoding, or WAL I/O fails.
    pub fn ingest(&mut self, rows: Vec<StoredRow>) -> Result<IngestOutcome, StoreError> {
        let sequence = self
            .last_sequence
            .checked_add(1)
            .ok_or(StoreError::SequenceOverflow)?;
        self.ingest_at_sequence_with_append_policy(sequence, rows, AppendKeyPolicy::Generate)
    }

    /// Validates and durably orders one polling-scan batch, dropping rows
    /// whose latest visible version already holds identical content before
    /// they reach the WAL (GOAL.md §5.1 no-op suppression). Polling re-reads
    /// the same rows every cycle; without suppression each cycle re-ingests
    /// unchanged data as new versions and storage balloons between
    /// compactions. Steady-state polling storage must match CDC's.
    ///
    /// # Errors
    ///
    /// Returns an error when validation, the point lookups, encoding, or
    /// WAL I/O fails.
    pub fn ingest_scan(&mut self, rows: Vec<StoredRow>) -> Result<IngestOutcome, StoreError> {
        if self.schema.key_mode() == KeyMode::AppendRowId {
            // Generated keys never collide with stored rows, so there is
            // nothing to suppress against.
            return self.ingest(rows);
        }
        let mut kept = Vec::with_capacity(rows.len());
        // A key read twice is compared with the stored row only until one of
        // its rows is kept: that one is what the next would replace.
        let mut written = std::collections::BTreeSet::new();
        for row in rows {
            if written.contains(row.key()) {
                kept.push(row);
            } else if !self.scan_row_is_noop(&row)? {
                written.insert(row.key().clone());
                kept.push(row);
            }
        }
        self.ingest(kept)
    }

    /// Whether a scan row's content matches its key's latest visible
    /// version: same deletion state and identical values. Non-matching and
    /// unknown keys must be ingested.
    fn scan_row_is_noop(&self, row: &StoredRow) -> Result<bool, StoreError> {
        // The memtable always holds the newest version of a key when it
        // holds the key at all.
        if let Some(current) = self.memtable.get(row.key()) {
            return Ok(current.is_deleted() == row.is_deleted() && current.values() == row.values());
        }
        let scan_memory = AtomicUsize::new(0);
        let budget = segment::ScanMemoryBudget::new(&scan_memory, usize::MAX);
        let mut best: Option<(u64, bool, usize, usize)> = None;
        for (segment_index, meta) in self.manifest.segments.iter().enumerate() {
            if row.key() < &meta.min_key || row.key() > &meta.max_key {
                continue;
            }
            if !segment::might_contain_key(&self.directory, meta, &self.schema, row.key())? {
                continue;
            }
            let headers = segment::read_row_headers_range(
                &self.directory,
                meta,
                &self.schema,
                row.key(),
                row.key(),
                &budget,
            )?;
            for header in headers.rows {
                if best
                    .as_ref()
                    .is_none_or(|(version, ..)| header.version >= *version)
                {
                    best = Some((
                        header.version,
                        header.deleted,
                        segment_index,
                        header.physical_index,
                    ));
                }
            }
        }
        let Some((_, deleted, segment_index, row_index)) = best else {
            return Ok(false);
        };
        if deleted != row.is_deleted() {
            return Ok(false);
        }
        if deleted {
            // Both sides are tombstones: re-ingesting one is a no-op.
            return Ok(true);
        }
        let projection = (0..self.schema.columns().len()).collect::<Vec<_>>();
        let fetch = segment::read_projected_rows(
            &self.directory,
            &self.manifest.segments[segment_index],
            &self.schema,
            &projection,
            &[row_index],
            &budget,
        )?;
        Ok(fetch.columns.len() == row.values().len()
            && fetch
                .columns
                .iter()
                .zip(row.values())
                .all(|(column, value)| column.first() == Some(value)))
    }

    /// Validates and durably orders one CDC batch.
    ///
    /// In append-row-ID mode, the caller-provided unsigned key is preserved so
    /// replay of the same deterministic source version remains idempotent.
    /// Snapshot and ordinary ingest continue to allocate local row IDs.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid rows, append keys, sequence overflow, or
    /// durable storage failure.
    pub fn ingest_cdc(&mut self, rows: Vec<StoredRow>) -> Result<IngestOutcome, StoreError> {
        let sequence = self
            .last_sequence
            .checked_add(1)
            .ok_or(StoreError::SequenceOverflow)?;
        self.ingest_at_sequence_with_append_policy(sequence, rows, AppendKeyPolicy::Preserve)
    }

    /// Validates and durably orders one batch of a change stream that may be
    /// reading again what this table already holds.
    ///
    /// A stream numbers its rows in commit order and resumes from its last
    /// checkpoint, which can lie behind what the tables stored: the rows in
    /// between arrive a second time, at the versions they had the first
    /// time, and not necessarily cut into the same batches. Applying an
    /// earlier part of them over the table as it is now is not harmless.
    /// The newest version wins wherever both versions of a key are still
    /// stored, but a delete that a merge has since dropped is no longer
    /// there to win: the replayed insert of its key would be the only
    /// version left, and the row would be visible again until the replayed
    /// delete arrived. So a row at or below the highest version this table
    /// has applied is not written at all. The table already holds its
    /// effect: a table takes each batch as one log record, so it holds a
    /// transaction's rows for it entirely or not at all.
    ///
    /// # Errors
    ///
    /// As [`Self::ingest_cdc`].
    pub fn ingest_cdc_in_order(
        &mut self,
        mut rows: Vec<StoredRow>,
    ) -> Result<IngestOutcome, StoreError> {
        let applied = self.applied_version();
        rows.retain(|row| row.version() > applied);
        self.ingest_cdc(rows)
    }

    /// The highest row version this replicated table has applied, whether
    /// or not a row of that version is still stored.
    #[must_use]
    pub fn applied_version(&self) -> u64 {
        self.commit_version
            .max(self.memtable.newest_version().unwrap_or(0))
    }

    pub(crate) fn ingest_at_sequence(
        &mut self,
        sequence: u64,
        rows: Vec<StoredRow>,
    ) -> Result<IngestOutcome, StoreError> {
        self.ingest_at_sequence_with_append_policy(sequence, rows, AppendKeyPolicy::Generate)
    }

    fn ingest_at_sequence_with_append_policy(
        &mut self,
        sequence: u64,
        mut rows: Vec<StoredRow>,
        append_key_policy: AppendKeyPolicy,
    ) -> Result<IngestOutcome, StoreError> {
        for row in &rows {
            self.schema.validate_row(row)?;
        }
        if rows.is_empty() {
            return Ok(IngestOutcome {
                sequence: self.last_sequence,
                accepted_rows: 0,
                visible_rows: 0,
                should_flush: false,
            });
        }
        if self.schema.key_mode() == KeyMode::AppendRowId {
            match append_key_policy {
                AppendKeyPolicy::Generate => {
                    for row in &mut rows {
                        let row_id = self.next_append_row_id;
                        self.next_append_row_id = self
                            .next_append_row_id
                            .checked_add(1)
                            .ok_or(StoreError::SequenceOverflow)?;
                        let storage_key = PrimaryKey::new(vec![KeyPart::UInt64(row_id)])?;
                        *row = StoredRow::new(
                            storage_key,
                            row.values().to_vec(),
                            row.version(),
                            row.is_deleted(),
                        );
                    }
                }
                AppendKeyPolicy::Preserve => self.preserve_append_keys(&rows)?,
            }
        }

        if sequence <= self.last_sequence {
            return Err(StoreError::FormatLimit(format!(
                "WAL sequence {sequence} must follow {}",
                self.last_sequence
            )));
        }
        // A merge that finished since the last write is published now rather
        // than at the next flush, which a table of small writes may not
        // reach for a long time.
        if self.background.is_some() && self.poll_background_merge()? {
            self.reclaim_obsolete_segments()?;
            // And the next merge starts behind it: one merge per flush
            // falls behind a table whose merges each leave several
            // segments, as a fold of one key range does.
            self.spawn_background_merge()?;
        }
        // A table that owns its log can store a batch as segments instead.
        // It does for one too large to hold twice in memory, and for one
        // whose record the log would refuse to replay.
        let direct = self.truncate_wal_on_flush && !self.options.transactional;
        let payload = if direct
            && rows
                .iter()
                .try_fold(0_usize, |bytes, row| {
                    let bytes = bytes.saturating_add(row.estimated_bytes());
                    (bytes <= DIRECT_INGEST_BYTES).then_some(bytes)
                })
                .is_none()
        {
            None
        } else {
            let payload = crate::wal::encode_batch(sequence, self.table_id, &self.schema, &rows)?;
            (!direct || payload.len() <= crate::wal::MAX_RECORD_LENGTH).then_some(payload)
        };
        let Some(payload) = payload else {
            let accepted_rows = rows.len();
            self.stage_rows(rows)?;
            self.publish_staged()?;
            return Ok(IngestOutcome {
                sequence: self.last_sequence,
                accepted_rows,
                visible_rows: accepted_rows,
                should_flush: false,
            });
        };
        let _published = self.publication.publishing();
        self.wal.append_encoded(&payload)?;
        drop(payload);

        let accepted_rows = rows.len();
        let visible_rows = rows
            .into_iter()
            .map(|row| usize::from(self.memtable.insert(row)))
            .sum();
        self.last_sequence = sequence;
        let should_flush = self.memtable.estimated_bytes() >= self.options.memtable_bytes;
        if should_flush {
            self.flush()?;
            self.advance_compaction()?;
            self.reclaim_obsolete_segments()?;
        }

        Ok(IngestOutcome {
            sequence,
            accepted_rows,
            visible_rows,
            should_flush,
        })
    }

    fn preserve_append_keys(&mut self, rows: &[StoredRow]) -> Result<(), StoreError> {
        for row in rows {
            let [KeyPart::UInt64(row_id)] = row.key().parts() else {
                return Err(StoreError::FormatLimit(
                    "CDC append key must contain one UInt64 component".to_owned(),
                ));
            };
            // A copy numbers its rows from zero, and one of them can go.
            if *row_id == 0 && !row.is_deleted() {
                return Err(StoreError::FormatLimit(
                    "CDC append key must be non-zero".to_owned(),
                ));
            }
            self.next_append_row_id = self
                .next_append_row_id
                .max(row_id.checked_add(1).ok_or(StoreError::SequenceOverflow)?);
        }
        Ok(())
    }

    /// Writes part of one CDC batch as segments no reader sees yet.
    ///
    /// A source transaction larger than memory arrives here a bounded piece
    /// at a time; [`Self::publish_staged`] then makes every piece visible in
    /// one manifest swap, so a reader sees the whole transaction on this
    /// table or none of it. Nothing staged survives a restart: the files are
    /// named by no manifest, and the next open sweeps them. The rows must be
    /// newer than everything the table holds, as a CDC batch's are; the
    /// memtable is flushed before the first piece so that stays true of it.
    ///
    /// Like [`Self::ingest_cdc_in_order`], this drops a row at or below the
    /// highest version the table has applied: a stream reading again what
    /// the table already holds. Staging does not move that version. The
    /// publication does, in the manifest swap that makes the pieces visible,
    /// so the table has applied a staged transaction entirely or not at all
    /// and a replay after a death in between stages every piece again.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid rows or append keys, on a table that
    /// shares its log or commits local transactions, or when a segment
    /// cannot be written.
    pub fn stage_cdc(&mut self, mut rows: Vec<StoredRow>) -> Result<(), StoreError> {
        if !self.truncate_wal_on_flush || self.options.transactional {
            return Err(StoreError::FormatLimit(
                "staging requires a table that owns its log".to_owned(),
            ));
        }
        let applied = self.applied_version();
        rows.retain(|row| row.version() > applied);
        for row in &rows {
            self.schema.validate_row(row)?;
        }
        if self.schema.key_mode() == KeyMode::AppendRowId {
            self.preserve_append_keys(&rows)?;
        }
        self.stage_rows(rows)
    }

    /// Whether pieces staged by [`Self::stage_cdc`] await publication.
    #[must_use]
    pub fn has_staged(&self) -> bool {
        !self.staged.is_empty()
    }

    /// Removes everything staged and not published.
    pub fn discard_staged(&mut self) {
        for meta in self.staged.drain(..) {
            // Best effort: a file left behind is an orphan the next open
            // sweeps, and its ID is never handed out again.
            let path = self.directory.join(&meta.file_name);
            let _ = std::fs::remove_file(&path);
            segment::forget_cached_blocks(&path);
        }
    }

    fn stage_rows(&mut self, mut rows: Vec<StoredRow>) -> Result<(), StoreError> {
        if rows.is_empty() {
            return Ok(());
        }
        if self.staged.is_empty() {
            // Scans take the memtable's version of a key as the newest, so
            // nothing older may stay there once newer rows sit in segments.
            self.flush()?;
        }
        rows.sort_by(|left, right| {
            left.key()
                .cmp(right.key())
                .then_with(|| left.version().cmp(&right.version()))
        });
        let mut piece: Vec<StoredRow> = Vec::new();
        let mut piece_bytes = 0_usize;
        for row in rows {
            if let Some(previous) = piece.last_mut()
                && previous.key() == row.key()
            {
                // Sorted by version within a key: the later one stands.
                *previous = row;
                continue;
            }
            if piece_bytes >= STAGED_SEGMENT_BYTES {
                self.stage_segment(&piece)?;
                piece.clear();
                piece_bytes = 0;
            }
            piece_bytes = piece_bytes.saturating_add(row.estimated_bytes());
            piece.push(row);
        }
        self.stage_segment(&piece)
    }

    fn stage_segment(&mut self, rows: &[StoredRow]) -> Result<(), StoreError> {
        if rows.is_empty() {
            return Ok(());
        }
        if self.staged_ids.is_empty() {
            // Reserved through a manifest publish, as a background merge
            // reserves its own: a flush or a merge between here and the
            // publication then never hands out an ID a staged file holds.
            let base = self.manifest.next_segment_id;
            let mut next_manifest = self.manifest.as_ref().clone();
            next_manifest.generation = next_manifest
                .generation
                .checked_add(1)
                .ok_or(StoreError::SequenceOverflow)?;
            next_manifest.next_segment_id = base
                .checked_add(STAGED_SEGMENT_IDS)
                .ok_or(StoreError::SequenceOverflow)?;
            let _published = self.publication.publishing();
            let next_manifest = Arc::new(next_manifest);
            manifest::publish(&self.directory, &next_manifest)?;
            self.staged_ids = base..next_manifest.next_segment_id;
            self.manifest = next_manifest;
        }
        let id = self.staged_ids.start;
        self.staged_ids.start += 1;
        let unique_keys = rows.iter().all(|row| !row.is_deleted());
        let segment = segment::write(
            &self.directory,
            id,
            &self.schema,
            rows,
            self.options.block_rows,
            segment::Compression::AdaptiveLz4,
            unique_keys,
        )?;
        self.staged.push(segment);
        Ok(())
    }

    /// Publishes every staged piece in one manifest swap. Returns how many
    /// segments joined the table.
    ///
    /// A piece whose bytes the table already holds is dropped rather than
    /// published twice: that is the replay of a transaction whose first
    /// publication a crash followed before the stream's checkpoint moved.
    ///
    /// # Errors
    ///
    /// Returns an error when the manifest cannot be published; the staged
    /// pieces are discarded and nothing of them is visible.
    pub fn publish_staged(&mut self) -> Result<usize, StoreError> {
        if self.staged.is_empty() {
            return Ok(0);
        }
        let staged = std::mem::take(&mut self.staged);
        let mut next_manifest = self.manifest.as_ref().clone();
        next_manifest.generation = next_manifest
            .generation
            .checked_add(1)
            .ok_or(StoreError::SequenceOverflow)?;
        next_manifest.epoch = next_manifest
            .epoch
            .checked_add(1)
            .ok_or(StoreError::SequenceOverflow)?;
        // The highest version the table has applied moves with the pieces,
        // in the same swap: before it none of them counts as applied, after
        // it all of them do.
        let applied = if self.options.transactional {
            self.commit_version
        } else {
            staged
                .iter()
                .map(|segment| segment.max_version)
                .fold(self.commit_version, u64::max)
        };
        next_manifest.committed_version = applied;
        let mut repeated = Vec::new();
        let mut published = 0;
        for segment in staged {
            let path = self.directory.join(&segment.file_name);
            let mut held = false;
            for meta in &self.manifest.segments {
                if same_segment_span(meta, &segment)
                    && same_file_contents(&self.directory.join(&meta.file_name), &path)?
                {
                    held = true;
                    break;
                }
            }
            if held {
                repeated.push(path);
            } else {
                next_manifest.segments.push(segment);
                published += 1;
            }
        }
        if published > 0 {
            let _published = self.publication.publishing();
            let next_manifest = Arc::new(next_manifest);
            if let Err(error) = manifest::publish(&self.directory, &next_manifest) {
                for segment in next_manifest.segments.iter().rev().take(published) {
                    let path = self.directory.join(&segment.file_name);
                    let _ = std::fs::remove_file(&path);
                    segment::forget_cached_blocks(&path);
                }
                return Err(error);
            }
            self.manifest = next_manifest;
            self.commit_version = applied;
        }
        for path in repeated {
            let _ = std::fs::remove_file(&path);
            segment::forget_cached_blocks(&path);
        }
        // A flush adds one segment and takes one compaction step; this
        // added several, and with merges running inline one step would
        // leave the table a few segments further behind every time.
        if !self.options.background_compaction {
            for _ in 0..published {
                self.advance_compaction()?;
            }
        }
        self.advance_compaction()?;
        self.reclaim_obsolete_segments()?;
        Ok(published)
    }

    /// Synchronizes accepted WAL bytes under the checkpoint policy.
    ///
    /// # Errors
    ///
    /// Returns an error when the operating system cannot synchronize the WAL.
    pub fn checkpoint(&mut self) -> Result<(), StoreError> {
        self.wal.sync()
    }

    /// Whether [`Self::checkpoint`] has something to do: rows of this table
    /// may be in its log and not on disk. Rows found in the log at open
    /// count, whoever wrote them may have ended before it synchronized them.
    #[must_use]
    pub const fn has_unsynced_rows(&self) -> bool {
        self.wal.has_unsynced()
    }

    /// Publishes a compatible metadata-only schema evolution.
    ///
    /// Existing rows are flushed first. Segment readers then project columns
    /// by stable ID: dropped columns disappear, while newly added nullable
    /// columns read as `NULL` in older segments.
    ///
    /// # Errors
    ///
    /// Returns an error when the version does not advance, physical key mode
    /// changes, an old segment is incompatible, or durable publication fails.
    pub fn evolve_schema(&mut self, schema: TableSchema) -> Result<(), StoreError> {
        if schema.version() <= self.schema.version() {
            return Err(StoreError::IncompatibleSchema(format!(
                "schema version {} must advance beyond {}",
                schema.version(),
                self.schema.version()
            )));
        }
        if schema.key_mode() != self.schema.key_mode() {
            return Err(StoreError::IncompatibleSchema(
                "physical key mode changed".to_owned(),
            ));
        }
        self.flush()?;
        // Every segment must read under the new schema. Its header and
        // column directory say whether it can; decoding every row of the
        // table to find out held the apply loop for as long as a full read
        // of the table took, on each schema change.
        for segment in &self.manifest.segments {
            segment::check_readable_under(&self.directory, segment, &schema)?;
        }
        let _published = self.publication.publishing();
        let mut next_manifest = self.manifest.as_ref().clone();
        next_manifest.layer_index = LayerIndexSlot::default();
        next_manifest.generation = next_manifest
            .generation
            .checked_add(1)
            .ok_or(StoreError::SequenceOverflow)?;
        next_manifest.epoch = next_manifest
            .epoch
            .checked_add(1)
            .ok_or(StoreError::SequenceOverflow)?;
        next_manifest.schema_version = schema.version();
        next_manifest.schema_fingerprint = segment::schema_fingerprint(&schema);
        let next_manifest = Arc::new(next_manifest);
        manifest::publish(&self.directory, &next_manifest)?;
        self.schema = schema;
        self.manifest = next_manifest;
        Ok(())
    }

    /// Publishes an empty table generation before a full resnapshot.
    ///
    /// Existing reader snapshots retain their old immutable segments until
    /// they are released. The WAL and mutable row state are discarded because
    /// the caller has already marked the source as requiring a full rebuild.
    ///
    /// # Errors
    ///
    /// Returns an error when the WAL cannot be reset, the empty manifest
    /// cannot be published, or obsolete segments cannot be reclaimed.
    pub fn reset_for_resnapshot(&mut self) -> Result<(), StoreError> {
        // Old inputs must no longer be read when reclaimed, and a completed
        // result must never be published into the new empty generation. This
        // stops the merge and waits for it.
        self.background = None;
        let _published = self.publication.publishing();
        self.wal.reset()?;
        let mut next_manifest = Manifest::empty(&self.schema);
        next_manifest.generation = self
            .manifest
            .generation
            .checked_add(1)
            .ok_or(StoreError::SequenceOverflow)?;
        next_manifest.epoch = self
            .manifest
            .epoch
            .checked_add(1)
            .ok_or(StoreError::SequenceOverflow)?;
        next_manifest.next_segment_id = self.manifest.next_segment_id;
        let next_manifest = Arc::new(next_manifest);
        manifest::publish(&self.directory, &next_manifest)?;

        self.memtable.clear();
        self.last_sequence = 0;
        self.next_append_row_id = 1;
        if !self.options.transactional {
            // The copy that follows starts the table's versions again.
            self.commit_version = 0;
        }
        let previous = std::mem::replace(&mut self.manifest, next_manifest);
        let paths = previous
            .segments
            .iter()
            .map(|segment| self.directory.join(&segment.file_name))
            .collect();
        self.retired.push(RetiredGeneration {
            readers: Arc::downgrade(&previous),
            paths,
        });
        self.reclaim_obsolete_segments()?;
        Ok(())
    }

    /// Publishes one initial-snapshot chunk directly as an immutable segment.
    ///
    /// This path bypasses both the WAL and memtable. It is intended only for
    /// source rows that can be replayed from a durable snapshot-chunk journal;
    /// normal CDC and polling writes must continue to use [`Self::ingest`].
    /// Rows are sorted here, and duplicate primary/unique keys within the
    /// chunk collapse to the greatest version before publication.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid rows, pending memtable data, or a failed
    /// checksummed segment/manifest publication.
    pub fn bulk_ingest_snapshot(
        &mut self,
        rows: Vec<StoredRow>,
    ) -> Result<BulkIngestOutcome, StoreError> {
        self.ingest_snapshot_chunk(rows, None)
    }

    /// Publishes one snapshot chunk that is the whole source content of the
    /// key range `covers`, retiring in the same manifest swap every earlier
    /// snapshot copy lying entirely inside that range.
    ///
    /// A resumed copy re-reads a range whenever its journal is behind the
    /// store: a crash between a chunk's publication and its journal entry, or
    /// a control plane restored from before the last chunks landed. Without
    /// the retirement the re-read chunk was published beside its first copy,
    /// the two segments overlapped key for key, and every scan of the table
    /// fell to the row-merging path for good. Only snapshot copies qualify
    /// (every row at version zero, no tombstones), so replicated changes are
    /// never dropped. With no rows the call only retires, which is how a copy
    /// that finds the source ends earlier than its last run removes the tail.
    ///
    /// # Errors
    ///
    /// As [`Self::bulk_ingest_snapshot`], and for rows outside `covers`.
    pub fn bulk_ingest_snapshot_covering(
        &mut self,
        rows: Vec<StoredRow>,
        covers: (Bound<PrimaryKey>, Bound<PrimaryKey>),
    ) -> Result<BulkIngestOutcome, StoreError> {
        if let Some(row) = rows.iter().find(|row| !covers.contains(row.key())) {
            return Err(StoreError::FormatLimit(format!(
                "snapshot chunk row {:?} lies outside the range the chunk covers",
                row.key()
            )));
        }
        self.ingest_snapshot_chunk(rows, Some(&covers))
    }

    #[allow(clippy::too_many_lines)] // one linear validate-write-publish sequence
    fn ingest_snapshot_chunk(
        &mut self,
        mut rows: Vec<StoredRow>,
        covers: Option<&(Bound<PrimaryKey>, Bound<PrimaryKey>)>,
    ) -> Result<BulkIngestOutcome, StoreError> {
        if self.has_pending_rows() {
            return Err(StoreError::FormatLimit(
                "direct snapshot ingest requires an empty memtable".to_owned(),
            ));
        }
        for row in &rows {
            self.schema.validate_row(row)?;
            if row.is_deleted() {
                return Err(StoreError::FormatLimit(
                    "direct snapshot ingest cannot contain tombstones".to_owned(),
                ));
            }
        }
        let mut superseded = covers.map_or_else(Vec::new, |covers| {
            self.manifest
                .segments
                .iter()
                .filter(|meta| {
                    meta.max_version == 0
                        && meta.unique_keys
                        && meta.smas.as_ref().is_none_or(|smas| smas.tombstones == 0)
                        && covers.contains(&meta.min_key)
                        && covers.contains(&meta.max_key)
                })
                .map(|meta| meta.file_name.clone())
                .collect::<Vec<_>>()
        });
        if rows.is_empty() && superseded.is_empty() {
            return Ok(BulkIngestOutcome {
                row_count: 0,
                segment_path: None,
            });
        }
        rows.sort_by(|left, right| {
            left.key()
                .cmp(right.key())
                .then_with(|| left.version().cmp(&right.version()))
        });
        if self.schema.key_mode() == KeyMode::AppendRowId {
            for row in &rows {
                if let [KeyPart::UInt64(row_id)] = row.key().parts() {
                    self.next_append_row_id = self.next_append_row_id.max(row_id.saturating_add(1));
                }
            }
        } else {
            let mut deduplicated: Vec<StoredRow> = Vec::with_capacity(rows.len());
            for row in rows {
                if let Some(previous) = deduplicated.last_mut()
                    && previous.key() == row.key()
                {
                    *previous = row;
                } else {
                    deduplicated.push(row);
                }
            }
            rows = deduplicated;
        }

        let _published = self.publication.publishing();
        let mut next_manifest = self.manifest.as_ref().clone();
        next_manifest.layer_index = LayerIndexSlot::default();
        next_manifest.generation = next_manifest
            .generation
            .checked_add(1)
            .ok_or(StoreError::SequenceOverflow)?;
        next_manifest.epoch = next_manifest
            .epoch
            .checked_add(1)
            .ok_or(StoreError::SequenceOverflow)?;
        let mut segment_path = None;
        if !rows.is_empty() {
            let segment = segment::write_spread(
                &self.directory,
                self.manifest.next_segment_id,
                &self.schema,
                &rows,
                self.options.block_rows,
                segment::Compression::AdaptiveLz4,
                true,
            )?;
            segment_path = Some(self.directory.join(&segment.file_name));
            // A chunk re-read from an unchanged source encodes to the same
            // bytes as its first copy, whatever its key type; that copy goes
            // too; dropping one of two identical files changes no answer.
            for meta in &self.manifest.segments {
                if !superseded.contains(&meta.file_name)
                    && same_segment_span(meta, &segment)
                    && same_file_contents(
                        &self.directory.join(&meta.file_name),
                        &self.directory.join(&segment.file_name),
                    )?
                {
                    superseded.push(meta.file_name.clone());
                }
            }
            next_manifest.next_segment_id = next_manifest
                .next_segment_id
                .checked_add(1)
                .ok_or(StoreError::SequenceOverflow)?;
            next_manifest.segments.push(segment);
        }
        next_manifest
            .segments
            .retain(|meta| !superseded.contains(&meta.file_name));
        let next_manifest = Arc::new(next_manifest);
        manifest::publish(&self.directory, &next_manifest)?;
        let previous = std::mem::replace(&mut self.manifest, next_manifest);
        if !superseded.is_empty() {
            self.retired.push(RetiredGeneration {
                readers: Arc::downgrade(&previous),
                paths: superseded
                    .iter()
                    .map(|file_name| self.directory.join(file_name))
                    .collect(),
            });
        }
        Ok(BulkIngestOutcome {
            row_count: rows.len(),
            segment_path,
        })
    }

    /// Row bytes held in memory and in the log, not yet in a segment: what
    /// the next open of this table has to replay.
    #[must_use]
    pub fn unflushed_bytes(&self) -> usize {
        self.memtable.estimated_bytes()
    }

    /// Bytes of this table's log: what its next open replays. More than
    /// [`Self::unflushed_bytes`] where the same rows were written again and
    /// again, since memory holds a row once and the log every version of it.
    ///
    /// # Errors
    ///
    /// Returns an error when the log cannot be inspected.
    pub fn log_bytes(&self) -> Result<u64, StoreError> {
        self.wal.length()
    }

    pub(crate) fn has_pending_rows(&self) -> bool {
        !self.memtable.is_empty()
    }

    pub(crate) fn last_sequence(&self) -> u64 {
        self.last_sequence
    }

    /// Publishes the current memtable as a checksummed immutable PTSEG file.
    ///
    /// The segment is synchronized before an atomic manifest swap. Only after
    /// that durable publication does Pintail clear memory and truncate the
    /// flushed WAL. Recovery therefore sees either the old WAL state or the
    /// new manifest state.
    ///
    /// # Errors
    ///
    /// Returns an error when segment encoding or durable publication fails.
    pub fn flush(&mut self) -> Result<FlushOutcome, StoreError> {
        // The rows themselves when no scan is reading them, not a copy: the
        // memtable is cleared once they are published, and gets them back if
        // they are not.
        let rows = self.memtable.take_rows();
        if rows.is_empty() {
            return Ok(FlushOutcome {
                row_count: 0,
                segment_path: None,
            });
        }
        let _published = self.publication.publishing();
        let segment_path = match self.publish_flushed(&rows) {
            Ok(path) => path,
            Err(error) => {
                self.memtable.restore(rows);
                return Err(error);
            }
        };
        self.memtable.clear();
        if self.truncate_wal_on_flush {
            self.wal.reset()?;
        }
        crash_point("store.flush.after_wal_reset")?;
        Ok(FlushOutcome {
            row_count: rows.len(),
            segment_path: Some(segment_path),
        })
    }

    /// Writes the memtable's rows as a segment and swaps in the manifest
    /// that names it.
    fn publish_flushed(&mut self, rows: &[StoredRow]) -> Result<PathBuf, StoreError> {
        // The memtable is a map, so a flush provably holds one row per key.
        // `unique_keys` also promises the segment carries no deletes, because
        // the columnar direct path it unlocks applies no tombstone filter — so
        // a flush that carries even one tombstone stays off the direct path.
        let unique_keys = rows.iter().all(|row| !row.is_deleted());
        let segment = segment::write_spread(
            &self.directory,
            self.manifest.next_segment_id,
            &self.schema,
            rows,
            self.options.block_rows,
            segment::Compression::AdaptiveLz4,
            unique_keys,
        )?;
        let segment_path = self.directory.join(&segment.file_name);
        crash_point("store.flush.after_segment")?;
        let mut next_manifest = self.manifest.as_ref().clone();
        next_manifest.generation = next_manifest
            .generation
            .checked_add(1)
            .ok_or(StoreError::SequenceOverflow)?;
        next_manifest.epoch = next_manifest
            .epoch
            .checked_add(1)
            .ok_or(StoreError::SequenceOverflow)?;
        next_manifest.flushed_sequence = self.last_sequence;
        if !self.options.transactional
            && let Some(newest) = self.memtable.newest_version()
        {
            self.commit_version = self.commit_version.max(newest);
        }
        next_manifest.committed_version = self.commit_version;
        next_manifest.next_segment_id = next_manifest
            .next_segment_id
            .checked_add(1)
            .ok_or(StoreError::SequenceOverflow)?;
        next_manifest.segments.push(segment);
        let next_manifest = Arc::new(next_manifest);
        manifest::publish(&self.directory, &next_manifest)?;
        crash_point("store.flush.after_manifest")?;

        self.manifest = next_manifest;
        Ok(segment_path)
    }

    /// Calculates the next size-tier compaction candidate and its byte debt.
    ///
    /// # Errors
    ///
    /// Returns an error when segment metadata or checksummed key ranges cannot
    /// be read.
    pub fn compaction_status(&self) -> Result<CompactionStatus, StoreError> {
        let plan = self.compaction_plan()?;
        Ok(CompactionStatus {
            segment_count: self.manifest.segments.len(),
            eligible_segments: plan.as_ref().map_or(0, |plan| plan.indices.len()),
            debt_bytes: plan.map_or(0, |plan| plan.debt_bytes),
        })
    }

    /// Returns memory, segment, and compaction-debt metric values.
    ///
    /// # Errors
    ///
    /// Returns an error when live segment sizes cannot be inspected.
    pub fn metrics(&self) -> Result<StorageMetrics, StoreError> {
        let compaction = self.compaction_status()?;
        Ok(StorageMetrics {
            memtable_bytes: self.memtable.estimated_bytes(),
            layer_index_bytes: self.manifest.layer_index.bytes(),
            segment_count: compaction.segment_count(),
            compaction_debt_bytes: compaction.debt_bytes(),
        })
    }

    /// The segments this table's manifest names.
    #[must_use]
    pub fn segment_count(&self) -> usize {
        self.manifest.segments.len()
    }

    /// Moves compaction forward without stalling ingest: publishes a
    /// finished background merge, spawns a new one when pressure calls for
    /// it, or falls back to the inline pass when backgrounding is off.
    fn advance_compaction(&mut self) -> Result<(), StoreError> {
        if !self.options.background_compaction {
            if self.manifest.segments.len() >= self.options.compaction_fan_in {
                self.compact()?;
            }
            return Ok(());
        }
        self.poll_background_merge()?;
        if self.background.is_none()
            && self.manifest.segments.len() >= self.options.compaction_fan_in
        {
            self.spawn_background_merge()?;
        }
        Ok(())
    }

    /// Publishes a background merge that has finished, if any, and says
    /// whether it did. Cheap when the merge is still running.
    fn poll_background_merge(&mut self) -> Result<bool, StoreError> {
        let Some(merge) = &self.background else {
            return Ok(false);
        };
        let outcome = match merge.receiver.try_recv() {
            Ok(outcome) => outcome,
            Err(std::sync::mpsc::TryRecvError::Empty) => return Ok(false),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                let (inputs, depth) = (merge.input_files.len(), merge.depth);
                let upgrade = merge.upgrade.is_some() && !merge.divides;
                self.background = None;
                self.note_failed_rewrite(&thread_ended(), inputs, depth, upgrade);
                return Ok(false);
            }
        };
        let Some(mut merge) = self.background.take() else {
            return Ok(false);
        };
        merge.join();
        let outputs = match outcome {
            Ok(outputs) => outputs,
            Err(error) => {
                // The merge is optional: unmerged segments still resolve by
                // streaming merge-on-read, and orphan chunk files are swept
                // at the next open. Record and move on.
                self.note_failed_rewrite(
                    &error,
                    merge.input_files.len(),
                    merge.depth,
                    merge.upgrade.is_some() && !merge.divides,
                );
                return Ok(false);
            }
        };
        self.publish_merge(
            &merge.input_files,
            outputs,
            merge.upgrade,
            !merge.for_fewer_files,
        )?;
        Ok(true)
    }

    /// Replaces a finished merge's inputs with its outputs in a new manifest.
    /// An upgrade's outputs come one group per input, and each group takes
    /// its input's place in the manifest's order, so nothing that orders
    /// segments sees the table change.
    fn publish_merge(
        &mut self,
        input_files: &[String],
        groups: Vec<Vec<segment::SegmentMeta>>,
        upgrade: Option<u64>,
        folds: bool,
    ) -> Result<(), StoreError> {
        let sites = if upgrade.is_some() {
            &UPGRADE_SITES
        } else {
            &MERGE_SITES
        };
        let inputs = input_files.iter().collect::<std::collections::HashSet<_>>();
        let mut next_manifest = self.manifest.as_ref().clone();
        next_manifest.layer_index = LayerIndexSlot::default();
        next_manifest.generation = next_manifest
            .generation
            .checked_add(1)
            .ok_or(StoreError::SequenceOverflow)?;
        next_manifest.epoch = next_manifest
            .epoch
            .checked_add(1)
            .ok_or(StoreError::SequenceOverflow)?;
        let retired_paths = next_manifest
            .segments
            .iter()
            .filter(|meta| inputs.contains(&meta.file_name))
            .map(|meta| self.directory.join(&meta.file_name))
            .collect::<Vec<_>>();
        // Publication removes exactly the merged inputs BY NAME: flushes
        // during the merge appended segments this filter must keep.
        if upgrade.is_some() {
            if retired_paths.is_empty() {
                // Every segment left the table while it was rewritten: the
                // copies are no longer the table's, and the next open
                // sweeps them.
                return Ok(());
            }
            for (file_name, outputs) in input_files.iter().zip(groups) {
                // One that left the table keeps its copy out the same way.
                if let Some(place) = next_manifest
                    .segments
                    .iter()
                    .position(|meta| &meta.file_name == file_name)
                {
                    next_manifest.segments.splice(place..=place, outputs);
                }
            }
        } else {
            let places = next_manifest
                .segments
                .iter()
                .enumerate()
                .filter(|(_, meta)| inputs.contains(&meta.file_name))
                .map(|(index, _)| index)
                .collect::<Vec<_>>();
            // Planned so, and segments only ever join the manifest behind
            // these. Checked again because publishing past this would change
            // what the table answers; the inputs still answer correctly, and
            // the next open sweeps the output.
            if places.len() != input_files.len()
                || self.changes_order(&next_manifest.segments, &places)
            {
                return Ok(());
            }
            replace_inputs(
                &mut next_manifest.segments,
                &places,
                groups.into_iter().flatten().collect(),
            );
        }
        let upgraded = retired_paths.len();
        let _published = self.publication.publishing();
        crash_point(sites.before_publish)?;
        let next_manifest = Arc::new(next_manifest);
        manifest::publish(&self.directory, &next_manifest)?;
        crash_point(sites.after_publish)?;
        let previous = std::mem::replace(&mut self.manifest, next_manifest);
        self.retired.push(RetiredGeneration {
            readers: Arc::downgrade(&previous),
            paths: retired_paths,
        });
        pile::note_success(&self.directory, folds && upgrade.is_none());
        if let Some(bytes) = upgrade {
            crate::maintenance::segments_upgraded(upgraded, bytes);
            self.note_upgrade_finished();
        }
        Ok(())
    }

    /// Logs, once, that the table holds no segment of an older format any
    /// more: called after each upgrade publishes.
    fn note_upgrade_finished(&self) {
        let current = segment::WRITTEN_SEGMENT_FORMAT;
        let remaining = self
            .manifest
            .segments
            .iter()
            .filter(|meta| {
                segment::written_as(&self.directory.join(&meta.file_name))
                    .is_ok_and(|written| written.version < current)
            })
            .count();
        if remaining == 0 {
            pintail_log::log_info!(
                "pintail store table {} finished upgrading: all {} segments are format {current}",
                self.directory.display(),
                self.manifest.segments.len()
            );
        }
    }

    /// Counts this table's segments by the format version each was written
    /// in.
    ///
    /// # Errors
    ///
    /// Returns an error when a segment's header cannot be read.
    pub fn segment_formats(&self) -> Result<BTreeMap<u8, usize>, StoreError> {
        let mut formats = BTreeMap::new();
        for meta in &self.manifest.segments {
            let written = segment::written_as(&self.directory.join(&meta.file_name))?;
            *formats.entry(written.version).or_default() += 1;
        }
        Ok(formats)
    }

    /// Reserves a range of segment IDs for a background rewrite through a
    /// manifest publish, so the reservation survives a restart mid-rewrite,
    /// and answers its first ID.
    fn reserve_segment_ids(&mut self, sites: &RewriteSites) -> Result<u64, StoreError> {
        let id_base = self.manifest.next_segment_id;
        let mut next_manifest = self.manifest.as_ref().clone();
        next_manifest.generation = next_manifest
            .generation
            .checked_add(1)
            .ok_or(StoreError::SequenceOverflow)?;
        next_manifest.next_segment_id = next_manifest
            .next_segment_id
            .checked_add(RESERVED_SEGMENT_IDS)
            .ok_or(StoreError::SequenceOverflow)?;
        let _published = self.publication.publishing();
        let next_manifest = Arc::new(next_manifest);
        manifest::publish(&self.directory, &next_manifest)?;
        crash_point(sites.after_reserve)?;
        self.manifest = next_manifest;
        Ok(id_base)
    }

    /// The segments, in manifest order, written in a format older than the
    /// one this build writes, as many as [`UPGRADE_GROUP_BYTES`] of files
    /// hold and at least one: each with its index, how it was written and
    /// its size.
    fn old_format_segments(&self) -> Result<Vec<(usize, segment::WrittenAs, u64)>, StoreError> {
        let mut group = Vec::new();
        let mut bytes = 0_u64;
        for (index, meta) in self.manifest.segments.iter().enumerate() {
            let path = self.directory.join(&meta.file_name);
            let written = segment::written_as(&path)?;
            if written.version >= segment::WRITTEN_SEGMENT_FORMAT {
                continue;
            }
            let size = std::fs::metadata(&path)
                .map_err(|error| StoreError::io("inspect segment for upgrade", error))?
                .len();
            if !group.is_empty() && bytes.saturating_add(size) > UPGRADE_GROUP_BYTES {
                break;
            }
            bytes = bytes.saturating_add(size);
            group.push((index, written, size));
        }
        Ok(group)
    }

    /// Starts rewriting segments written in an older format into the
    /// format this build writes - a group of them in manifest order, up to
    /// [`UPGRADE_GROUP_BYTES`] of files - on the background merge thread
    /// and through the merge's own path: the same slot, pacing and write
    /// budget, the same reserved IDs, the same publication. Each segment
    /// is rewritten alone and its output takes its place. Readers keep the
    /// snapshot they hold; an old file goes once its last reader has.
    ///
    /// Returns whether an upgrade is now running. None starts while a merge
    /// is in flight or the planner has one to run - a merge writes its
    /// inputs in the current format anyway - when the volume cannot hold
    /// the rewrite beside its inputs, or when every segment is current.
    ///
    /// A rewrite keeps the segment's rows: one per key, as a merge of it
    /// alone would, with deletes dropped only where nothing outside it
    /// could hold what they delete. A segment written zstd-compressed (a
    /// whole-table merge's output) is written zstd-compressed again.
    ///
    /// # Errors
    ///
    /// Returns an error when a manifest cannot be published or segment
    /// metadata cannot be read.
    pub fn start_segment_upgrade(&mut self) -> Result<bool, StoreError> {
        if self.poll_background_merge()? {
            self.reclaim_obsolete_segments()?;
        }
        if self.background.is_some() || self.compaction_plan()?.is_some() {
            return Ok(false);
        }
        let group = self.old_format_segments()?;
        if group.is_empty() {
            return Ok(false);
        }
        self.rewrite_each(&group, None)
    }

    /// Writes each segment of `group` again on its own, on a background
    /// thread. The rows and their versions are what they were and the output
    /// takes the place of its segment, so nothing that orders segments sees
    /// the table change. `open` is what one of them holds in memory, where
    /// that is much.
    fn rewrite_each(
        &mut self,
        group: &[(usize, segment::WrittenAs, u64)],
        open: Option<Open>,
    ) -> Result<bool, StoreError> {
        let bytes = group.iter().map(|(_, _, size)| *size).sum::<u64>();
        let available = fs2::available_space(&self.directory)
            .map_err(|error| StoreError::io("inspect free space for upgrade", error))?;
        if available < bytes.saturating_add(self.options.compaction_disk_reserve_bytes) {
            return Ok(false);
        }
        let divides = open.is_some();
        let open_inputs = open.map(|open| OpenInputs::take(open, self.schema.columns().len()));
        if open_inputs.as_ref().is_some_and(Option::is_none) {
            return Ok(false);
        }
        let jobs = group
            .iter()
            .map(|(index, written, _)| {
                let compression = if written.zstd {
                    segment::Compression::Zstd
                } else {
                    segment::Compression::AdaptiveLz4
                };
                (
                    self.manifest.segments[*index].clone(),
                    compression,
                    merge_drops_tombstones(&self.manifest.segments, &[*index]),
                )
            })
            .collect::<Vec<_>>();
        pintail_log::log_debug!(
            "pintail store table {} rewrites {} segments one by one in format {} ({bytes} bytes)",
            self.directory.display(),
            jobs.len(),
            segment::WRITTEN_SEGMENT_FORMAT,
        );
        let input_files = jobs
            .iter()
            .map(|(meta, _, _)| meta.file_name.clone())
            .collect::<Vec<_>>();
        let id_base = self.reserve_segment_ids(&UPGRADE_SITES)?;
        let directory = self.directory.clone();
        let schema = self.schema.clone();
        let options = self.options;
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(self.asked_to_yield()));
        let yield_flag = Arc::clone(&stop);
        let writing = Arc::new(());
        let writes = Arc::downgrade(&writing);
        let (sender, receiver) = std::sync::mpsc::channel();
        let running = crate::maintenance::UpgradeRunning::start();
        // An upgrade is never behind: it paces itself under statements.
        let mut ticket = crate::maintenance::MergeTicket::queue(bytes, false);
        let worker = std::thread::Builder::new()
            .name("pintail-upgrade".to_owned())
            .spawn(move || {
                let result = if ticket.admit(&yield_flag) {
                    let mut next_id = id_base;
                    jobs.iter()
                        .map(|(meta, compression, drop_tombstones)| {
                            let outputs = run_background_merge(
                                &directory,
                                &schema,
                                options,
                                std::slice::from_ref(meta),
                                *compression,
                                *drop_tombstones,
                                None,
                                next_id,
                                &yield_flag,
                                &mut ticket,
                            )?;
                            next_id = next_id
                                .checked_add(u64::try_from(outputs.len()).unwrap_or(u64::MAX))
                                .ok_or(StoreError::SequenceOverflow)?;
                            Ok(outputs)
                        })
                        .collect::<Result<Vec<_>, StoreError>>()
                } else {
                    Err(merge_yielded())
                };
                drop(open_inputs);
                drop(ticket);
                drop(running);
                let _ = sender.send(result);
                drop(writing);
            })
            .map_err(|error| StoreError::io("spawn segment upgrade thread", error))?;
        self.background = Some(BackgroundMerge {
            worker: Some(worker),
            receiver,
            stop,
            writes,
            input_files,
            number: BackgroundMerge::next_number(),
            ids: id_base..id_base.saturating_add(RESERVED_SEGMENT_IDS),
            depth: 1,
            upgrade: Some(bytes),
            for_fewer_files: false,
            divides,
        });
        Ok(true)
    }

    /// One pass of the segment-upgrade sweep over the tables of a
    /// replication cycle, whichever way the cycle replicates: starts an
    /// upgrade ([`Self::start_segment_upgrade`]) on some of `stores`, taken
    /// in the order given, until `limit` of them have one running, those an
    /// earlier pass started included. Answers how many it started.
    ///
    /// A table with nothing old, a merge of its own to run, or no room on
    /// its volume is passed over. So is one whose upgrade failed to start:
    /// its old segments still answer correctly and a later pass tries
    /// again, so the failure goes to `deferred` and the pass moves on.
    pub fn start_segment_upgrades<'a>(
        stores: impl IntoIterator<Item = &'a mut Self>,
        limit: usize,
        mut deferred: impl FnMut(&Self, &StoreError),
    ) -> usize {
        let mut stores = stores.into_iter().collect::<Vec<_>>();
        let running = stores
            .iter_mut()
            .map(|store| usize::from(store.upgrade_runs()))
            .sum::<usize>();
        let mut started = 0;
        for store in stores {
            if running + started >= limit {
                break;
            }
            match store.start_segment_upgrade() {
                Ok(true) => started += 1,
                Ok(false) => {}
                Err(error) => deferred(store, &error),
            }
        }
        started
    }

    /// Whether an upgrade of this table's segments runs.
    fn upgrade_runs(&mut self) -> bool {
        self.still_merging()
            && self
                .background
                .as_ref()
                .is_some_and(|merge| merge.upgrade.is_some())
    }

    /// Starts a size-tier merge on a background thread. The thread reads
    /// immutable inputs and writes chunk files nothing references; segment
    /// IDs come from a range reserved here so concurrent flushes never
    /// collide with them.
    fn spawn_background_merge(&mut self) -> Result<(), StoreError> {
        let Some(plan) = self.compaction_step()? else {
            return Ok(());
        };
        if !plan.divides {
            return self.spawn_planned_merge(&plan);
        }
        // One table at a time: a block may be larger than its share.
        if crate::maintenance::upgrades_running() > 0 {
            return Ok(());
        }
        let mut group = Vec::with_capacity(plan.indices.len());
        for index in &plan.indices {
            let meta = &self.manifest.segments[*index];
            let written = segment::written_as(&self.directory.join(&meta.file_name))?;
            group.push((*index, written, self.segment_length(meta)?));
        }
        self.rewrite_each(&group, Some(plan.open)).map(|_| ())
    }

    /// Starts the merge this table's pile of small files calls for, if it has
    /// one and no merge runs already, and says whether it did. It only makes
    /// fewer files; what folds changes into their bases is [`Self::maintain`].
    ///
    /// # Errors
    ///
    /// Returns an error when a manifest cannot be published or a segment
    /// cannot be read.
    pub fn merge_pile(&mut self) -> Result<bool, StoreError> {
        if self.background.is_some() {
            return Ok(false);
        }
        // The one just planned to rank the tables, if nothing changed since.
        let plan = match self.planned_pile.take() {
            Some((generation, plan)) if generation == self.manifest.generation => plan,
            _ => match self.pile_plan()? {
                Some(plan) => plan,
                None => return Ok(false),
            },
        };
        if !self.options.background_compaction {
            let merged = self.merge_inline(&plan)?.input_segments() > 0;
            self.reclaim_obsolete_segments()?;
            return Ok(merged);
        }
        self.spawn_planned_merge(&plan)?;
        Ok(self.background.is_some())
    }

    /// The small files of a pile that [`Self::merge_pile`] would make fewer.
    /// Zero without one, or while a merge of the table runs.
    ///
    /// # Errors
    ///
    /// Returns an error when the size of a segment file cannot be read.
    pub fn pile_files(&mut self) -> Result<usize, StoreError> {
        if self.background.is_some() {
            return Ok(0);
        }
        let plan = self.pile_plan()?;
        let waiting = plan.as_ref().map_or(0, |plan| plan.waiting);
        self.planned_pile = plan.map(|plan| (self.manifest.generation, plan));
        Ok(waiting)
    }

    /// Whether `plan` is one of a table that is behind on merges; says so in the
    /// log when it was not before.
    fn note_behind(&mut self, plan: &CompactionPlan) -> bool {
        // A pass this wide is one the planner widened because segments
        // arrive faster than merges retire them. It runs ahead of the
        // statements it would otherwise give way to: every read of the
        // table pays for each of those files, and a merge that keeps
        // yielding never catches up.
        let behind = plan.catching_up
            || (!plan.for_fewer_files && plan.indices.len() >= crate::maintenance::BEHIND_INPUTS);
        if behind && !self.merges_behind {
            pintail_log::log_info!(
                "pintail store table {} is behind on merges: {} of {} segments, {} bytes, in \
                 the next merge; merging without yielding to statements until it catches up",
                self.directory.display(),
                plan.indices.len(),
                self.manifest.segments.len(),
                plan.debt_bytes
            );
        }
        self.merges_behind = behind;
        behind
    }

    fn spawn_planned_merge(&mut self, plan: &CompactionPlan) -> Result<(), StoreError> {
        if self.changes_order(&self.manifest.segments, &plan.indices) {
            return Ok(());
        }
        if !self.merge_fits_on_disk(plan)? {
            return Ok(());
        }
        // Taken before anything is written for the merge, and given back
        // wherever it does not start.
        let unknown = plan
            .indices
            .iter()
            .any(|index| self.manifest.segments[*index].known_decoded().is_none());
        let mut open = plan.open;
        if unknown {
            open.decoded = decoded_of_one();
        }
        let Some(mut open_inputs) = OpenInputs::take(open, self.schema.columns().len()) else {
            return Ok(());
        };
        let behind = self.note_behind(plan);
        let full_merge = plan.indices.len() == self.manifest.segments.len();
        let drop_tombstones = merge_drops_tombstones(&self.manifest.segments, &plan.indices);
        let window = plan.window.clone();
        if window.is_some() {
            pintail_log::log_debug!(
                "pintail store compaction folds one key range of a cluster: {} of {} segments",
                plan.indices.len(),
                self.manifest.segments.len()
            );
        }
        let input_metas = plan
            .indices
            .iter()
            .map(|index| self.manifest.segments[*index].clone())
            .collect::<Vec<_>>();
        let input_files = input_metas
            .iter()
            .map(|meta| meta.file_name.clone())
            .collect::<Vec<_>>();
        let id_base = self.reserve_segment_ids(&MERGE_SITES)?;
        let compression = if full_merge {
            segment::Compression::Zstd
        } else {
            segment::Compression::AdaptiveLz4
        };
        let directory = self.directory.clone();
        let schema = self.schema.clone();
        let options = self.options;
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(self.asked_to_yield()));
        let yield_flag = Arc::clone(&stop);
        let writing = Arc::new(());
        let writes = Arc::downgrade(&writing);
        let (sender, receiver) = std::sync::mpsc::channel();
        // Queued here, so the merge's bytes are pending from now; the
        // worker waits its turn among the other tables' merges.
        let mut ticket = crate::maintenance::MergeTicket::queue(plan.debt_bytes, behind);
        let worker = std::thread::Builder::new()
            .name("pintail-compaction".to_owned())
            .spawn(move || {
                let result = if ticket.admit(&yield_flag) {
                    let sized = if unknown {
                        sizes_allow(&directory, &schema, options, &input_metas, &yield_flag)
                            .map(|open| open_inputs.keep(open))
                    } else {
                        Ok(())
                    };
                    sized.and_then(|()| {
                        run_background_merge(
                            &directory,
                            &schema,
                            options,
                            &input_metas,
                            compression,
                            drop_tombstones,
                            window.as_ref(),
                            id_base,
                            &yield_flag,
                            &mut ticket,
                        )
                    })
                } else {
                    Err(merge_yielded())
                };
                drop(open_inputs);
                drop(ticket);
                // Whoever holds the table's writer lock holds this merge:
                // the lock goes only after this thread.
                let _ = sender.send(result.map(|outputs| vec![outputs]));
                drop(writing);
            })
            .map_err(|error| StoreError::io("spawn compaction thread", error))?;
        self.background = Some(BackgroundMerge {
            worker: Some(worker),
            receiver,
            stop,
            writes,
            input_files,
            number: BackgroundMerge::next_number(),
            ids: id_base..id_base.saturating_add(RESERVED_SEGMENT_IDS),
            depth: plan.open.inputs,
            upgrade: None,
            for_fewer_files: plan.for_fewer_files,
            divides: false,
        });
        plan.note_begun(&self.directory);
        Ok(())
    }

    /// Runs one bounded size-tier merge of similarly sized overlapping files.
    ///
    /// A merge that covers the complete manifest writes zstd at the coldest
    /// tier. A merge drops tombstones when nothing left out of it could hold
    /// an older version of a key they delete (see `merge_drops_tombstones`);
    /// otherwise it keeps them to suppress those versions.
    ///
    /// # Errors
    ///
    /// Returns an error when input validation, output writing, or atomic
    /// manifest publication fails.
    pub fn compact(&mut self) -> Result<CompactionOutcome, StoreError> {
        if self.background.is_some() {
            self.poll_background_merge()?;
            if self.background.is_some() {
                return Ok(CompactionOutcome {
                    input_segments: 0,
                    output_rows: 0,
                    output_path: None,
                    deferred: Some("a background merge is in flight"),
                });
            }
        }
        let Some(plan) = self.compaction_step()? else {
            return Ok(CompactionOutcome {
                input_segments: 0,
                output_rows: 0,
                output_path: None,
                deferred: None,
            });
        };
        self.merge_inline(&plan)
    }

    /// Whether a merge of `inputs` would carry a row past one of the same
    /// version, which has to stay the later of the two. No plan does. This is
    /// the net under all of them: such a merge does not run and its output
    /// is not published, and the table plans none for a while.
    fn changes_order(&self, segments: &[segment::SegmentMeta], inputs: &[usize]) -> bool {
        if passed_by(segments, inputs).is_empty() {
            return false;
        }
        pile::note_discarded(&self.directory);
        pintail_log::log_error!(
            "pintail store table {} discarded a merge of {} segments: its output would \
             change the order rows of one version are read in",
            self.directory.display(),
            inputs.len()
        );
        true
    }

    #[allow(clippy::too_many_lines)]
    fn merge_inline(&mut self, plan: &CompactionPlan) -> Result<CompactionOutcome, StoreError> {
        if plan.divides {
            let mut all = CompactionOutcome {
                input_segments: 0,
                output_rows: 0,
                output_path: None,
                deferred: None,
            };
            // From the last on, so that the places of the others stay theirs.
            for index in plan.indices.iter().rev() {
                let one = self.merge_inline(&CompactionPlan {
                    indices: vec![*index],
                    open: plan.open,
                    ..CompactionPlan::default()
                })?;
                all.input_segments += one.input_segments;
                all.output_rows += one.output_rows;
            }
            return Ok(all);
        }
        if self.changes_order(&self.manifest.segments, &plan.indices) {
            return Ok(CompactionOutcome {
                input_segments: 0,
                output_rows: 0,
                output_path: None,
                deferred: Some("the planned merge would change the order of rows"),
            });
        }
        if !self.merge_fits_on_disk(plan)? {
            // Correctness does not depend on merging: the unmerged segments
            // still resolve through streaming merge-on-read. Filling the
            // volume mid-write would put that at risk, so defer instead.
            return Ok(CompactionOutcome {
                input_segments: 0,
                output_rows: 0,
                output_path: None,
                deferred: Some("free disk space cannot cover the planned merge"),
            });
        }
        let Some(_open_inputs) = OpenInputs::take(plan.open, self.schema.columns().len()) else {
            return Ok(CompactionOutcome {
                input_segments: 0,
                output_rows: 0,
                output_path: None,
                deferred: Some("the merges running leave too little to open"),
            });
        };
        let full_merge = plan.indices.len() == self.manifest.segments.len();
        let drop_tombstones = merge_drops_tombstones(&self.manifest.segments, &plan.indices);
        let _published = self.publication.publishing();
        let input_metas = plan
            .indices
            .iter()
            .map(|index| self.manifest.segments[*index].clone())
            .collect::<Vec<_>>();
        let mut inputs = MergeInputs::new(&self.directory, &self.schema, input_metas, None)?;

        let mut next_manifest = self.manifest.as_ref().clone();
        next_manifest.layer_index = LayerIndexSlot::default();
        next_manifest.generation = next_manifest
            .generation
            .checked_add(1)
            .ok_or(StoreError::SequenceOverflow)?;
        next_manifest.epoch = next_manifest
            .epoch
            .checked_add(1)
            .ok_or(StoreError::SequenceOverflow)?;
        let retired_paths = plan
            .indices
            .iter()
            .map(|index| {
                self.directory
                    .join(&self.manifest.segments[*index].file_name)
            })
            .collect::<Vec<_>>();

        let compression = if full_merge {
            segment::Compression::Zstd
        } else {
            segment::Compression::AdaptiveLz4
        };
        let output_row_limit =
            usize::try_from(self.options.max_compaction_rows).unwrap_or(usize::MAX);
        let mut rows = Vec::with_capacity(output_row_limit.min(64 * 1024));
        let mut output_rows = 0_usize;
        let mut buffered_bytes = 0_usize;
        let mut output_path = None;
        let window = plan.window.as_ref();
        let mut was_inside = false;
        let mut over_bases = OverBases::default();
        while let Some(winner) = inputs.next_winner()? {
            // A windowed merge closes its output at each boundary of the
            // window and drops deletes only inside it.
            let inside = in_merge_window(window, winner.key());
            let boundary = window.is_some_and(|window| {
                let first = rows.is_empty() || inside != was_inside;
                (!inside && over_bases.closes_before(&window.left_out, &winner, first))
                    || inside != was_inside
            });
            if boundary && !rows.is_empty() {
                let path = write_compaction_chunk(
                    &self.directory,
                    &self.schema,
                    self.options.block_rows,
                    compression,
                    &mut next_manifest,
                    &rows,
                )?;
                output_path.get_or_insert(path);
                rows.clear();
                buffered_bytes = 0;
            }
            was_inside = inside;
            let drops = if window.is_some_and(|window| window.folds) {
                inside
            } else {
                drop_tombstones
            };
            if !drops || !winner.is_deleted() {
                buffered_bytes = buffered_bytes.saturating_add(winner.estimated_bytes());
                rows.push(winner);
                output_rows = output_rows.saturating_add(1);
            }
            if rows.len() >= output_row_limit
                || buffered_bytes >= self.options.max_compaction_output_bytes
            {
                let path = write_compaction_chunk(
                    &self.directory,
                    &self.schema,
                    self.options.block_rows,
                    compression,
                    &mut next_manifest,
                    &rows,
                )?;
                output_path.get_or_insert(path);
                rows.clear();
                buffered_bytes = 0;
            }
        }
        if !rows.is_empty() {
            let path = write_compaction_chunk(
                &self.directory,
                &self.schema,
                self.options.block_rows,
                compression,
                &mut next_manifest,
                &rows,
            )?;
            output_path.get_or_insert(path);
        }
        let outputs = next_manifest
            .segments
            .split_off(self.manifest.segments.len());
        replace_inputs(&mut next_manifest.segments, &plan.indices, outputs);
        let next_manifest = Arc::new(next_manifest);
        manifest::publish(&self.directory, &next_manifest)?;

        let previous = std::mem::replace(&mut self.manifest, next_manifest);
        self.retired.push(RetiredGeneration {
            readers: Arc::downgrade(&previous),
            paths: retired_paths,
        });
        plan.note_begun(&self.directory);
        pintail_log::log_debug!(
            "pintail store compaction merged {} of {} segments into {output_rows} rows, tombstones {}",
            plan.indices.len(),
            previous.segments.len(),
            if drop_tombstones { "dropped" } else { "kept" }
        );
        Ok(CompactionOutcome {
            input_segments: plan.indices.len(),
            output_rows,
            output_path,
            deferred: None,
        })
    }

    /// Whether the volume can hold the merge's output alongside its inputs.
    fn merge_fits_on_disk(&self, plan: &CompactionPlan) -> Result<bool, StoreError> {
        let available = fs2::available_space(&self.directory)
            .map_err(|error| StoreError::io("inspect free space for compaction", error))?;
        Ok(available
            >= plan
                .debt_bytes
                .saturating_add(self.options.compaction_disk_reserve_bytes))
    }

    /// Deletes obsolete segments after every snapshot that pins them releases.
    ///
    /// # Errors
    ///
    /// Returns an error when an eligible obsolete file cannot be removed.
    pub fn reclaim_obsolete_segments(&mut self) -> Result<usize, StoreError> {
        if self.retired.is_empty() {
            return Ok(0);
        }
        let published = self.publication.publishing();
        let retired = std::mem::take(&mut self.retired);
        let mut reclaimed = 0;
        let mut retained = Vec::new();
        // A reader that opened the table from its files holds a manifest of
        // its own, which this writer's retired generations know nothing of:
        // the files it names are pinned through the registry instead. One
        // merge may retire thousands of files, so each manifest is walked
        // once and not once a file.
        let pinned = pinned_manifests(&self.directory);
        let still_named = {
            let retired_names = retired
                .iter()
                .flat_map(|generation| &generation.paths)
                .filter_map(|path| path.file_name()?.to_str())
                .collect::<std::collections::HashSet<_>>();
            pinned
                .iter()
                .flat_map(|manifest| &manifest.segments)
                .map(|segment| segment.file_name.as_str())
                .filter(|name| retired_names.contains(name))
                .collect::<std::collections::HashSet<_>>()
        };
        let read_elsewhere = |path: &PathBuf| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| still_named.contains(name))
        };
        for generation in retired {
            if generation.readers.upgrade().is_some() || generation.paths.iter().any(read_elsewhere)
            {
                retained.push(generation);
                continue;
            }
            for path in generation.paths {
                segment::forget_cached_blocks(&path);
                segment::forget_written_as(&path);
                match std::fs::remove_file(&path) {
                    Ok(()) => reclaimed += 1,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(StoreError::io(
                            format!("remove obsolete segment {}", path.display()),
                            error,
                        ));
                    }
                }
                crash_point("store.reclaim.after_delete")?;
            }
        }
        self.retired = retained;
        if reclaimed > 0 {
            segment::sync_directory(&self.directory)?;
        } else {
            published.unchanged();
        }
        Ok(reclaimed)
    }

    /// Pins an immutable view of rows currently visible to readers.
    #[must_use]
    pub fn snapshot(&self) -> TableSnapshot {
        register_pinned_manifest(&self.directory, &self.manifest);
        TableSnapshot {
            instance: self.instance,
            memtable_changes: self.memtable.changes(),
            memtable: self.memtable.snapshot(),
            memtable_image: self.memtable.image(),
            memtable_oldest: self.memtable.oldest_version(),
            manifest: Arc::clone(&self.manifest),
            directory: self.directory.clone(),
            schema: self.schema.clone(),
            estimated_bytes: self.memtable.estimated_bytes(),
        }
    }

    /// Returns the table directory.
    /// Moves the table's directory to `new_directory`, keeping the writer
    /// open: the WAL and lock handles follow the directory, the manifest
    /// and segments are addressed relative to it from here on. A background
    /// compaction in flight is stopped first so no worker writes into the
    /// old path; the next one is planned anew. Snapshots taken before the
    /// move keep the old path and
    /// fail on their next read, so the caller moves at a quiet boundary (a
    /// DDL position in the stream).
    ///
    /// # Errors
    ///
    /// Returns an error when the target already exists, or the filesystem
    /// refuses the move.
    pub fn rename_directory(&mut self, new_directory: impl AsRef<Path>) -> Result<(), StoreError> {
        if let Some(merge) = &self.background {
            merge.stop();
        }
        self.settle_background_merge();
        let new_directory = new_directory.as_ref();
        if new_directory.exists() {
            return Err(StoreError::io(
                "rename table directory",
                std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    format!("{} already exists", new_directory.display()),
                ),
            ));
        }
        let published = self.publication.publishing();
        std::fs::rename(&self.directory, new_directory)
            .map_err(|error| StoreError::io("rename table directory", error))?;
        self.directory = std::fs::canonicalize(new_directory)
            .map_err(|error| StoreError::io("canonicalize renamed table directory", error))?;
        drop(published);
        self.publication.relocate(&self.directory);
        Ok(())
    }

    #[must_use]
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Returns the logical schema enforced by this store handle.
    #[must_use]
    pub const fn schema(&self) -> &TableSchema {
        &self.schema
    }

    fn compaction_plan(&self) -> Result<Option<CompactionPlan>, StoreError> {
        // Two segments are enough to plan when they overlap. The fan-in is
        // there to amortize a rewrite over several inputs, which is the
        // right instinct when merging only saves file handles - but an
        // overlap is not that. A key present in two segments puts every
        // scan of the table on the merging path, and a merging scan of two
        // million rows with one percent of them changed measured 1429 ms
        // against 14 ms for the same rows in one segment. The rewrite that
        // removes it measured 1552 ms, once. It repays after 1.1 scans
        // (experiments/RESULTS.md e91), so waiting for a fourth segment
        // before considering it is a hundredfold read penalty held open
        // for a write cost the second query already covers.
        if self.manifest.segments.len() < 2 {
            return Ok(None);
        }
        // Another try after a failure is not due yet, or the merges running
        // now leave next to nothing to open: asked again once they are done.
        let most_open = self.most_open();
        if most_open < merge_inputs::FEWEST_OPEN {
            return Ok(None);
        }
        // The merges below weigh each segment against all the others. A table
        // with more small ones than that is worth, deeper than one merge may
        // hold open, gets fewer of them first. Any other is folded in its turn
        // however many it has: of a very wide table a merge holds so few open
        // that beside hundreds of others there is a pile again by every turn,
        // and a fold takes as many away as a merge of the pile.
        let weights = self.weights();
        let everything = (0..weights.len()).collect::<Vec<_>>();
        if self.open_for(&everything).inputs > most_open
            && let Some(indices) = pile::oldest_small_run(
                &self.manifest.segments,
                &weights,
                most_open,
                pile::MAX_FILES,
            )
        {
            return self.plan_of_pile(indices).map(Some);
        }
        let mut candidates = Vec::with_capacity(self.manifest.segments.len());
        for (index, meta) in self.manifest.segments.iter().enumerate() {
            let size = self.segment_length(meta)?;
            candidates.push(CompactionCandidate {
                index,
                size,
                row_count: meta.row_count,
                minimum: meta.min_key.clone(),
                maximum: meta.max_key.clone(),
                min_version: meta.min_version,
                max_version: meta.max_version,
                unique_keys: meta.unique_keys,
            });
        }
        candidates.sort_by_key(|candidate| (candidate.size, candidate.index));
        if candidates.len() >= self.options.compaction_fan_in {
            for (start, window) in candidates
                .windows(self.options.compaction_fan_in)
                .enumerate()
            {
                let selected = window.iter().collect::<Vec<_>>();
                if !self.admits_window(&selected)
                    || !ranges_overlap(&selected)
                    || splits_a_layer(&selected, &candidates)
                    || waits_for_a_fold(&selected, &candidates)
                    || self.buries_a_base(&selected)
                {
                    continue;
                }
                // A table that flushes faster than one merge of the fan-in
                // takes falls behind for good at a fixed width: each pass
                // retires a few segments while more than that arrive, and
                // every pass plans over a longer list. The pass takes the
                // rest of the tier with it while the size ratio, the row
                // budget and the overlap hold.
                let mut widened = selected.clone();
                let behind = candidates.len() >= self.options.compaction_file_pressure;
                for candidate in candidates
                    .iter()
                    .skip(start + self.options.compaction_fan_in)
                    .take(MAX_WIDENED_FAN_IN.saturating_sub(self.options.compaction_fan_in))
                    .filter(|_| behind)
                {
                    widened.push(candidate);
                    if !self.admits_window(&widened) || !ranges_overlap(&widened) {
                        widened.pop();
                        break;
                    }
                }
                if widened.len() > selected.len()
                    && !splits_a_layer(&widened, &candidates)
                    && !self.buries_a_base(&widened)
                {
                    return Ok(Some(plan_for(&widened)));
                }
                return Ok(Some(plan_for(&selected)));
            }
        }
        candidates.sort_by(|left, right| left.minimum.cmp(&right.minimum));
        if let Some(plan) = self.overlap_plan(&candidates) {
            return Ok(Some(plan));
        }
        // A segment no other reaches that still carries deletes (or a key
        // twice) is what a windowed merge leaves of the changes that fell
        // outside every base. Nothing is left for its deletes to hide, yet
        // a scan reads it row by row to apply them: rewriting it alone
        // drops them and leaves a segment that decodes directly.
        if let Some(lone) = candidates.iter().find(|candidate| {
            !candidate.unique_keys
                && candidate.row_count <= self.options.max_compaction_input_rows
                && candidates
                    .iter()
                    .all(|other| other.index == candidate.index || !other.overlaps(candidate))
        }) {
            return Ok(Some(plan_for(&[lone])));
        }
        // Nothing overlaps, so no merge would collapse a row version. Merging
        // still pays for itself once the manifest holds many files.
        pile::neighbours(
            &self.manifest.segments,
            &weights,
            self.options.compaction_fan_in,
            self.options.compaction_file_pressure,
        )
        .map(|indices| self.plan_of_pile(indices))
        .transpose()
    }

    /// The planned merge in the order reads resolve ties by.
    ///
    /// Of two rows of one key at one version a read takes the one whose
    /// segment comes later in the manifest: it was written later. (A polling
    /// cycle writes all its rows at one version, a row and its delete among
    /// them.) So a merge reads its inputs in manifest order, and its output
    /// takes the place of its last input. That moves the rows of the inputs
    /// before it past every segment in between, which one of them may tie
    /// with: such a segment joins the merge. A plan so widened may pass the
    /// row budget and still runs, as one catching up: left smaller, a table
    /// whose segments all share versions would never merge.
    fn compaction_step(&self) -> Result<Option<CompactionPlan>, StoreError> {
        let Some(mut plan) = self.compaction_plan()? else {
            return Ok(None);
        };
        let planned = plan.indices.len();
        widen_for_ties(&self.manifest.segments, &mut plan.indices);
        if plan.indices.len() > planned {
            self.weigh(&mut plan)?;
            plan.catching_up |=
                self.rows_of(&plan.indices) > self.options.max_compaction_input_rows;
        }
        if !self.cut_to_fit(&mut plan)? {
            return Ok(None);
        }
        // Changes are merged with each other beside bases they do not reach:
        // one output over all their keys would lie over some of those with
        // rows older than they are.
        if plan.window.is_none() && !plan.divides {
            plan.window = self.off_the_bases_beside(&plan.indices);
        }
        Ok(Some(plan))
    }

    /// How large each segment is, as merges for fewer files see it. What the
    /// process does not know is read from the files, a part of them per plan:
    /// a table of very many files is not asked for all at once, and those left
    /// are not merged until they are.
    fn weights(&self) -> Vec<Weight> {
        let part = |of: usize, whole: usize| {
            let share = u128::from(pile::FULL) * of as u128 / whole.max(1) as u128;
            u64::try_from(share).unwrap_or(u64::MAX).min(pile::FULL)
        };
        let most_rows = usize::try_from(self.options.max_compaction_rows).unwrap_or(usize::MAX);
        let most_bytes = self.options.max_compaction_output_bytes;
        let row = segment::row_bytes_at_least(&self.schema);
        let (mut asked, mut reads) = (0, 0);
        self.manifest
            .segments
            .iter()
            .map(|meta| {
                let by_rows = part(
                    usize::try_from(meta.row_count).unwrap_or(usize::MAX),
                    most_rows,
                );
                let at_least = usize::try_from(meta.row_count)
                    .unwrap_or(usize::MAX)
                    .saturating_mul(row);
                let decoded = match meta.known_decoded() {
                    Some(known) => known,
                    // Large by its rows, or by what so many take when every
                    // text in them is empty: nothing here has to know more.
                    None if by_rows.max(part(at_least, most_bytes)) > pile::FULL / 2 => {
                        return Weight::UNKNOWN;
                    }
                    None if asked == ASKED_PER_PLAN || reads >= READS_PER_PLAN => {
                        return Weight::UNKNOWN;
                    }
                    None => {
                        asked += 1;
                        // One that cannot be read is left alone, and keeps
                        // no other from being merged.
                        match meta.decoded(&self.directory, &self.schema) {
                            Ok((decoded, took)) => {
                                reads += took;
                                decoded
                            }
                            Err(_) => return Weight::UNKNOWN,
                        }
                    }
                };
                Weight {
                    of_output: by_rows.max(part(decoded.rows, most_bytes)).max(1),
                    block: decoded.block,
                }
            })
            .collect()
    }

    /// The most inputs of one of this table's merges that may be open at one
    /// key: what it may have of descriptors and buffers, less after a merge
    /// that ran out of them. Zero while none is to be planned.
    fn most_open(&self) -> usize {
        pile::open_after_failures(&self.directory).map_or(0, |open| {
            merge_inputs::most_open(self.schema.columns().len()).min(open)
        })
    }

    /// What a merge of `indices` holds open at one key.
    fn open_for(&self, indices: &[usize]) -> Open {
        // Every input's size is known before a merge starts; until then the
        // depth is what is asked for.
        let block =
            |meta: &segment::SegmentMeta| meta.known_decoded().map_or(0, |known| known.block);
        merge_inputs::deepest_overlap(indices.iter().map(|index| {
            let meta = &self.manifest.segments[*index];
            (meta, block(meta))
        }))
    }

    fn rows_of(&self, indices: &[usize]) -> u64 {
        indices
            .iter()
            .map(|index| self.manifest.segments[*index].row_count)
            .sum()
    }

    fn weigh(&self, plan: &mut CompactionPlan) -> Result<(), StoreError> {
        plan.debt_bytes = 0;
        for index in &plan.indices {
            plan.debt_bytes = plan
                .debt_bytes
                .saturating_add(self.segment_length(&self.manifest.segments[*index])?);
        }
        plan.open = self.open_for(&plan.indices);
        Ok(())
    }

    /// The bases that what a merge of `taken` writes has to keep off, if any.
    fn off_the_bases_beside(&self, taken: &[usize]) -> Option<MergeWindow> {
        let left_out = self.bases_beside(taken);
        (!left_out.is_empty()).then(|| MergeWindow {
            folds: false,
            low: None,
            high: None,
            left_out: left_out_of(&self.manifest.segments, left_out, taken.last().copied()),
        })
    }

    /// Cuts a plan down to what one merge may hold open at one key, in inputs
    /// and in bytes of their blocks. What is left out is merged by a later
    /// pass, over fewer layers than this one.
    ///
    /// The cut goes through the changes only. Bases of a window stay out of it:
    /// merged with some of the changes over them they would be a change
    /// themselves. A window over one layer of changes is never cut.
    ///
    /// A base stays one: the merge closes its outputs where one it leaves out
    /// begins that is newer than some of them.
    ///
    /// Answers whether there is a merge left to run.
    fn cut_to_fit(&self, plan: &mut CompactionPlan) -> Result<bool, StoreError> {
        let segments = &self.manifest.segments;
        // A merge with a thread of its own reads the sizes not known yet
        // there, beside other merges and with an eye on a stop. One that
        // cannot be read fails the merge, which says so.
        // After one that ended as too large they are read here: what it learned
        // goes when the manifest is let go of.
        if !self.options.background_compaction || pile::was_too_large(&self.directory) {
            for index in &plan.indices {
                let _ = segments[*index].decoded(&self.directory, &self.schema);
            }
        }
        self.weigh(plan)?;
        let most_open = self.most_open().max(merge_inputs::FEWEST_OPEN);
        if plan.open.inputs <= most_open && plan.open.decoded <= decoded_of_one() {
            return Ok(true);
        }
        // What an older build wrote in blocks as large as all a merge may hold
        // comes first, whatever it is and whatever lies over it: written again
        // on its own it has small ones for good, and from then on more layers
        // fit than flushes come between two merges.
        let undivided = self.undivided(&plan.indices)?;
        if !undivided.is_empty() {
            *plan = CompactionPlan {
                indices: undivided,
                divides: true,
                ..CompactionPlan::default()
            };
            self.weigh(plan)?;
            plan.open.inputs = 1;
            return Ok(true);
        }
        if plan.window.is_none() {
            // Asked only here: a cluster may hold tens of thousands.
            let is_base = |index: &usize| pile::is_base(segments, *index);
            plan.bases = plan.indices.iter().copied().filter(is_base).collect();
        }
        let changes = plan
            .indices
            .iter()
            .copied()
            .filter(|index| !plan.bases.contains(index))
            .collect::<Vec<_>>();
        if self.open_for(&changes).inputs < 2 {
            // One layer of changes over bases side by side.
            return Ok(true);
        }
        // A fold goes on with its oldest changes when these hold half of the
        // rows to fold. A few of many are merged with each other first, or
        // the bases would be written again for little: but only twice. A table
        // that gets new changes between any two merges, or changes of the
        // same rows, would merge those for ever and never fold.
        let oldest = self.oldest_changes(&plan.bases, &changes, most_open);
        let half = self.rows_of(&changes) / 2;
        let enough = oldest
            .as_ref()
            .is_some_and(|oldest| self.rows_of(oldest) >= half)
            || pile::owes_a_fold(&self.directory);
        let merged = if enough && oldest.is_some() {
            None
        } else {
            self.layers_that_fit(&changes, most_open)
        };
        if let Some(oldest) = oldest
            && merged.is_none()
        {
            plan.indices = [&plan.bases[..], &oldest].concat();
            if plan.bases.is_empty() {
                // What a table without a base is folded into, and counts as
                // its fold.
                plan.bases.clone_from(&oldest);
            }
            plan.indices.sort_unstable();
            let last = plan.indices.last().copied();
            if let Some(window) = &mut plan.window {
                window.left_out = left_out_of(segments, plan.beside.clone(), last);
            }
            self.weigh(plan)?;
            return Ok(true);
        }
        let Some(taken) = merged else {
            return Ok(false);
        };
        // Not every segment that reaches the range is an input any more, so
        // nothing is folded and no delete is dropped for the range's sake.
        plan.window = self.off_the_bases_beside(&taken);
        plan.indices = taken;
        plan.bases = Vec::new();
        plan.beside = Vec::new();
        plan.changes_alone = true;
        plan.catching_up = false;
        self.weigh(plan)?;
        Ok(true)
    }

    /// Those of `indices` an older build wrote in blocks this one would divide,
    /// as many as [`DIVIDED_AT_ONCE`] of files hold and at least one.
    fn undivided(&self, indices: &[usize]) -> Result<Vec<usize>, StoreError> {
        let mut bytes = 0_u64;
        let mut chosen = Vec::new();
        for index in indices {
            let meta = &self.manifest.segments[*index];
            let known = meta.known_decoded();
            if known.is_none_or(|known| !known.undivided(self.options.block_rows)) {
                continue;
            }
            bytes = bytes.saturating_add(self.segment_length(meta)?);
            if !chosen.is_empty() && bytes > DIVIDED_AT_ONCE {
                break;
            }
            chosen.push(*index);
        }
        Ok(chosen)
    }

    /// Of `changes` over `bases`, the oldest: as many as one merge may hold
    /// open with the bases, or one layer. What stays lies over all that is written,
    /// so what was a base is one again. Without any base, as earlier builds
    /// could leave a table, the oldest of all that is there, which is one then.
    /// `None` when what is older and what is newer cannot be told apart.
    fn oldest_changes(
        &self,
        bases: &[usize],
        changes: &[usize],
        most_open: usize,
    ) -> Option<Vec<usize>> {
        let segments = &self.manifest.segments;
        let mut by_age = changes.to_vec();
        by_age.sort_by_key(|index| {
            let change = &segments[*index];
            (change.min_version, change.max_version, *index)
        });
        (1..by_age.len()).rev().find_map(|count| {
            let (oldest, newer) = by_age.split_at(count);
            let mut taken = [bases, oldest].concat();
            taken.sort_unstable();
            let open = self.open_for(&taken);
            let few = open.inputs <= most_open && open.decoded <= decoded_of_one();
            // Side by side they would be written again as they are.
            if open.inputs < 2 || !(few || open.inputs == 2) {
                return None;
            }
            let inside = || taken.iter().map(|index| &segments[*index]);
            let low = inside().map(|input| &input.min_key).min();
            let high = inside().map(|input| &input.max_key).max();
            let newest = inside().map(|input| input.max_version).max()?;
            let stay_over = newer.iter().all(|index| {
                let over = &segments[*index];
                Some(&over.max_key) < low
                    || Some(&over.min_key) > high
                    || over.min_version > newest
                    || (over.min_version == newest && Some(index) > taken.last())
            });
            let base_again = !bases.is_empty() || pile::writes_a_base(segments, &taken);
            (stay_over && base_again && passed_by(segments, &taken).is_empty())
                .then(|| oldest.to_vec())
        })
    }

    /// The bases that a merge of `taken` alone would leave under some of its
    /// rows only. Small ones do not count: they are merged away before long.
    fn bases_beside(&self, taken: &[usize]) -> Vec<usize> {
        pile::bases_in_the_way(&self.manifest.segments, taken, |index| {
            self.is_worth_keeping(index)
        })
    }

    /// Of `indices`, neighbours that one merge may hold open. Segments side by
    /// side in key order are one layer, as a merge or a copy of the table
    /// wrote them, and are taken whole: half a layer would leave its output
    /// across the rest. Of the layers next to one another that fit, those that
    /// write the fewest rows for each layer that is gone after it, so layers
    /// of one size are merged with each other, and a row is written again as
    /// often as their number can be halved. Two layers when no more fit,
    /// whatever they hold.
    ///
    /// Never a merge that would carry a row past one of the same version, as
    /// it would past a base left out: `None` when there is no other.
    fn layers_that_fit(&self, indices: &[usize], most_open: usize) -> Option<Vec<usize>> {
        let segments = &self.manifest.segments;
        // Where each layer starts, and the largest block in it.
        let mut layers: Vec<(usize, usize)> = Vec::new();
        for (at, index) in indices.iter().enumerate() {
            let block = segments[*index]
                .known_decoded()
                .map_or(0, |known| known.block);
            match layers.last_mut() {
                Some((_, largest))
                    if segments[indices[at - 1]].max_key < segments[*index].min_key =>
                {
                    *largest = block.max(*largest);
                }
                _ => layers.push((at, block)),
            }
        }
        let run = |first: usize, end: usize| {
            let end = layers.get(end).map_or(indices.len(), |(at, _)| *at);
            &indices[layers[first].0..end]
        };
        let mut offers = Vec::new();
        for first in 0..layers.len().saturating_sub(1) {
            let mut held = 0_usize;
            let fit = layers[first..]
                .iter()
                .take(most_open)
                .take_while(|(_, block)| {
                    held = held.saturating_add(*block);
                    held <= decoded_of_one()
                })
                .count();
            let mut offer = |end: usize, fewer: bool| {
                let taken = run(first, end);
                let depth = self.open_for(taken).inputs;
                if depth > 1 {
                    let gone = u64::try_from(depth - 1).unwrap_or(u64::MAX);
                    offers.push((fewer, self.rows_of(taken) / gone, taken));
                }
                depth > 1
            };
            // As far as it takes to reach two that overlap. Half as many, and
            // so on, are for when none of these will do.
            let mut end = first + fit.max(2);
            while end <= layers.len() && !offer(end, false) {
                end += 1;
            }
            let mut fewer = fit / 2;
            while fewer >= 2 && offer(first + fewer, true) {
                fewer /= 2;
            }
        }
        offers.sort_unstable();
        offers
            .iter()
            .find(|(_, _, taken)| passed_by(segments, taken).is_empty())
            .map(|(_, _, taken)| taken.to_vec())
    }

    /// The merge for this table's pile (rule 4 of
    /// `docs/design/merge-planning.md`), or `None` when it has none.
    fn pile_plan(&self) -> Result<Option<CompactionPlan>, StoreError> {
        // Asked of every table every cycle, so what costs nothing comes first.
        let segments = &self.manifest.segments;
        if segments.len() <= pile::BACKLOG_FILES {
            return Ok(None);
        }
        let most_open = self.most_open();
        if most_open < merge_inputs::FEWEST_OPEN {
            return Ok(None);
        }
        let weights = self.weights();
        let small = weights.iter().filter(|weight| weight.is_small()).count();
        if small <= pile::BACKLOG_FILES {
            return Ok(None);
        }
        if let Some(indices) = pile::neighbours(
            segments,
            &weights,
            self.options.compaction_fan_in,
            self.options.compaction_file_pressure,
        ) && indices.len() > pile::BACKLOG_FILES
        {
            let open = self.open_for(&indices);
            if open.inputs <= most_open && open.decoded <= decoded_of_one() {
                let mut plan = self.plan_of_pile(indices)?;
                plan.waiting = small;
                return Ok(Some(plan));
            }
        }
        let Some(indices) =
            pile::oldest_small_run(segments, &weights, most_open, pile::BACKLOG_FILES)
        else {
            return Ok(None);
        };
        let mut plan = self.plan_of_pile(indices)?;
        plan.waiting = small;
        Ok(Some(plan))
    }

    fn plan_of_pile(&self, indices: Vec<usize>) -> Result<CompactionPlan, StoreError> {
        let mut plan = CompactionPlan {
            indices,
            for_fewer_files: true,
            ..CompactionPlan::default()
        };
        self.weigh(&mut plan)?;
        Ok(plan)
    }

    /// Logs a background rewrite that failed and has the next merge planned
    /// with that in mind. One that was asked to yield did not fail.
    fn note_failed_rewrite(
        &mut self,
        error: &StoreError,
        inputs: usize,
        depth: usize,
        upgrade: bool,
    ) {
        self.last_background_error = Some(error.to_string());
        let source = match error {
            StoreError::Io { source, .. } => Some(source),
            _ => None,
        };
        if source.is_some_and(|source| source.kind() == std::io::ErrorKind::Interrupted) {
            return;
        }
        if upgrade {
            pintail_log::log_debug!(
                "pintail store table {} could not upgrade {inputs} segments: {error}",
                self.directory.display()
            );
            return;
        }
        // ENOMEM, ENFILE and EMFILE.
        let resources = source
            .and_then(std::io::Error::raw_os_error)
            .is_some_and(|code| matches!(code, 12 | 23 | 24));
        pile::note_failure(&self.directory, depth, resources);
        pintail_log::log_error!(
            "pintail store table {} could not merge {inputs} of {} segments and goes on answering \
             from them: {error}",
            self.directory.display(),
            self.manifest.segments.len()
        );
    }

    /// The length of a segment's file, asked of the file system only when
    /// this process has neither verified nor written it.
    fn segment_length(&self, meta: &segment::SegmentMeta) -> Result<u64, StoreError> {
        if let Some(length) = meta.known_length() {
            return Ok(length);
        }
        std::fs::metadata(self.directory.join(&meta.file_name))
            .map(|metadata| metadata.len())
            .map_err(|error| StoreError::io("inspect segment for compaction", error))
    }

    /// The merge of the first segments that overlap, of `candidates` in key
    /// order.
    fn overlap_plan(&self, candidates: &[CompactionCandidate]) -> Option<CompactionPlan> {
        // No full-width window qualified. An overlapping pair still earns
        // its rewrite, and it is the shape a table takes right after a
        // flush: one large base and one small tail covering the rows that
        // changed. The size tier deliberately refuses that pairing, since
        // rewriting a base to absorb a tail a hundredth its size is poor
        // value when the only prize is fewer files. Overlap is the case
        // where the prize is the scan, so the tier does not apply - the
        // per-pass row budget still does, so one pass stays bounded.
        for window in candidates.windows(2) {
            let selected = window.iter().collect::<Vec<_>>();
            if !ranges_overlap(&selected) {
                continue;
            }
            let rows = selected
                .iter()
                .map(|candidate| candidate.row_count)
                .sum::<u64>();
            if rows <= self.options.max_compaction_input_rows {
                let cluster = self.overlap_cluster(candidates, selected);
                // A cluster the budget cannot take whole is folded a key
                // range at a time rather than a few of its segments at a
                // time.
                if splits_a_layer(&cluster, candidates) || self.buries_a_base(&cluster) {
                    if let Some(plan) = self.windowed_plan(candidates, &cluster) {
                        return Some(plan);
                    }
                    // No key range of the cluster can be folded within the
                    // budget: the changes alone outweigh it, or the cluster
                    // has no bases left to fold a range between. Merging
                    // the pair instead folds a base into some of what lies
                    // over it and keeps the deletes for the rest, so the
                    // output is no base any more; a few such passes leave a
                    // cluster nothing can fold, read row by row, taking
                    // one segment per pass while flushes add several. The
                    // whole cluster is merged, past the budget: its deletes
                    // go, its output is bases again, and the table is
                    // behind until it is done.
                    let mut plan = plan_for(&reached_by(candidates, &cluster));
                    plan.catching_up = true;
                    return Some(plan);
                }
                return Some(plan_for(&cluster));
            }
        }
        None
    }

    /// Grows an overlapping pair to every segment its key span reaches, while
    /// the row budget allows. A tail of changes spread across a table
    /// overlaps each of the disjoint files an earlier merge left behind;
    /// merging it with only one of them keeps its deletes for the others
    /// and leaves the output overlapping them still, so every scan stays on
    /// the row-wise merge. Taking the whole cluster resolves it in one pass.
    fn overlap_cluster<'a>(
        &self,
        candidates: &'a [CompactionCandidate],
        pair: Vec<&'a CompactionCandidate>,
    ) -> Vec<&'a CompactionCandidate> {
        let mut chosen = pair
            .iter()
            .map(|candidate| candidate.index)
            .collect::<std::collections::HashSet<_>>();
        let mut selected = pair;
        loop {
            let (Some(low), Some(high)) = (
                selected.iter().map(|candidate| &candidate.minimum).min(),
                selected.iter().map(|candidate| &candidate.maximum).max(),
            ) else {
                return selected;
            };
            let reached = candidates
                .iter()
                .filter(|candidate| {
                    candidate.minimum <= *high
                        && candidate.maximum >= *low
                        && !chosen.contains(&candidate.index)
                })
                .collect::<Vec<_>>();
            if reached.is_empty() {
                return selected;
            }
            let rows = selected
                .iter()
                .chain(&reached)
                .map(|candidate| candidate.row_count)
                .sum::<u64>();
            if rows > self.options.max_compaction_input_rows {
                return selected;
            }
            chosen.extend(reached.iter().map(|candidate| candidate.index));
            selected.extend(reached);
        }
    }

    /// A merge of one key range of the cluster `seed` belongs to, for a
    /// cluster too large to merge whole: the cluster's bases (unique-key
    /// segments with nothing older over their keys) in key order, as many
    /// consecutive ones as the row budget takes, with every other segment
    /// that reaches their range. The range starts at the first base the
    /// cluster's oldest change segment reaches, so successive passes walk
    /// that segment across the table instead of folding the lowest keys
    /// again while it waits. `None` when the cluster has no such shape or
    /// even one base does not fit beside the changes.
    fn windowed_plan<'a>(
        &self,
        candidates: &'a [CompactionCandidate],
        seed: &[&'a CompactionCandidate],
    ) -> Option<CompactionPlan> {
        let cluster = reached_by(candidates, seed);
        let mut by_age = cluster.clone();
        by_age.sort_by_key(|candidate| (candidate.min_version, candidate.max_version));
        let mut bases: Vec<&CompactionCandidate> = Vec::new();
        let mut changes: Vec<&CompactionCandidate> = Vec::new();
        for candidate in by_age {
            let under_everything = cluster.iter().all(|other| {
                other.index == candidate.index
                    || !other.overlaps(candidate)
                    || other.min_version > candidate.max_version
                    // Of one version the row further on counts.
                    || (other.min_version == candidate.max_version
                        && other.index > candidate.index)
            });
            if candidate.unique_keys
                && under_everything
                && bases.iter().all(|base| !base.overlaps(candidate))
            {
                bases.push(candidate);
            } else {
                changes.push(candidate);
            }
        }
        // Of those as old, the first in key order: a window that starts further
        // on leaves two stretches to come back for. One that reaches no base
        // says nothing of where to fold.
        let oldest = *changes
            .iter()
            .filter(|change| bases.iter().any(|base| base.overlaps(change)))
            .min_by_key(|change| (change.min_version, &change.minimum))?;
        if bases.len() < 2 {
            return None;
        }
        bases.sort_by(|left, right| left.minimum.cmp(&right.minimum));
        let first = bases
            .iter()
            .position(|base| base.maximum >= oldest.minimum)?;
        // Only what the merge reads counts: the bases of the window, the
        // changes that reach it, and what has to go with those for its ties.
        // Changes over other bases, which earlier windows left, wait for
        // theirs.
        let rows_read = |end: usize| {
            let (low, high) = (&bases[first].minimum, bases.get(end));
            let mut read = bases[first..end]
                .iter()
                .chain(changes.iter().filter(|change| {
                    (first == 0 || change.maximum >= *low)
                        && high.is_none_or(|high| change.minimum < high.minimum)
                }))
                .map(|input| input.index)
                .collect::<Vec<_>>();
            widen_for_ties(&self.manifest.segments, &mut read);
            read.iter()
                .map(|index| self.manifest.segments[*index].row_count)
                .sum::<u64>()
        };
        let mut end = first;
        while end < bases.len() && rows_read(end + 1) <= self.options.max_compaction_input_rows {
            end += 1;
        }
        if end == first || oldest.minimum > bases[end - 1].maximum {
            // No base fits beside the changes, or the oldest change segment
            // does not reach the range: folding it would rewrite bases for
            // nothing.
            return None;
        }
        let low = (first > 0).then(|| bases[first].minimum.clone());
        let high = bases.get(end).map(|base| base.minimum.clone());
        let reaches = |candidate: &CompactionCandidate| {
            low.as_ref().is_none_or(|low| candidate.maximum >= *low)
                && high.as_ref().is_none_or(|high| candidate.minimum < *high)
        };
        let mut selected = bases[first..end].to_vec();
        selected.extend(changes.iter().copied().filter(|change| reaches(change)));
        // Deletes are dropped inside the range, so nothing left out may
        // reach it. What is outside the cluster shares no key with it, though
        // a range that is open at one end takes in all the keys there.
        let closed = cluster.iter().all(|candidate| {
            selected
                .iter()
                .any(|member| member.index == candidate.index)
                || !reaches(candidate)
        });
        if !closed || (low.is_none() && high.is_none()) {
            return None;
        }
        let beside = bases[..first].iter().chain(&bases[end..]);
        let beside = beside.map(|base| base.index).collect::<Vec<_>>();
        let last = selected.iter().map(|member| member.index).max();
        let left_out = left_out_of(&self.manifest.segments, beside.clone(), last);
        let mut plan = plan_for(&selected);
        plan.bases = bases[first..end].iter().map(|base| base.index).collect();
        plan.beside = beside;
        plan.window = Some(MergeWindow {
            folds: true,
            low,
            high,
            left_out,
        });
        Some(plan)
    }

    /// Whether merging `selected`, with what goes along for its ties, would
    /// leave the keys of a base of its own without one.
    fn buries_a_base(&self, selected: &[&CompactionCandidate]) -> bool {
        let segments = &self.manifest.segments;
        let mut taken = selected
            .iter()
            .map(|member| member.index)
            .collect::<Vec<_>>();
        widen_for_ties(segments, &mut taken);
        pile::first_buried(segments, &taken, |index| self.is_worth_keeping(index)).is_some()
    }

    /// Whether a base is large enough for a merge of others to keep off it.
    fn is_worth_keeping(&self, index: usize) -> bool {
        let known = self.manifest.segments[index].known_decoded();
        let rows = self.options.max_compaction_rows;
        let bytes = self.options.max_compaction_output_bytes;
        self.manifest.segments[index].row_count.saturating_mul(2) > rows
            || known.is_none_or(|known| known.rows.saturating_mul(2) > bytes)
    }

    /// Reports whether one candidate window fits the configured size tier and
    /// per-pass row budget.
    fn admits_window(&self, window: &[&CompactionCandidate]) -> bool {
        let sizes = window.iter().map(|candidate| candidate.size);
        let (Some(smallest), Some(largest)) = (sizes.clone().min(), sizes.max()) else {
            return false;
        };
        let row_count = window
            .iter()
            .map(|candidate| candidate.row_count)
            .sum::<u64>();
        row_count <= self.options.max_compaction_input_rows
            && largest <= smallest.saturating_mul(SIZE_TIER_RATIO)
    }
}

/// A crash-consistency boundary of the store: between two durable steps of a
/// flush or of a merge's publication. In a build with failpoints it is the
/// failpoint of the same name, which stops the process there as a kill at
/// that instant would; otherwise nothing.
fn crash_point(site: &'static str) -> Result<(), StoreError> {
    pintail_failpoint::hit(site).map_err(|error| StoreError::io("recovery failpoint", error))
}

/// The segments between the first and the last of `selected` (indices in
/// manifest order) that a row of an earlier selected one may tie with: they
/// share keys and versions with it, and the merge's output, which takes the
/// last one's place, would carry that row past them.
fn passed_by(segments: &[segment::SegmentMeta], selected: &[usize]) -> Vec<usize> {
    let Some(last) = selected.last() else {
        return Vec::new();
    };
    let inputs = || selected.iter().map(|index| &segments[*index]);
    let low = inputs().map(|meta| &meta.min_key).min();
    let high = inputs().map(|meta| &meta.max_key).max();
    (selected[0]..*last)
        .filter(|index| selected.binary_search(index).is_err())
        .filter(|index| {
            let between = &segments[*index];
            // Thousands of inputs of a table of many more: a segment outside
            // all their keys is not compared with each.
            if low > Some(&between.max_key) || high < Some(&between.min_key) {
                return false;
            }
            selected
                .iter()
                .take_while(|earlier| *earlier < index)
                .map(|earlier| &segments[*earlier])
                .any(|earlier| {
                    earlier.min_key <= between.max_key
                        && earlier.max_key >= between.min_key
                        && earlier.min_version <= between.max_version
                        && earlier.max_version >= between.min_version
                })
        })
        .collect()
}

/// Puts `selected` in manifest order and adds every segment its output
/// would otherwise pass (see [`passed_by`]), until there is none.
fn widen_for_ties(segments: &[segment::SegmentMeta], selected: &mut Vec<usize>) {
    selected.sort_unstable();
    loop {
        let passed = passed_by(segments, selected);
        if passed.is_empty() {
            return;
        }
        selected.extend(passed);
        selected.sort_unstable();
    }
}

/// Takes the segments at `inputs` (in manifest order) out of `segments` and
/// puts `outputs` where the last of them was.
fn replace_inputs(
    segments: &mut Vec<segment::SegmentMeta>,
    inputs: &[usize],
    outputs: Vec<segment::SegmentMeta>,
) {
    let place = inputs.last().map_or(segments.len(), |last| last + 1);
    segments.splice(place..place, outputs);
    let mut index = 0;
    segments.retain(|_| {
        let keep = inputs.binary_search(&index).is_err();
        index += 1;
        // The outputs just put in are past every input.
        keep
    });
}

fn plan_for(window: &[&CompactionCandidate]) -> CompactionPlan {
    CompactionPlan {
        indices: window.iter().map(|candidate| candidate.index).collect(),
        debt_bytes: window.iter().map(|candidate| candidate.size).sum(),
        ..CompactionPlan::default()
    }
}

/// Everything `seed` reaches through overlapping key ranges, whatever it
/// holds: the seed, what overlaps it, what overlaps that.
fn reached_by<'a>(
    candidates: &'a [CompactionCandidate],
    seed: &[&'a CompactionCandidate],
) -> Vec<&'a CompactionCandidate> {
    let mut cluster = seed.to_vec();
    let mut found = seed
        .iter()
        .map(|member| member.index)
        .collect::<std::collections::HashSet<_>>();
    loop {
        let reached = candidates
            .iter()
            .filter(|candidate| {
                !found.contains(&candidate.index)
                    && cluster.iter().any(|member| member.overlaps(candidate))
            })
            .collect::<Vec<_>>();
        if reached.is_empty() {
            return cluster;
        }
        found.extend(reached.iter().map(|member| member.index));
        cluster.extend(reached);
    }
}

/// Whether changes at least as large as all of `selected` lie under it, over
/// segments of their own: an earlier merge of changes that no fold has taken
/// yet. Where more flushes come between two merges of a table than one tier
/// takes, another merge of the newest of them would come first every time,
/// and nothing would ever be folded.
fn waits_for_a_fold(selected: &[&CompactionCandidate], candidates: &[CompactionCandidate]) -> bool {
    let rows = selected.iter().map(|member| member.row_count).sum::<u64>();
    candidates.iter().any(|changes| {
        changes.row_count >= rows
            && selected.iter().any(|over| over.lies_over(changes))
            && candidates.iter().any(|under| changes.lies_over(under))
    })
}

/// Whether merging `selected` would fold a segment into only some of the
/// segments it lies over: one of them is selected with it, another is left
/// out, and the two are not layered themselves. The output would then hold
/// rows as old as the segment folded in while still reaching over the one
/// left out - neither a base nor wholly newer than one - and a scan can no
/// longer tell the changes from what they changed.
fn splits_a_layer(selected: &[&CompactionCandidate], candidates: &[CompactionCandidate]) -> bool {
    let chosen = selected
        .iter()
        .map(|member| member.index)
        .collect::<std::collections::HashSet<_>>();
    if chosen.len() == candidates.len() {
        return false;
    }
    selected.iter().any(|over| {
        let left_out = candidates
            .iter()
            .filter(|left| over.lies_over(left) && !chosen.contains(&left.index))
            .collect::<Vec<_>>();
        !left_out.is_empty()
            && selected.iter().any(|under| {
                over.lies_over(under) && left_out.iter().any(|left| !under.lies_over(left))
            })
    })
}

struct CompactionCandidate {
    index: usize,
    size: u64,
    row_count: u64,
    minimum: PrimaryKey,
    maximum: PrimaryKey,
    min_version: u64,
    max_version: u64,
    unique_keys: bool,
}

impl CompactionCandidate {
    fn overlaps(&self, other: &Self) -> bool {
        self.minimum <= other.maximum && self.maximum >= other.minimum
    }

    /// Whether this segment lies over `other`: their keys overlap and
    /// everything here is at least as new as everything there, some of it
    /// newer. Of rows of one version the one further on in the manifest is
    /// the newer, as when two flushes share the version of one transaction.
    fn lies_over(&self, other: &Self) -> bool {
        // The versions first: they are cheaper to compare than keys.
        self.min_version >= other.max_version
            && (self.max_version > other.max_version || self.index > other.index)
            && self.overlaps(other)
    }
}

/// The key range a merge folds, and the bases left out on both sides of it.
#[derive(Clone, Debug)]
struct MergeWindow {
    /// Whether the merge folds the range at all. One that was cut only keeps
    /// off the bases left out.
    folds: bool,
    /// The first key of the range; `None` for a range that starts below all.
    low: Option<PrimaryKey>,
    /// The first key behind the range; `None` for one that ends above all.
    high: Option<PrimaryKey>,
    /// In key order: the first and the last key, and the version from which
    /// on a segment lies over it.
    left_out: Arc<[(PrimaryKey, PrimaryKey, u64)]>,
}

/// Where a merge of one key range closes its outputs outside that range, so
/// that each of them lies over every base it reaches.
///
/// The changes a window leaves are of several ages. Behind the window they
/// are as old as the bases there, which no window has folded yet. In front of
/// it they came after the windows before this one, each of which left bases
/// as new as itself. One output of both would hold rows older than a base it
/// reaches, and a segment tells its versions only as a range: the base would
/// lie under that output no longer, and be read, and merged, as one more
/// change. After a few windows every base folded so far was one, and the
/// whole table had to be merged.
#[derive(Default)]
struct OverBases {
    /// The bases that start at or below the last row.
    passed: usize,
    /// The oldest row of the output, and the newest base it reaches.
    oldest: u64,
    newest_under: u64,
}

impl OverBases {
    /// Whether the output closes before `row`; `first` when it has none yet.
    fn closes_before(
        &mut self,
        left_out: &[(PrimaryKey, PrimaryKey, u64)],
        row: &StoredRow,
        first: bool,
    ) -> bool {
        let mut newest_under = self.newest_under;
        while let Some((minimum, _, version)) = left_out.get(self.passed)
            && minimum <= row.key()
        {
            newest_under = newest_under.max(*version);
            self.passed += 1;
        }
        let under_row = self
            .passed
            .checked_sub(1)
            .map(|base| &left_out[base])
            .filter(|(_, maximum, _)| row.key() <= maximum)
            .map_or(0, |(_, _, version)| *version);
        let oldest = self.oldest.min(row.version());
        if first || oldest < newest_under {
            self.oldest = row.version();
            self.newest_under = under_row;
            return !first;
        }
        self.oldest = oldest;
        self.newest_under = newest_under;
        false
    }
}

#[allow(clippy::struct_excessive_bools)] // independent facts of one merge
#[derive(Debug, Default)]
struct CompactionPlan {
    indices: Vec<usize>,
    debt_bytes: u64,
    /// When set, the merge folds only this key range: there every selected
    /// segment's rows resolve to one per key and deletes are dropped, since
    /// every segment that reaches the range is selected, or lies over all
    /// that are. Rows of the
    /// selected segments outside it are written through as they are - the
    /// newest version of a key, a delete kept - into segments of their own,
    /// so no output spans a boundary of the range.
    window: Option<MergeWindow>,
    /// The merge takes more than one pass's budget because nothing
    /// smaller would bring the table's cluster back to bases: the table
    /// is behind, and the merge does not give way to statements.
    catching_up: bool,
    /// The merge resolves nothing a read would have to: however many files
    /// it takes, it gives way to statements.
    for_fewer_files: bool,
    /// Every input is written again on its own, in smaller blocks.
    divides: bool,
    /// The small files that wait in the pile it is of.
    waiting: usize,
    /// The bases a merge of one key range or of a whole cluster folds.
    bases: Vec<usize>,
    /// The merge was cut down to changes and leaves the bases under them.
    changes_alone: bool,
    /// The bases of its cluster on both sides of the range.
    beside: Vec<usize>,
    /// What the merge holds open at one key.
    open: Open,
}

impl CompactionPlan {
    /// Counts the merges cut down to changes since the last fold.
    fn note_begun(&self, directory: &Path) {
        if self.changes_alone || !self.bases.is_empty() {
            pile::note_cut(directory, !self.changes_alone);
        }
    }
}

/// The bases a merge leaves out, for its outputs to keep off.
fn left_out_of(
    segments: &[segment::SegmentMeta],
    mut bases: Vec<usize>,
    last_input: Option<usize>,
) -> Arc<[(PrimaryKey, PrimaryKey, u64)]> {
    bases.sort_by(|left, right| segments[*left].min_key.cmp(&segments[*right].min_key));
    bases
        .into_iter()
        .map(|index| {
            let base = &segments[index];
            let from = pile::over_from(segments, index, last_input);
            (base.min_key.clone(), base.max_key.clone(), from)
        })
        .collect()
}

/// Whether `key` lies inside a merge's window; every key does without one.
fn in_merge_window(window: Option<&MergeWindow>, key: &PrimaryKey) -> bool {
    window.is_none_or(|window| {
        window.folds
            && window.low.as_ref().is_none_or(|low| key >= low)
            && window.high.as_ref().is_none_or(|high| key < high)
    })
}

fn ranges_overlap(candidates: &[&CompactionCandidate]) -> bool {
    let mut by_key = candidates.to_vec();
    by_key.sort_by(|left, right| left.minimum.cmp(&right.minimum));
    let Some(first) = by_key.first() else {
        return false;
    };
    let mut maximum = first.maximum.clone();
    for candidate in by_key.into_iter().skip(1) {
        if candidate.minimum > maximum {
            return false;
        }
        if candidate.maximum > maximum {
            maximum = candidate.maximum.clone();
        }
    }
    true
}

struct ProjectedCandidate {
    key: PrimaryKey,
    version: u64,
    deleted: bool,
    source: ProjectedSource,
}

impl ProjectedCandidate {
    fn estimated_bytes(&self) -> usize {
        Self::estimated_bytes_for_key(&self.key)
    }

    fn estimated_bytes_for_key(key: &PrimaryKey) -> usize {
        size_of::<Self>()
            + size_of::<PrimaryKey>()
            + 2 * std::mem::size_of_val(key.parts())
            + 2 * key.heap_bytes()
            + 4 * size_of::<usize>()
    }
}

#[derive(Clone, Copy)]
enum ProjectedSource {
    Segment {
        segment_index: usize,
        row_index: usize,
    },
    Memtable,
}

fn apply_projected_latest(
    rows: &mut BTreeMap<PrimaryKey, ProjectedCandidate>,
    row: ProjectedCandidate,
) {
    if rows
        .get(&row.key)
        .is_none_or(|current| row.version >= current.version)
    {
        rows.insert(row.key.clone(), row);
    }
}

fn apply_latest(rows: &mut BTreeMap<PrimaryKey, StoredRow>, row: StoredRow) {
    if rows
        .get(row.key())
        .is_none_or(|current| row.version() >= current.version())
    {
        rows.insert(row.key().clone(), row);
    }
}

/// The error of a merge whose thread ended without saying how.
fn thread_ended() -> StoreError {
    StoreError::FormatLimit("its thread ended without a result".to_owned())
}

/// Reads the sizes of `inputs` that nobody in this process knows yet, and
/// answers what the merge holds open. A plan made without them that turns out
/// too large ends here, before anything is written; the next one is cut.
fn sizes_allow(
    directory: &Path,
    schema: &TableSchema,
    options: StoreOptions,
    inputs: &[segment::SegmentMeta],
    stop: &std::sync::atomic::AtomicBool,
) -> Result<Open, StoreError> {
    let mut undivided = false;
    let mut sized = Vec::with_capacity(inputs.len());
    for input in inputs {
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(merge_yielded());
        }
        // One that cannot be read fails the merge, which says so.
        let block = input.decoded(directory, schema).map_or(0, |(decoded, _)| {
            undivided |= decoded.undivided(options.block_rows);
            decoded.block
        });
        sized.push((input, block));
    }
    let open = merge_inputs::deepest_overlap(sized.into_iter());
    if (open.inputs > 2 || undivided) && open.decoded > decoded_of_one() {
        pile::note_too_large(directory);
        pintail_log::log_info!(
            "pintail store table {} starts no merge of {} segments: their blocks take {} bytes, \
             in {} layers; the next one takes fewer",
            directory.display(),
            inputs.len(),
            open.decoded,
            open.inputs
        );
        return Err(merge_too_large());
    }
    Ok(open)
}

fn merge_too_large() -> StoreError {
    StoreError::io(
        "background merge",
        std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            "the inputs are larger than one merge may hold; planned again with their sizes",
        ),
    )
}

/// The error a merge ends with when it was asked to stop early.
fn merge_yielded() -> StoreError {
    StoreError::io(
        "background merge",
        std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            "the merge yielded to an operator action",
        ),
    )
}

/// The background thread's merge: same winner-per-key loop as the inline
/// pass, writing chunks from a reserved segment-ID range and returning
/// their metadata for publication on the store's thread.
#[allow(clippy::too_many_arguments)]
fn run_background_merge(
    directory: &Path,
    schema: &TableSchema,
    options: StoreOptions,
    input_metas: &[segment::SegmentMeta],
    compression: segment::Compression,
    drop_tombstones: bool,
    window: Option<&MergeWindow>,
    id_base: u64,
    yield_flag: &std::sync::atomic::AtomicBool,
    ticket: &mut crate::maintenance::MergeTicket,
) -> Result<Vec<segment::SegmentMeta>, StoreError> {
    let mut inputs = MergeInputs::new(directory, schema, input_metas.to_vec(), Some(yield_flag))?;
    let output_row_limit = usize::try_from(options.max_compaction_rows).unwrap_or(usize::MAX);
    let mut rows = Vec::with_capacity(output_row_limit.min(64 * 1024));
    let mut buffered_bytes = 0_usize;
    let mut next_id = id_base;
    let mut outputs = Vec::new();
    let mut was_inside = false;
    let mut over_bases = OverBases::default();
    // Answers the bytes written, which the merge's write budget counts.
    let mut write_chunk = |rows: &[StoredRow], next_id: &mut u64| -> Result<u64, StoreError> {
        let output = segment::write(
            directory,
            *next_id,
            schema,
            rows,
            options.block_rows,
            compression,
            // A merge emits one row per key; the flag also promises no
            // tombstones, which only a chunk without them can keep.
            rows.iter().all(|row| !row.is_deleted()),
        )?;
        *next_id = next_id.checked_add(1).ok_or(StoreError::SequenceOverflow)?;
        let written = std::fs::metadata(directory.join(&output.file_name))
            .map_or(0, |metadata| metadata.len());
        outputs.push(output);
        Ok(written)
    };
    while let Some(winner) = inputs.next_winner()? {
        if yield_flag.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(merge_yielded());
        }
        ticket.pace_row();
        // A windowed merge closes its output at each boundary of the window,
        // and outside it where a base begins that is newer than some of it,
        // and drops deletes only inside the window.
        let inside = in_merge_window(window, winner.key());
        let boundary = window.is_some_and(|window| {
            let first = rows.is_empty() || inside != was_inside;
            (!inside && over_bases.closes_before(&window.left_out, &winner, first))
                || inside != was_inside
        });
        if boundary && !rows.is_empty() {
            let written = write_chunk(&rows, &mut next_id)?;
            ticket.pace(written);
            rows.clear();
            buffered_bytes = 0;
        }
        was_inside = inside;
        let drops = if window.is_some_and(|window| window.folds) {
            inside
        } else {
            drop_tombstones
        };
        if !drops || !winner.is_deleted() {
            buffered_bytes = buffered_bytes.saturating_add(winner.estimated_bytes());
            rows.push(winner);
        }
        if rows.len() >= output_row_limit || buffered_bytes >= options.max_compaction_output_bytes {
            let written = write_chunk(&rows, &mut next_id)?;
            ticket.pace(written);
            rows.clear();
            buffered_bytes = 0;
        }
    }
    if !rows.is_empty() {
        write_chunk(&rows, &mut next_id)?;
    }
    Ok(outputs)
}

fn write_compaction_chunk(
    directory: &Path,
    schema: &TableSchema,
    block_rows: usize,
    compression: segment::Compression,
    manifest: &mut Manifest,
    rows: &[StoredRow],
) -> Result<PathBuf, StoreError> {
    let output = segment::write(
        directory,
        manifest.next_segment_id,
        schema,
        rows,
        block_rows,
        compression,
        // A merge emits one row per key; the flag also promises no
        // tombstones, which only a chunk without them can keep.
        rows.iter().all(|row| !row.is_deleted()),
    )?;
    manifest.next_segment_id = manifest
        .next_segment_id
        .checked_add(1)
        .ok_or(StoreError::SequenceOverflow)?;
    let path = directory.join(&output.file_name);
    manifest.segments.push(output);
    Ok(path)
}

fn validate_store_options(options: StoreOptions) -> Result<(), StoreError> {
    if options.block_rows == 0 {
        return Err(StoreError::FormatLimit(
            "segment block row target must be non-zero".into(),
        ));
    }
    if options.compaction_fan_in < 2 {
        return Err(StoreError::FormatLimit(
            "compaction fan-in must be at least two".into(),
        ));
    }
    if options.max_compaction_rows == 0 || options.max_compaction_input_rows == 0 {
        return Err(StoreError::FormatLimit(
            "compaction row bounds must be non-zero".into(),
        ));
    }
    if options.max_compaction_output_bytes == 0 {
        return Err(StoreError::FormatLimit(
            "compaction output byte bound must be non-zero".into(),
        ));
    }
    Ok(())
}

/// Acquires an exclusive writer flock, absorbing transient `WouldBlock`s.
///
/// A concurrently spawned child process briefly keeps inherited copies of
/// every open file description alive, so a lock the previous owner just
/// released can still read as held for a few milliseconds (reproduced at a
/// 3.8% rate under a spawn loop on macOS; every hold cleared within 5ms).
/// A short bounded retry separates that from a genuinely busy writer.
pub(crate) fn lock_writer(lock: &File, context: &'static str) -> Result<(), StoreError> {
    const RETRY_BUDGET: std::time::Duration = std::time::Duration::from_millis(250);
    const RETRY_STEP: std::time::Duration = std::time::Duration::from_millis(2);
    let start = std::time::Instant::now();
    loop {
        match FileExt::try_lock_exclusive(lock) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if start.elapsed() >= RETRY_BUDGET {
                    return Err(StoreError::WriterBusy);
                }
                std::thread::sleep(RETRY_STEP);
            }
            Err(error) => return Err(StoreError::io(context, error)),
        }
    }
}

/// Publishes `manifest` under the newer `schema` its segments were just
/// verified readable by: a new generation and epoch, the schema's version
/// and fingerprint.
fn publish_schema_upgrade(
    directory: &Path,
    manifest: &mut Arc<Manifest>,
    schema: &TableSchema,
) -> Result<(), StoreError> {
    let mut next_manifest = manifest.as_ref().clone();
    next_manifest.layer_index = LayerIndexSlot::default();
    next_manifest.generation = next_manifest
        .generation
        .checked_add(1)
        .ok_or(StoreError::SequenceOverflow)?;
    next_manifest.epoch = next_manifest
        .epoch
        .checked_add(1)
        .ok_or(StoreError::SequenceOverflow)?;
    next_manifest.schema_version = schema.version();
    next_manifest.schema_fingerprint = segment::schema_fingerprint(schema);
    *manifest = Arc::new(next_manifest);
    manifest::publish(directory, manifest)
}

fn open_lock(path: &Path) -> Result<File, StoreError> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|error| StoreError::io("open table writer lock", error))
}

fn adapt_recovered_row(
    schema: &TableSchema,
    wal_columns: &[WalColumn],
    row: &StoredRow,
) -> Result<StoredRow, StoreError> {
    if row.values().len() != wal_columns.len() {
        return Err(StoreError::IncompatibleSchema(format!(
            "WAL row has {} values for {} recorded columns",
            row.values().len(),
            wal_columns.len()
        )));
    }
    let mut values = Vec::with_capacity(schema.columns().len());
    for column in schema.columns() {
        if let Some((index, wal_column)) = wal_columns
            .iter()
            .enumerate()
            .find(|(_, wal_column)| wal_column.id == column.id())
        {
            if wal_column.data_type != column.data_type().storage_type() {
                return Err(StoreError::IncompatibleSchema(format!(
                    "column {} ({}) changed physical type",
                    column.name(),
                    column.id()
                )));
            }
            values.push(row.values()[index].clone());
        } else if let Some(fill) = column.absent_fill() {
            // Logged before the column was added with a default: the row
            // reads the default, as it does once it is in a segment.
            values.push(fill.clone());
        } else if column.is_nullable() {
            values.push(pintail_types::Value::Null);
        } else {
            return Err(StoreError::IncompatibleSchema(format!(
                "required column {} ({}) is absent from an unflushed WAL row",
                column.name(),
                column.id()
            )));
        }
    }
    let adapted = StoredRow::new(row.key().clone(), values, row.version(), row.is_deleted());
    schema.validate_row(&adapted)?;
    Ok(adapted)
}

/// Drops from the manifest every segment whose file is byte for byte the same
/// as a later one, and publishes the result; the dropped files are then
/// orphans the open's sweep removes once no reader pins them.
///
/// A resumed snapshot copy used to republish ranges the store already held,
/// leaving identical segment pairs that overlap key for key. Nothing was
/// wrong in any answer - merge-on-read resolves a tie to one of two equal
/// rows - but the overlap kept the table off every disjoint-segment path
/// for good, and compaction never saw a write that would start it. Removing
/// one of two identical files changes no row, version or tombstone, so this
/// needs no other precondition. Candidates are the segments with equal key
/// span, row count and version span; only those have their bytes compared.
fn collapse_identical_segments(
    directory: &Path,
    manifest: &mut Arc<Manifest>,
) -> Result<bool, StoreError> {
    let mut order = (0..manifest.segments.len()).collect::<Vec<_>>();
    order.sort_by(|left, right| {
        let (left, right) = (&manifest.segments[*left], &manifest.segments[*right]);
        (
            &left.min_key,
            &left.max_key,
            left.row_count,
            left.min_version,
            left.max_version,
        )
            .cmp(&(
                &right.min_key,
                &right.max_key,
                right.row_count,
                right.min_version,
                right.max_version,
            ))
    });
    let mut duplicates = std::collections::HashSet::new();
    for pair in order.windows(2) {
        let (left, right) = (&manifest.segments[pair[0]], &manifest.segments[pair[1]]);
        if !same_segment_span(left, right) {
            continue;
        }
        if same_file_contents(
            &directory.join(&left.file_name),
            &directory.join(&right.file_name),
        )? {
            // The sort is stable, so the pair is in manifest order and the
            // earlier segment - the one merge-on-read lets the later outrank -
            // is the one to drop.
            duplicates.insert(pair[0]);
        }
    }
    if duplicates.is_empty() {
        return Ok(false);
    }
    let mut next_manifest = manifest.as_ref().clone();
    next_manifest.layer_index = LayerIndexSlot::default();
    let mut index = 0;
    next_manifest.segments.retain(|_| {
        let keep = !duplicates.contains(&index);
        index += 1;
        keep
    });
    next_manifest.generation = next_manifest
        .generation
        .checked_add(1)
        .ok_or(StoreError::SequenceOverflow)?;
    next_manifest.epoch = next_manifest
        .epoch
        .checked_add(1)
        .ok_or(StoreError::SequenceOverflow)?;
    *manifest = Arc::new(next_manifest);
    manifest::publish(directory, manifest)?;
    Ok(true)
}

fn same_segment_span(left: &segment::SegmentMeta, right: &segment::SegmentMeta) -> bool {
    left.min_key == right.min_key
        && left.max_key == right.max_key
        && left.row_count == right.row_count
        && left.min_version == right.min_version
        && left.max_version == right.max_version
}

fn same_file_contents(left: &Path, right: &Path) -> Result<bool, StoreError> {
    use std::io::Read;
    let open = |path: &Path| {
        File::open(path).map_err(|error| {
            StoreError::io(
                format!("open segment {} for comparison", path.display()),
                error,
            )
        })
    };
    let (mut left_file, mut right_file) = (open(left)?, open(right)?);
    let length = |file: &File, path: &Path| {
        file.metadata()
            .map(|metadata| metadata.len())
            .map_err(|error| StoreError::io(format!("inspect segment {}", path.display()), error))
    };
    if length(&left_file, left)? != length(&right_file, right)? {
        return Ok(false);
    }
    let mut left_buffer = vec![0_u8; 1 << 16];
    let mut right_buffer = vec![0_u8; 1 << 16];
    loop {
        let read = left_file
            .read(&mut left_buffer)
            .map_err(|error| StoreError::io("read segment for comparison", error))?;
        if read == 0 {
            return Ok(true);
        }
        right_file
            .read_exact(&mut right_buffer[..read])
            .map_err(|error| StoreError::io("read segment for comparison", error))?;
        if left_buffer[..read] != right_buffer[..read] {
            return Ok(false);
        }
    }
}

/// Removes the segment files nothing names. Those with an ID of
/// `being_written` are a running merge's: whole ones and one half written,
/// which its publication names.
fn remove_orphan_segments(
    directory: &Path,
    manifest: &Manifest,
    being_written: &std::ops::Range<u64>,
) -> Result<(), StoreError> {
    let being_written = |file_name: &str| {
        segment::id_in_name(file_name).is_some_and(|id| being_written.contains(&id))
    };
    let pinned = pinned_manifests(directory);
    let mut live = manifest
        .segments
        .iter()
        .map(|segment| segment.file_name.as_str())
        .collect::<std::collections::HashSet<_>>();
    for pinned_manifest in &pinned {
        live.extend(
            pinned_manifest
                .segments
                .iter()
                .map(|segment| segment.file_name.as_str()),
        );
    }
    let mut removed = false;
    for entry in std::fs::read_dir(directory)
        .map_err(|error| StoreError::io("list table directory", error))?
    {
        let entry = entry.map_err(|error| StoreError::io("read table directory entry", error))?;
        let path = entry.path();
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let orphan_segment = path
            .extension()
            .is_some_and(|extension| extension == "ptseg")
            && !live.contains(file_name);
        let interrupted_segment_write =
            file_name.starts_with(".segment-") && file_name.ends_with(".ptseg.tmp");
        if (orphan_segment || interrupted_segment_write) && !being_written(file_name) {
            segment::forget_cached_blocks(&path);
            std::fs::remove_file(&path).map_err(|error| {
                StoreError::io(format!("remove orphan segment {}", path.display()), error)
            })?;
            removed = true;
        }
    }
    if removed {
        segment::sync_directory(directory)?;
    }
    Ok(())
}

type SnapshotRegistry = BTreeMap<PathBuf, Vec<Weak<Manifest>>>;

fn snapshot_registry() -> &'static Mutex<SnapshotRegistry> {
    static REGISTRY: OnceLock<Mutex<SnapshotRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn register_pinned_manifest(directory: &Path, manifest: &Arc<Manifest>) {
    let mut registry = snapshot_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let manifests = registry.entry(directory.to_path_buf()).or_default();
    manifests.retain(|pinned| pinned.strong_count() > 0);
    if !manifests
        .iter()
        .any(|pinned| pinned.ptr_eq(&Arc::downgrade(manifest)))
    {
        manifests.push(Arc::downgrade(manifest));
    }
}

fn pinned_manifests(directory: &Path) -> Vec<Arc<Manifest>> {
    let mut registry = snapshot_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(manifests) = registry.get_mut(directory) else {
        return Vec::new();
    };
    let pinned = manifests
        .iter()
        .filter_map(Weak::upgrade)
        .collect::<Vec<_>>();
    manifests.retain(|manifest| manifest.strong_count() > 0);
    if manifests.is_empty() {
        registry.remove(directory);
    }
    pinned
}

fn find_next_append_row_id(
    manifest: &Manifest,
    schema: &TableSchema,
    memtable: &Memtable,
) -> Result<u64, StoreError> {
    if schema.key_mode() != KeyMode::AppendRowId {
        return Ok(1);
    }
    let mut maximum = 0;
    for row in memtable.snapshot().values() {
        maximum = maximum.max(append_row_id(row.key())?);
    }
    // A segment's rows are sorted by key and its manifest entry records the
    // last one, so the highest id is read from there rather than by
    // decoding every row of the table on each open.
    for meta in &manifest.segments {
        maximum = maximum.max(append_row_id(&meta.max_key)?);
    }
    maximum.checked_add(1).ok_or(StoreError::SequenceOverflow)
}

fn append_row_id(key: &PrimaryKey) -> Result<u64, StoreError> {
    match key.parts() {
        [KeyPart::UInt64(row_id)] => Ok(*row_id),
        _ => Err(StoreError::IncompatibleSchema(
            "append-rowid table contains a non-generated storage key".into(),
        )),
    }
}

/// Whether a merge of the `selected` segments may drop its tombstones:
/// nothing left out of it could hold an older version of a key they delete.
/// A segment left out is harmless when its keys lie outside the merged
/// span, or when every row it holds is newer than every merged row, or as new
/// and further on in the manifest - its row for a key then wins over the
/// tombstone whether that is kept or not.
fn merge_drops_tombstones(segments: &[segment::SegmentMeta], selected: &[usize]) -> bool {
    let chosen = selected
        .iter()
        .copied()
        .collect::<std::collections::HashSet<_>>();
    let merged = || selected.iter().filter_map(|index| segments.get(*index));
    let (Some(low), Some(high), Some(newest)) = (
        merged().map(|meta| &meta.min_key).min(),
        merged().map(|meta| &meta.max_key).max(),
        merged().map(|meta| meta.max_version).max(),
    ) else {
        return true;
    };
    segments
        .iter()
        .enumerate()
        .filter(|(index, _)| !chosen.contains(index))
        .all(|(index, meta)| {
            meta.max_key < *low
                || meta.min_key > *high
                || meta.min_version > newest
                || (meta.min_version == newest && Some(&index) > selected.iter().max())
        })
}
