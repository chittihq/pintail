mod block_cache;
mod encoding;

pub(crate) use block_cache::forget_file as forget_cached_blocks;
pub use block_cache::{
    BLOCK_CACHE_SETTING, BlockCacheAccounting, BlockCacheStats, block_cache_stats,
    configure_block_cache, environment_limit as block_cache_environment_limit, shrink_block_cache,
};

#[cfg(test)]
use encoding::decompress_block;
use encoding::{
    FRAME_ENTRY_BYTES, FRAMED_MINIMUM_BYTES, compare_cells, compress_block_for_storage,
    compress_framed_for_storage, decode_integer_base, decode_payload, decoded_heap_upper_bound,
    decompress_block_into, decompress_frame, encode_payload, for_each_selected_group,
    framed_head_digest, hll_registers, packed_ceiling, packed_width, parse_frame_directory,
    select_encoding, unpack_delta_each, unpack_delta_into, unpack_into, unpack_signed_into,
    unpack_unsigned_into,
};

use std::{
    collections::{BTreeMap, HashMap},
    fs::{File, OpenOptions},
    io::{BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering as AtomicOrdering},
};

use pintail_types::{DataType, KeyMode, PrimaryKey, StoredRow, TableSchema, Value};
use xxhash_rust::xxh3::xxh3_64;

use crate::{
    StoreError,
    codec::{Decoder, Encoder, decode_key, encode_key},
    file_identity::FileIdentity,
    store::DecodedColumn,
};

const MAGIC: &[u8; 5] = b"PTSEG";
const FOOTER_MAGIC: &[u8; 5] = b"PTFTR";
const FORMAT_VERSION: u8 = 8;

/// The segment format version this build writes.
pub const WRITTEN_SEGMENT_FORMAT: u8 = FORMAT_VERSION;

/// Segment versions this reader understands: v1 stores text carriers for
/// every Utf8-storage column; v2 additionally stores fixed-width native
/// units (wire type Int64) for eligible Decimal/Date32/DateTime64 columns;
/// v3 permits raw block payloads when LZ4 cannot save at least 5%;
/// v5 stores wide plain text blocks as independently compressed frames;
/// v6 adds a footer directory of optional side-index postings sections;
/// v7 permits dictionary blocks whose indexes are one or two bytes wide
/// and an empty null bitmap for a block with no NULL;
/// v8 lets a native Date32/DateTime64 column hold the zero date, as the
/// unit of the day before 0000-01-01.
/// Header bytes after the magic: format version, schema version, schema
/// fingerprint, row count, column count and target block rows.
const HEADER_LENGTH: usize = MAGIC.len() + 1 + 4 + 8 + 8 + 4 + 4;
/// A column chunk's leading `u32 column_id`, `u8 logical_type` and
/// `u32 block_count`.
const COLUMN_DESCRIPTOR_LENGTH: usize = 4 + 1 + 4;
/// The first format whose footer carries a digest of the header and column
/// descriptors.
const DESCRIPTOR_DIGEST_VERSION: u8 = 4;
/// The first format whose blocks may carry the framed compression layout.
const FRAMED_BLOCK_VERSION: u8 = 5;

/// The first format whose footer carries a directory of side-index postings
/// sections, written between the last column chunk and the footer. An empty
/// directory is valid, and older segments simply have none.
const POSTINGS_VERSION: u8 = 6;
/// The first version whose dictionary blocks may carry indexes narrower
/// than four bytes, and whose blocks with no NULL may omit their bitmap.
const NARROW_DICTIONARY_VERSION: u8 = 7;
/// The first version whose native calendar columns may hold the zero date
/// (`pintail_types::ZERO_DATE_DAYS`, `pintail_types::ZERO_DATETIME_MICROS`).
/// An older reader would take that unit for corruption, so a segment that
/// may carry it says so by its version.
const ZERO_DATE_UNITS_VERSION: u8 = 8;

/// The digest a version 4 footer records over the fields no block checksum
/// covers. Those fields decide how many rows a read allocates and which
/// schema column each chunk fills; unchecked, a single flipped bit in a
/// column id made that column read as NULL with no error.
fn descriptor_digest(header_after_magic: &[u8], descriptors: &[u8]) -> u64 {
    let mut bytes = Vec::with_capacity(header_after_magic.len() + descriptors.len());
    bytes.extend_from_slice(header_after_magic);
    bytes.extend_from_slice(descriptors);
    xxh3_64(&bytes)
}

#[cfg(test)]
thread_local! {
    /// Lets a test write an earlier format, to forge segments older versions
    /// published.
    static WRITTEN_FORMAT_VERSION: std::cell::Cell<u8> = const { std::cell::Cell::new(FORMAT_VERSION) };
    static NARROW_CODE_BLOCKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static OMITTED_NULL_BLOCKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Makes this thread write segments of an earlier format version.
#[cfg(test)]
pub(crate) fn write_format_version_for_test(version: u8) {
    WRITTEN_FORMAT_VERSION.with(|written| written.set(version));
}

/// The version this build writes.
#[cfg(test)]
pub(crate) const CURRENT_FORMAT_VERSION: u8 = FORMAT_VERSION;

#[cfg(not(test))]
const fn written_format_version() -> u8 {
    FORMAT_VERSION
}

#[cfg(test)]
fn written_format_version() -> u8 {
    WRITTEN_FORMAT_VERSION.with(std::cell::Cell::get)
}

const fn format_version_supported(version: u8) -> bool {
    matches!(version, 1..=8)
}

/// A segment whose format version this build cannot read. One ahead of the
/// version this build writes came from a newer release, and says so: an older
/// binary started on an upgraded directory names the cause rather than
/// reporting only damage.
fn unsupported_format(path: &Path, version: u8) -> StoreError {
    if version > FORMAT_VERSION {
        corrupt(
            path,
            MAGIC.len(),
            format!(
                "format version {version} is newer than this build reads ({FORMAT_VERSION}); \
                 a newer Pintail release wrote it"
            ),
        )
    } else {
        corrupt(path, MAGIC.len(), "unsupported format version")
    }
}

fn read_format_version(path: &Path, decoder: &mut FileDecoder) -> Result<u8, StoreError> {
    let version = decoder
        .u8()
        .map_err(|reason| corrupt_here(path, decoder, reason))?;
    if !format_version_supported(version) {
        return Err(unsupported_format(path, version));
    }
    decoder.format_version = Some(version);
    Ok(version)
}
const KEY_COLUMN_ID: u32 = u32::MAX - 2;
const VERSION_COLUMN_ID: u32 = u32::MAX - 1;
const TOMBSTONE_COLUMN_ID: u32 = u32::MAX;
const BLOOM_BYTES: usize = 256;

trait DecodePosition {
    fn decode_position(&self) -> usize;
}

impl DecodePosition for Decoder<'_> {
    fn decode_position(&self) -> usize {
        self.position()
    }
}

/// A place in an open file that several readers share. A row stream reads
/// its columns side by side, and a file opened for each would cost a merge
/// one descriptor per column of every input.
struct SharedFile {
    file: std::sync::Arc<File>,
    offset: u64,
    /// Reads made so far.
    reads: usize,
}

impl Read for SharedFile {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        let read = read_at(&self.file, bytes, self.offset)?;
        self.offset += read as u64;
        self.reads += 1;
        Ok(read)
    }
}

impl Seek for SharedFile {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let (base, by) = match to {
            SeekFrom::Start(offset) => (offset, 0),
            SeekFrom::Current(by) => (self.offset, by),
            SeekFrom::End(by) => (self.file.metadata()?.len(), by),
        };
        self.offset = base.checked_add_signed(by).ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "seek before the file")
        })?;
        Ok(self.offset)
    }
}

struct FileDecoder {
    reader: BufReader<SharedFile>,
    position: usize,
    format_version: Option<u8>,
}

impl FileDecoder {
    fn open(path: &Path) -> Result<Self, StoreError> {
        let file = File::open(path)
            .map_err(|error| StoreError::io(format!("open segment {}", path.display()), error))?;
        Ok(Self::over(std::sync::Arc::new(file)))
    }

    /// A decoder at the start of a file already open, with a position of
    /// its own and no descriptor of its own.
    fn over(file: std::sync::Arc<File>) -> Self {
        Self {
            reader: BufReader::new(SharedFile {
                file,
                offset: 0,
                reads: 0,
            }),
            position: 0,
            format_version: None,
        }
    }

    fn file(&self) -> &std::sync::Arc<File> {
        &self.reader.get_ref().file
    }

    fn format_version(&self) -> Result<u8, String> {
        self.format_version
            .ok_or_else(|| "segment format version has not been decoded".to_owned())
    }

    fn u8(&mut self) -> Result<u8, String> {
        let mut bytes = [0_u8; 1];
        self.read_exact(&mut bytes)?;
        Ok(bytes[0])
    }

    fn u32(&mut self) -> Result<u32, String> {
        let mut bytes = [0_u8; 4];
        self.read_exact(&mut bytes)?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn u64(&mut self) -> Result<u64, String> {
        let mut bytes = [0_u8; 8];
        self.read_exact(&mut bytes)?;
        Ok(u64::from_le_bytes(bytes))
    }

    fn raw(&mut self, length: usize) -> Result<Vec<u8>, String> {
        let mut bytes = vec![0_u8; length];
        self.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    /// Appends exactly `length` bytes to `out` without zeroing the space
    /// first, which a reused buffer would otherwise pay on every block.
    fn read_appending(&mut self, length: usize, out: &mut Vec<u8>) -> Result<(), String> {
        let wanted = u64::try_from(length).map_err(|_| "read length exceeds u64".to_owned())?;
        let start = out.len();
        out.reserve(length);
        (&mut self.reader)
            .take(wanted)
            .read_to_end(out)
            .map_err(|error| error.to_string())?;
        if out.len() - start != length {
            return Err("failed to fill whole buffer".to_owned());
        }
        self.position = self.position.saturating_add(length);
        Ok(())
    }

    fn read_exact(&mut self, bytes: &mut [u8]) -> Result<(), String> {
        self.reader
            .read_exact(bytes)
            .map_err(|error| error.to_string())?;
        self.position = self.position.saturating_add(bytes.len());
        Ok(())
    }

    fn seek_to(&mut self, position: usize) -> Result<(), String> {
        if position == self.position {
            return Ok(());
        }
        self.reader
            .seek(SeekFrom::Start(
                u64::try_from(position).map_err(|_| "file offset exceeds u64".to_owned())?,
            ))
            .map_err(|error| error.to_string())?;
        self.position = position;
        Ok(())
    }

    fn skip(&mut self, length: usize) -> Result<(), String> {
        let position = self
            .position
            .checked_add(length)
            .ok_or_else(|| "file offset overflow".to_owned())?;
        let offset = i64::try_from(length).map_err(|_| "file offset exceeds i64".to_owned())?;
        self.reader
            .seek_relative(offset)
            .map_err(|error| error.to_string())?;
        self.position = position;
        Ok(())
    }
}

impl DecodePosition for FileDecoder {
    fn decode_position(&self) -> usize {
        self.position
    }
}

pub(crate) struct ScanMemoryBudget<'a> {
    used: &'a AtomicUsize,
    limit: usize,
}

impl<'a> ScanMemoryBudget<'a> {
    pub(crate) const fn new(used: &'a AtomicUsize, limit: usize) -> Self {
        Self { used, limit }
    }

    pub(crate) fn reserve(&self, requested: usize) -> Result<(), StoreError> {
        reserve_scan_memory(self.used, requested, self.limit)
    }

    pub(crate) fn release(&self, released: usize) {
        self.used.fetch_sub(released, AtomicOrdering::Relaxed);
    }

    fn reserve_temporary(&self, requested: usize) -> Result<ScanMemoryReservation<'a>, StoreError> {
        self.reserve(requested)?;
        Ok(ScanMemoryReservation {
            used: self.used,
            reserved: requested,
        })
    }
}

struct ScanMemoryReservation<'a> {
    used: &'a AtomicUsize,
    reserved: usize,
}

impl Drop for ScanMemoryReservation<'_> {
    fn drop(&mut self) {
        self.used.fetch_sub(self.reserved, AtomicOrdering::Relaxed);
    }
}

fn reserve_scan_memory(
    used: &AtomicUsize,
    requested: usize,
    limit: usize,
) -> Result<(), StoreError> {
    let mut current = used.load(AtomicOrdering::Relaxed);
    loop {
        let next = current.saturating_add(requested);
        if next > limit {
            return Err(StoreError::MemoryLimitExceeded {
                used: current,
                requested,
                limit,
            });
        }
        match used.compare_exchange_weak(
            current,
            next,
            AtomicOrdering::Relaxed,
            AtomicOrdering::Relaxed,
        ) {
            Ok(_) => return Ok(()),
            Err(actual) => current = actual,
        }
    }
}

/// One published segment as the manifest records it.
///
/// Shared, not copied: a scan holds every segment it reads, and a table
/// has as many as it has had flushes and merges since its last full merge.
/// Copying the keys, the filter and the aggregates of each one for each
/// statement was the larger part of opening a scan that then read none of
/// their blocks.
#[derive(Clone, Debug)]
pub(crate) struct SegmentMeta {
    entry: std::sync::Arc<SegmentEntry>,
    /// The scan this copy of the entry is read in, when it is read in
    /// one, and the segment's place among that scan's files.
    scan: Option<(std::sync::Arc<ScanFiles>, usize)>,
}

impl SegmentMeta {
    pub(crate) fn new(facts: SegmentFacts) -> Self {
        Self::entered(facts, None, None)
    }

    fn entered(facts: SegmentFacts, written: Option<u64>, decoded: Option<Decoded>) -> Self {
        Self {
            entry: std::sync::Arc::new(SegmentEntry {
                facts,
                written,
                decoded: decoded.map_or_else(std::sync::OnceLock::new, Into::into),
                verified: std::sync::Mutex::new(None),
            }),
            scan: None,
        }
    }

    /// The length of this segment's file without asking the file system:
    /// as the last verification found it, or else as this process wrote it.
    /// `None` when neither has happened. For choosing what to merge, never
    /// for deciding that the file is the one it was.
    pub(crate) fn known_length(&self) -> Option<u64> {
        self.verified()
            .map(|known| known.identity.length)
            .or(self.entry.written)
    }

    /// What this segment's rows take in memory, where this process wrote the
    /// segment or has asked for it before.
    pub(crate) fn known_decoded(&self) -> Option<Decoded> {
        self.entry.decoded.get().copied()
    }

    /// What this segment's rows take in memory: known, or read once from the
    /// headers of its blocks, and the reads that took.
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be read.
    pub(crate) fn decoded(
        &self,
        directory: &Path,
        schema: &TableSchema,
    ) -> Result<(Decoded, usize), StoreError> {
        if let Some(known) = self.known_decoded() {
            return Ok((known, 0));
        }
        let (read, reads) = read_decoded(&directory.join(&self.file_name), schema)?;
        Ok((*self.entry.decoded.get_or_init(|| read), reads))
    }

    /// This entry as one scan reads it: what the scan learns of the
    /// segment's file is kept at `place` in `scan` and shared by every
    /// slice.
    pub(crate) fn reading_in(&self, scan: &std::sync::Arc<ScanFiles>, place: usize) -> Self {
        Self {
            entry: std::sync::Arc::clone(&self.entry),
            scan: Some((std::sync::Arc::clone(scan), place)),
        }
    }

    /// The segment's place among its scan's files, which is their order in
    /// the manifest: of rows of one key and version the later place's wins.
    pub(crate) fn scan_place(&self) -> usize {
        self.scan.as_ref().map_or(0, |(_, place)| *place)
    }

    fn verified(&self) -> Option<Verified> {
        *self
            .entry
            .verified
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn set_verified(&self, verified: Option<Verified>) {
        *self
            .entry
            .verified
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = verified;
    }

    fn seen(&self) -> Option<&SeenFile> {
        let (scan, place) = self.scan.as_ref()?;
        scan.seen
            .get_or_init(|| (0..scan.segments).map(|_| SeenFile::default()).collect())
            .get(*place)
    }

    /// The identity of this segment's file at `path` (see
    /// [`file_identity`]): asked of the file system each time, except
    /// within a scan, which asks once per segment.
    ///
    /// Every read of a block, a dictionary or a set of postings names the
    /// file it wants by this, so a scan asked for it several times for
    /// every slice it decoded - a system call each, and all of them for a
    /// file the scan had already named. One statement reads one snapshot
    /// of a table: what a segment's file was when the scan first read it
    /// is what the scan goes on reading. The next statement asks again.
    /// A file that cannot be read is not remembered.
    pub(crate) fn file_identity(&self, path: &Path) -> Option<FileIdentity> {
        let Some(seen) = self.seen() else {
            return file_identity(path);
        };
        if let Some(known) = seen.identity.get() {
            return Some(*known);
        }
        let read = file_identity(path)?;
        Some(*seen.identity.get_or_init(|| read))
    }

    /// This segment's file at `path`, open for positioned reads.
    ///
    /// A scan reads a segment a slice at a time, and every slice opened
    /// the file and closed it again: two system calls and a walk of the
    /// path for each, made by every scan worker at once against the same
    /// directory. Within a scan the handle a first read opened is kept
    /// and every later slice shares it - positioned reads do not disturb
    /// one another - until the scan ends. So a scan also goes on reading
    /// the file it began with if another is published under that name.
    /// At most [`MAX_HELD_SEGMENT_FILES`] are held at once, by all scans
    /// together; a read outside a scan opens its own.
    fn open_file(&self, path: &Path) -> Result<std::sync::Arc<File>, StoreError> {
        let open = || {
            File::open(path)
                .map(std::sync::Arc::new)
                .map_err(|error| StoreError::io(format!("open segment {}", path.display()), error))
        };
        // Only where a positioned read leaves the handle's cursor alone can
        // readers share one.
        let Some(seen) = self.seen().filter(|_| cfg!(unix)) else {
            return open();
        };
        if let Some(held) = seen.file.get() {
            return Ok(std::sync::Arc::clone(held));
        }
        let file = open()?;
        if HELD_SEGMENT_FILES.fetch_add(1, AtomicOrdering::Relaxed) >= MAX_HELD_SEGMENT_FILES
            || seen.file.set(std::sync::Arc::clone(&file)).is_err()
        {
            // Over the limit, or another slice's handle was kept first.
            HELD_SEGMENT_FILES.fetch_sub(1, AtomicOrdering::Relaxed);
        }
        Ok(file)
    }

    /// The entry of the same rows published again as another file.
    #[cfg(test)]
    pub(crate) fn republished_as(&self, id: u64, file_name: String) -> Self {
        Self::new(SegmentFacts {
            id,
            file_name,
            ..self.entry.facts.clone()
        })
    }
}

impl std::ops::Deref for SegmentMeta {
    type Target = SegmentFacts;

    fn deref(&self) -> &SegmentFacts {
        &self.entry.facts
    }
}

/// What one scan has learned of the segment files it reads: a place for
/// each segment it may read, filled as slices reach them and read without
/// a lock afterwards. The places are made when the first is
/// asked for: a scan answered from the manifest alone reads no file.
#[derive(Debug)]
pub(crate) struct ScanFiles {
    segments: usize,
    seen: std::sync::OnceLock<Box<[SeenFile]>>,
}

#[derive(Debug, Default)]
struct SeenFile {
    /// The file as the scan found it.
    identity: std::sync::OnceLock<FileIdentity>,
    /// The file, open, once the scan has read blocks from it.
    file: std::sync::OnceLock<std::sync::Arc<File>>,
}

impl ScanFiles {
    /// Places for a scan of `segments` segments.
    pub(crate) fn for_segments(segments: usize) -> Self {
        Self {
            segments,
            seen: std::sync::OnceLock::new(),
        }
    }

    /// How many segment files this scan holds open.
    fn held_files(&self) -> usize {
        self.seen.get().map_or(0, |seen| {
            seen.iter().filter(|seen| seen.file.get().is_some()).count()
        })
    }
}

impl Drop for ScanFiles {
    fn drop(&mut self) {
        HELD_SEGMENT_FILES.fetch_sub(self.held_files(), AtomicOrdering::Relaxed);
    }
}

/// Segment files held open by scans, process-wide.
static HELD_SEGMENT_FILES: AtomicUsize = AtomicUsize::new(0);

/// The most segment files scans may hold open at once. A process is
/// allowed a limited number of open files and its connections need theirs:
/// past this many, a read opens the file for itself and closes it, as
/// every read once did.
const MAX_HELD_SEGMENT_FILES: usize = 128;

/// What [`SegmentMeta`] shares: the segment as the manifest records it, and
/// what this process last found its file to be.
#[derive(Debug)]
struct SegmentEntry {
    facts: SegmentFacts,
    /// The bytes written to the file, when this process wrote it. Says
    /// nothing of the file on disk, so it verifies nothing.
    written: Option<u64>,
    /// What the rows take in memory. Never in a manifest on disk: it says
    /// nothing an older build would know, and is read again when it is lost.
    decoded: std::sync::OnceLock<Decoded>,
    /// The last successful verification of the file. Kept with the entry,
    /// which consecutive manifests share, so it is there for as long as the
    /// segment is in the table and goes when the segment does. A set of its
    /// own, emptied at a number of files, forgot every file of every table
    /// on each pass over a table that had more.
    verified: std::sync::Mutex<Option<Verified>>,
}

/// One successful verification of a segment's file.
#[derive(Clone, Copy, Debug)]
struct Verified {
    /// The file as it was then.
    identity: FileIdentity,
    /// The oldest schema version it was verified under.
    schema_version: u32,
    /// The table's lineage ([`crate::publication::lineage`]), taken before
    /// the file was looked at; `None` when this process did not hold the
    /// table's lock, or the file was looked at by a read.
    lineage: Option<u64>,
    /// When an open last looked at the file.
    looked: std::time::Instant,
}

/// The bytes a segment's rows take in memory, about.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Decoded {
    /// Of all of them.
    pub(crate) rows: usize,
    /// Of those in its largest block, which a reader of rows holds at once.
    pub(crate) block: usize,
    /// The rows a block of it was given at most.
    block_rows: usize,
}

impl Decoded {
    fn of_blocks(block_rows: usize, blocks: impl Iterator<Item = usize>) -> Self {
        let none = Self {
            rows: 0,
            block: 0,
            block_rows,
        };
        blocks.fold(none, |all, block| Self {
            rows: all.rows.saturating_add(block),
            block: all.block.max(block),
            block_rows,
        })
    }

    /// Whether its blocks are large only because an older build wrote it, with
    /// `block_rows` rows in each whatever they hold: written again it has
    /// small ones. Twice what is divided, because the sizes read from a file
    /// are a little more than those of its rows.
    pub(crate) fn undivided(&self, block_rows: usize) -> bool {
        self.block > 2 * wide_block_bytes() && self.block_rows >= block_rows.max(2)
    }
}

/// A segment as the manifest records it.
#[derive(Clone, Debug)]
pub(crate) struct SegmentFacts {
    pub(crate) id: u64,
    pub(crate) file_name: String,
    pub(crate) row_count: u64,
    pub(crate) min_version: u64,
    pub(crate) max_version: u64,
    pub(crate) schema_fingerprint: u64,
    pub(crate) min_key: PrimaryKey,
    pub(crate) max_key: PrimaryKey,
    pub(crate) bloom: Vec<u8>,
    pub(crate) unique_keys: bool,
    /// Small materialized aggregates carried in the manifest since format
    /// v2; `None` for segments recorded by a v1 manifest (they decline the
    /// aggregate fast path and scan normally).
    pub(crate) smas: Option<SegmentSmas>,
}

/// Per-segment small materialized aggregates (WS3-B): enough to fold bare
/// COUNT/SUM/AVG/MIN/MAX over a segment without touching its blocks, as
/// long as merge-on-read cannot overlay the segment (no tombstones inside,
/// no newer key in its range — the caller checks both).
#[derive(Clone, Debug, PartialEq)]
pub struct SegmentSmas {
    /// Rows that survive merge-on-read within this segment alone.
    pub live_rows: u64,
    /// Delete markers stored in this segment. Any tombstone disables the
    /// fold: MIN/MAX cannot be delta-adjusted under deletes.
    pub tombstones: u64,
    /// One entry per schema column that carries foldable statistics.
    pub columns: Vec<ColumnSma>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ColumnSma {
    /// Schema column id (stable across projection and evolution).
    pub column_id: u32,
    /// Live rows whose value is non-NULL.
    pub non_null: u64,
    pub sum: Option<SmaSum>,
    pub extremes: Option<SmaExtremes>,
    /// Distinct live non-NULL values, as a mergeable sketch; `None` for
    /// segments recorded before manifest format v4.
    pub distinct: Option<crate::sketch::DistinctSketch>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SmaSum {
    /// Exact integer total (i128 cannot overflow from u64/i64 addends).
    Int(i128),
    Float(f64),
    /// Exact decimal total in scaled units.
    DecimalUnits {
        units: i128,
        scale: u8,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SmaExtremes {
    Int {
        min: i64,
        max: i64,
    },
    UInt {
        min: u64,
        max: u64,
    },
    Float {
        min: f64,
        max: f64,
    },
    DecimalUnits {
        min: i128,
        max: i128,
        scale: u8,
    },
    /// Native temporal units (days for `Date32`, microseconds for
    /// `DateTime64`); consumers must format through [`NativeUnits`].
    Temporal {
        min: i64,
        max: i64,
        units: NativeUnits,
    },
}

/// One scan-predicate value bound in a column's SMA domain, used to prune
/// whole segments whose extremes are provably disjoint from it.
#[derive(Clone, Copy, Debug)]
pub struct ColumnBounds {
    /// Stable schema column id the bound constrains.
    pub column_id: u32,
    /// Which extremes family the bound values live in.
    pub domain: BoundDomain,
    /// Inclusive lower bound in the domain's integer units.
    pub lower: Option<i128>,
    /// Inclusive upper bound in the domain's integer units.
    pub upper: Option<i128>,
}

/// The extremes family a [`ColumnBounds`] compares against. A mismatched
/// family never prunes.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum BoundDomain {
    Int,
    UInt,
    /// Native temporal units of the named kind.
    Temporal(NativeUnits),
}

/// Whether a segment's statistics prove every live row fails one of the
/// bounds. NULL values fail range predicates, so non-NULL extremes decide;
/// an all-NULL column fails them all. Callers gate on clean, key-disjoint
/// manifests — under overlapping row versions value pruning is unsound.
pub(crate) fn sma_disjoint(meta: &SegmentMeta, bounds: &[ColumnBounds]) -> bool {
    let Some(smas) = &meta.smas else { return false };
    if smas.tombstones > 0 {
        return false;
    }
    for bound in bounds {
        let Some(column) = smas
            .columns
            .iter()
            .find(|column| column.column_id == bound.column_id)
        else {
            continue;
        };
        if column.non_null == 0 && smas.live_rows > 0 {
            return true;
        }
        let Some(extremes) = column.extremes else {
            continue;
        };
        let range = match (bound.domain, extremes) {
            (BoundDomain::Int, SmaExtremes::Int { min, max }) => {
                Some((i128::from(min), i128::from(max)))
            }
            (BoundDomain::UInt, SmaExtremes::UInt { min, max }) => {
                Some((i128::from(min), i128::from(max)))
            }
            (
                BoundDomain::Temporal(units),
                SmaExtremes::Temporal {
                    min,
                    max,
                    units: kind,
                },
            ) if units == kind => Some((i128::from(min), i128::from(max))),
            _ => None,
        };
        let Some((min, max)) = range else { continue };
        if bound.lower.is_some_and(|lower| max < lower)
            || bound.upper.is_some_and(|upper| min > upper)
        {
            return true;
        }
    }
    false
}

/// Computes per-column SMAs for a segment's rows. Columns whose type or
/// contents fall outside the supported statistics keep only the non-NULL
/// count, which still answers COUNT(column).
///
/// A column's statistics read that column alone, so `spread` computes them
/// across the ingest pool, a column to a thread; the result is the same
/// either way.
#[allow(clippy::too_many_lines)]
pub(crate) fn compute_segment_smas(
    schema: &TableSchema,
    rows: &[StoredRow],
    sketches: &BTreeMap<u32, crate::sketch::DistinctSketch>,
    spread: bool,
) -> SegmentSmas {
    let tombstones = rows.iter().filter(|row| row.is_deleted()).count() as u64;
    let live_rows = rows.len() as u64 - tombstones;
    let column_sma = |index: usize, column: &pintail_types::Column| {
        let mut non_null = 0_u64;
        let mut int_sum = Some(0_i128);
        let mut int_extremes: Option<(i128, i128)> = None;
        let mut float_sum = Some(0.0_f64);
        let mut float_extremes: Option<(f64, f64)> = None;
        let decimal_scale = match column.data_type() {
            DataType::Decimal { scale, .. } => Some(scale),
            _ => None,
        };
        // Temporal columns fold their native units (days/microseconds)
        // into extremes; sums over dates are meaningless and stay unset.
        let temporal_units = match column.data_type() {
            DataType::Date32 | DataType::DateTime64 { .. } => {
                NativeUnits::for_data_type(column.data_type())
            }
            _ => None,
        };
        // One numeric family per column; the first value outside it
        // clears every statistic except the non-NULL count.
        let mut family: Option<u8> = None;
        let mut supported = true;
        for row in rows {
            if row.is_deleted() {
                continue;
            }
            let value = &row.values()[index];
            if matches!(value, Value::Null) {
                continue;
            }
            non_null += 1;
            if !supported {
                continue;
            }
            let observed = match (value, decimal_scale, temporal_units) {
                (Value::Utf8(text), Some(scale), _) => {
                    pintail_types::parse_decimal_scaled(text, scale).map(|units| (3, units, 0.0))
                }
                (Value::Utf8(text), None, Some(units)) => units
                    .parse_exact(text)
                    .map(|value| (5, i128::from(value), 0.0)),
                (Value::Int64(value), None, None) => Some((1, i128::from(*value), 0.0)),
                (Value::UInt64(value), None, None) => Some((2, i128::from(*value), 0.0)),
                (Value::Float64(value), None, None) => Some((4, 0, value.get())),
                _ => None,
            };
            let Some((kind, integer, float)) = observed else {
                supported = false;
                continue;
            };
            if *family.get_or_insert(kind) != kind {
                supported = false;
                continue;
            }
            if kind == 4 {
                float_sum = float_sum
                    .map(|sum| sum + float)
                    .filter(|sum| sum.is_finite());
                float_extremes = Some(match float_extremes {
                    Some((min, max)) => (min.min(float), max.max(float)),
                    None => (float, float),
                });
            } else {
                int_sum = int_sum.and_then(|sum| sum.checked_add(integer));
                int_extremes = Some(match int_extremes {
                    Some((min, max)) => (min.min(integer), max.max(integer)),
                    None => (integer, integer),
                });
            }
        }
        let (sum, extremes) = if !supported || non_null == 0 {
            (None, None)
        } else {
            match family {
                Some(1) => (
                    int_sum.map(SmaSum::Int),
                    int_extremes.map(|(min, max)| SmaExtremes::Int {
                        min: i64::try_from(min).expect("i64 addends"),
                        max: i64::try_from(max).expect("i64 addends"),
                    }),
                ),
                Some(2) => (
                    int_sum.map(SmaSum::Int),
                    int_extremes.map(|(min, max)| SmaExtremes::UInt {
                        min: u64::try_from(min).expect("u64 addends"),
                        max: u64::try_from(max).expect("u64 addends"),
                    }),
                ),
                Some(3) => {
                    let scale = decimal_scale.expect("decimal family implies scale");
                    (
                        int_sum.map(|units| SmaSum::DecimalUnits { units, scale }),
                        int_extremes.map(|(min, max)| SmaExtremes::DecimalUnits {
                            min,
                            max,
                            scale,
                        }),
                    )
                }
                Some(4) => (
                    float_sum.map(SmaSum::Float),
                    float_extremes.map(|(min, max)| SmaExtremes::Float { min, max }),
                ),
                Some(5) => (
                    None,
                    int_extremes.and_then(|(min, max)| {
                        let units = temporal_units?;
                        Some(SmaExtremes::Temporal {
                            min: i64::try_from(min).expect("native units fit i64"),
                            max: i64::try_from(max).expect("native units fit i64"),
                            units,
                        })
                    }),
                ),
                _ => (None, None),
            }
        };
        ColumnSma {
            column_id: column.id(),
            non_null,
            sum,
            extremes,
            distinct: sketches.get(&column.id()).copied(),
        }
    };
    let columns = if spread {
        crate::ingest_pool::ingest_map(schema.columns().iter().collect(), |index, column| {
            Ok::<_, std::convert::Infallible>(column_sma(index, column))
        })
        .unwrap_or_else(|never| match never {})
    } else {
        schema
            .columns()
            .iter()
            .enumerate()
            .map(|(index, column)| column_sma(index, column))
            .collect()
    };
    SegmentSmas {
        live_rows,
        tombstones,
        columns,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Compression {
    None = 0,
    Lz4 = 1,
    Zstd = 2,
    /// Writer policy only. Stored blocks carry either `None` or `Lz4`.
    AdaptiveLz4 = 3,
    /// Stored layout only: a plain text payload split at value boundaries
    /// into frames compressed one by one, so a read of a few rows
    /// decompresses only the frames that hold them.
    Framed = 4,
}

impl Compression {
    fn decode(tag: u8, format_version: u8) -> Result<Self, String> {
        match tag {
            0 if format_version >= 3 => Ok(Self::None),
            0 => Err(format!(
                "raw block compression requires format version 3, found {format_version}"
            )),
            1 => Ok(Self::Lz4),
            2 => Ok(Self::Zstd),
            4 if format_version >= FRAMED_BLOCK_VERSION => Ok(Self::Framed),
            _ => Err(format!("unknown block compression {tag}")),
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum LogicalType {
    Boolean = 0,
    Int64 = 1,
    UInt64 = 2,
    Float64 = 3,
    Utf8 = 4,
    Binary = 5,
    PrimaryKey = 6,
}

/// A fixed-width unit representation for a text-carried column, eligible
/// only when every stored value round-trips text -> units -> identical text
/// (PTSEG v2; docs/decisions.md "PTSEG v2 approved").
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum NativeUnits {
    /// Days since 1970-01-01 for `Date32` columns.
    Date,
    /// Microseconds since the epoch for `DateTime64` columns; the fractional
    /// precision needed to regenerate canonical text.
    DateTime { fsp: u8 },
    /// Scaled integers for `Decimal` columns with precision <= 18 (fits i64).
    Decimal { scale: u8 },
}

impl NativeUnits {
    /// The native representation a column's declared type could use, if any.
    #[must_use]
    pub fn for_data_type(data_type: DataType) -> Option<Self> {
        match data_type {
            DataType::Date32 => Some(Self::Date),
            DataType::DateTime64 { fsp } => Some(Self::DateTime { fsp }),
            DataType::Decimal { precision, scale }
                if precision <= pintail_types::NATIVE_DECIMAL_MAX_PRECISION =>
            {
                Some(Self::Decimal { scale })
            }
            _ => None,
        }
    }

    /// Parses one canonical text value into units, returning `None` unless
    /// the units regenerate the identical text (the round-trip guarantee the
    /// v2 writer requires before storing units instead of text).
    ///
    /// The guarantee is decided from the text's shape rather than by
    /// formatting the units back: a scan interleaving changed rows into a
    /// packed column asks this once per changed value, and building a
    /// string to compare against cost several times the parse.
    #[must_use]
    pub fn parse_exact(self, text: &str) -> Option<i64> {
        match self {
            // The parser takes only `YYYY-MM-DD` of a real calendar day,
            // which is the one text its day count formats back to.
            Self::Date => pintail_types::parse_date_days(text),
            // As for a date, with exactly the declared fraction digits.
            Self::DateTime { fsp } => {
                let length = match fsp {
                    0 => 19,
                    1..=6 => 20 + usize::from(fsp),
                    _ => return None,
                };
                if text.len() != length {
                    return None;
                }
                pintail_types::parse_datetime_micros(text)
            }
            Self::Decimal { scale } => {
                if !decimal_text_is_canonical(text.as_bytes(), scale) {
                    return None;
                }
                let scaled = pintail_types::parse_decimal_scaled(text, scale)?;
                // A negative sign on zero does not format back.
                if scaled == 0 && text.starts_with('-') {
                    return None;
                }
                i64::try_from(scaled).ok()
            }
        }
    }

    /// [`Self::parse_exact`], or for a calendar column the zero date it
    /// spells (`0000-00-00`, or the zero datetime with exactly the declared
    /// fraction digits): the unit the executor packs it as, below every
    /// real date, which [`Self::format`] spells back. A scan reading changed
    /// rows into a packed column takes these units; statistics, which
    /// prove a column holds only real dates, keep to [`Self::parse_exact`].
    #[must_use]
    pub fn parse_units(self, text: &str) -> Option<i64> {
        match self.parse_exact(text) {
            Some(units) => Some(units),
            None => match self {
                Self::Date => (text == "0000-00-00").then_some(pintail_types::ZERO_DATE_DAYS),
                Self::DateTime { .. } => {
                    (self.format(pintail_types::ZERO_DATETIME_MICROS).as_deref() == Some(text))
                        .then_some(pintail_types::ZERO_DATETIME_MICROS)
                }
                Self::Decimal { .. } => None,
            },
        }
    }

    /// [`Self::parse_exact`] as it is defined: the units, when formatting
    /// them regenerates the text.
    #[cfg(test)]
    fn parse_round_trip(self, text: &str) -> Option<i64> {
        match self {
            Self::Date => {
                let days = pintail_types::parse_date_days(text)?;
                (pintail_types::format_date_days(days).as_deref() == Some(text)).then_some(days)
            }
            Self::DateTime { fsp } => {
                let micros = pintail_types::parse_datetime_micros(text)?;
                (pintail_types::format_datetime_micros(micros, fsp).as_deref() == Some(text))
                    .then_some(micros)
            }
            Self::Decimal { scale } => {
                let scaled = pintail_types::parse_decimal_scaled(text, scale)?;
                let scaled = i64::try_from(scaled).ok()?;
                (pintail_types::format_decimal_scaled(i128::from(scaled), scale) == text)
                    .then_some(scaled)
            }
        }
    }

    /// Regenerates the canonical text for stored units, the zero date's
    /// unit included. `None` indicates corruption: the writer only stores
    /// units that round-trip.
    #[must_use]
    pub fn format(self, units: i64) -> Option<String> {
        match self {
            Self::Date => pintail_types::format_date_units(units),
            Self::DateTime { fsp } => pintail_types::format_datetime_units(units, fsp),
            Self::Decimal { scale } => Some(pintail_types::format_decimal_scaled(
                i128::from(units),
                scale,
            )),
        }
    }
}

/// Whether decimal text has the one shape fixed-scale formatting produces:
/// an optional minus, integer digits without a leading zero (or the single
/// digit zero), and exactly `scale` fraction digits after a dot when the
/// scale is not zero.
fn decimal_text_is_canonical(bytes: &[u8], scale: u8) -> bool {
    let digits = bytes.strip_prefix(b"-").unwrap_or(bytes);
    let scale = usize::from(scale);
    let integer = if scale == 0 {
        digits
    } else {
        let Some(split) = digits.len().checked_sub(scale + 1) else {
            return false;
        };
        if digits[split] != b'.' || !digits[split + 1..].iter().all(u8::is_ascii_digit) {
            return false;
        }
        &digits[..split]
    };
    !integer.is_empty()
        && integer.iter().all(u8::is_ascii_digit)
        && (integer.len() == 1 || integer[0] != b'0')
}

/// Whether a stored column's wire type is valid for its schema type: the
/// declared physical carrier always is; wire `Int64` additionally is for
/// columns with a native-unit representation (PTSEG v2 stores units).
fn wire_type_compatible(data_type: DataType, logical_type: LogicalType) -> bool {
    LogicalType::from_data_type(data_type) == logical_type
        || (logical_type == LogicalType::Int64 && NativeUnits::for_data_type(data_type).is_some())
}

/// Rewrites a native column's unit cells back into their canonical text
/// carrier, so downstream consumers keep seeing v1-shaped values (task #10
/// step A; step B will hand units through to the executor untouched).
fn format_native_cells(
    path: &Path,
    units: NativeUnits,
    cells: &mut [Cell],
) -> Result<(), StoreError> {
    for cell in cells.iter_mut() {
        match cell {
            Cell::Null => {}
            Cell::Int64(value) => {
                let text = units.format(*value).ok_or_else(|| {
                    corrupt(path, 0, "native units outside the canonical text range")
                })?;
                *cell = Cell::Utf8(text);
            }
            _ => return Err(corrupt(path, 0, "native column holds a non-integer cell")),
        }
    }
    Ok(())
}

/// The units the writer stores for one value of a native column: those of
/// a value that round-trips exactly, and from format 8 the zero date's
/// unit as well, so a calendar column holding the zero date stays native.
fn stored_units(units: NativeUnits, text: &str) -> Option<i64> {
    if written_format_version() >= ZERO_DATE_UNITS_VERSION {
        units.parse_units(text)
    } else {
        units.parse_exact(text)
    }
}

/// Decides whether every value of one projected column can be stored as
/// fixed-width units: `Some(units)` (with `None` per null slot) only when
/// each non-null value passes the exact round-trip check (or, from format
/// 8, is the zero date).
#[allow(dead_code)] // consumed by the v2 writer (task #10 step A)
pub(crate) fn probe_native_column(
    units: NativeUnits,
    rows: &[StoredRow],
    value_index: usize,
) -> Option<Vec<Option<i64>>> {
    let mut parsed = Vec::with_capacity(rows.len());
    for row in rows {
        match &row.values()[value_index] {
            Value::Null => parsed.push(None),
            Value::Utf8(text) => parsed.push(Some(stored_units(units, text)?)),
            _ => return None,
        }
    }
    Some(parsed)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Encoding {
    Plain = 0,
    Dictionary = 1,
    RunLength = 2,
    BitPacked = 3,
    DeltaBitPacked = 4,
    /// A dictionary whose value indexes are one or two bytes wide, as few
    /// as its entry count needs.
    NarrowDictionary = 5,
}

impl Encoding {
    fn decode(tag: u8) -> Result<Self, String> {
        match tag {
            0 => Ok(Self::Plain),
            1 => Ok(Self::Dictionary),
            2 => Ok(Self::RunLength),
            3 => Ok(Self::BitPacked),
            4 => Ok(Self::DeltaBitPacked),
            5 => Ok(Self::NarrowDictionary),
            _ => Err(format!("unknown block encoding {tag}")),
        }
    }
}

impl LogicalType {
    fn from_data_type(data_type: DataType) -> Self {
        match data_type.storage_type() {
            DataType::Boolean => Self::Boolean,
            DataType::Int64 => Self::Int64,
            DataType::UInt64 => Self::UInt64,
            DataType::Float64 => Self::Float64,
            DataType::Utf8 => Self::Utf8,
            DataType::Binary => Self::Binary,
            _ => unreachable!("storage_type returns a physical scalar type"),
        }
    }

    fn decode(tag: u8) -> Result<Self, String> {
        match tag {
            0 => Ok(Self::Boolean),
            1 => Ok(Self::Int64),
            2 => Ok(Self::UInt64),
            3 => Ok(Self::Float64),
            4 => Ok(Self::Utf8),
            5 => Ok(Self::Binary),
            6 => Ok(Self::PrimaryKey),
            _ => Err(format!("unknown logical type {tag}")),
        }
    }
}

enum ColumnSource {
    Key,
    Version,
    Tombstone,
    Value(usize),
}

struct ColumnSpec {
    id: u32,
    logical_type: LogicalType,
    source: ColumnSource,
    /// `Some` when this column's rows all passed the exact round-trip probe
    /// and will be stored as fixed-width units (wire type `Int64`).
    native: Option<NativeUnits>,
}

pub(crate) fn schema_fingerprint(schema: &TableSchema) -> u64 {
    let mut encoder = Encoder::new();
    encoder.u32(schema.version());
    encoder.u8(key_mode_tag(schema.key_mode()));
    encoder.u32(u32::try_from(schema.columns().len()).unwrap_or(u32::MAX));
    for column in schema.columns() {
        encoder.u32(column.id());
        encode_schema_data_type(&mut encoder, column.data_type());
        encoder.u8(u8::from(column.is_nullable()));
        encoder.raw(column.name().as_bytes());
        encoder.u8(0);
    }
    xxh3_64(&encoder.finish())
}

fn encode_schema_data_type(encoder: &mut Encoder, data_type: DataType) {
    match data_type {
        DataType::Boolean => encoder.u8(0),
        DataType::Int64 => encoder.u8(1),
        DataType::UInt64 => encoder.u8(2),
        DataType::Float64 => encoder.u8(3),
        DataType::Utf8 => encoder.u8(4),
        DataType::Binary => encoder.u8(5),
        DataType::Int8 => encoder.u8(6),
        DataType::Int16 => encoder.u8(7),
        DataType::Int32 => encoder.u8(8),
        DataType::UInt8 => encoder.u8(9),
        DataType::UInt16 => encoder.u8(10),
        DataType::UInt32 => encoder.u8(11),
        DataType::Float32 => encoder.u8(12),
        DataType::Decimal { precision, scale } => {
            encoder.u8(13);
            encoder.u8(precision);
            encoder.u8(scale);
        }
        DataType::Date32 => encoder.u8(14),
        DataType::DateTime64 { fsp } => {
            encoder.u8(15);
            encoder.u8(fsp);
        }
        DataType::Time64 { fsp } => {
            encoder.u8(16);
            encoder.u8(fsp);
        }
        DataType::Json => encoder.u8(17),
        DataType::Year => encoder.u8(18),
    }
}

fn key_mode_tag(key_mode: KeyMode) -> u8 {
    match key_mode {
        KeyMode::Primary => 0,
        KeyMode::Unique => 1,
        KeyMode::AppendRowId => 2,
    }
}

/// The ID in the name of a segment's file, or of one half written.
pub(crate) fn id_in_name(file_name: &str) -> Option<u64> {
    let name = file_name.strip_prefix('.').unwrap_or(file_name);
    let (id, _) = name.strip_prefix("segment-")?.split_once('.')?;
    id.parse().ok()
}

pub(crate) fn write(
    directory: &Path,
    id: u64,
    schema: &TableSchema,
    rows: &[StoredRow],
    block_rows: usize,
    compression: Compression,
    unique_keys: bool,
) -> Result<SegmentMeta, StoreError> {
    write_columns(
        directory,
        id,
        schema,
        rows,
        block_rows,
        compression,
        unique_keys,
        false,
    )
}

/// [`write`] with the columns encoded across the ingest threads
/// ([`crate::ingest_pool`]). Each column's bytes depend on that column
/// alone and are laid down in schema order, so the file is the one
/// [`write`] produces. For the writes replication waits on - a copied
/// chunk, a flush; a merge keeps to its own paced thread.
pub(crate) fn write_spread(
    directory: &Path,
    id: u64,
    schema: &TableSchema,
    rows: &[StoredRow],
    block_rows: usize,
    compression: Compression,
    unique_keys: bool,
) -> Result<SegmentMeta, StoreError> {
    write_columns(
        directory,
        id,
        schema,
        rows,
        block_rows,
        compression,
        unique_keys,
        true,
    )
}

#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
fn write_columns(
    directory: &Path,
    id: u64,
    schema: &TableSchema,
    rows: &[StoredRow],
    block_rows: usize,
    compression: Compression,
    unique_keys: bool,
    spread: bool,
) -> Result<SegmentMeta, StoreError> {
    if rows.is_empty() {
        return Err(StoreError::FormatLimit(
            "cannot write an empty segment".to_owned(),
        ));
    }
    if block_rows == 0 {
        return Err(StoreError::FormatLimit(
            "segment block row target must be non-zero".to_owned(),
        ));
    }

    let (block_rows, decoded) = divide_into_blocks(rows, block_rows);
    let fingerprint = schema_fingerprint(schema);
    let min_version = rows.iter().map(StoredRow::version).min().unwrap_or(0);
    let max_version = rows.iter().map(StoredRow::version).max().unwrap_or(0);
    let min_key = rows.first().expect("non-empty rows").key().clone();
    let max_key = rows.last().expect("non-empty rows").key().clone();
    let bloom = build_bloom(rows)?;
    let mut specs = column_specs(schema);
    // PTSEG v2: a text-carried Decimal/Date32/DateTime64 column whose every
    // value passes the exact round-trip probe is stored as fixed-width
    // units under wire type Int64; one failing value keeps the column on
    // the v1 text path.
    // Each column is probed on its own, so a spread write probes them
    // across the pool as it encodes them.
    #[cfg(test)]
    let probed_format = written_format_version();
    let probe = |spec: &ColumnSpec| {
        // The probe depends on the format being written, which a test
        // sets per thread: the thread probing this column has to share it.
        #[cfg(test)]
        write_format_version_for_test(probed_format);
        let ColumnSource::Value(index) = spec.source else {
            return None;
        };
        let units = NativeUnits::for_data_type(schema.columns()[index].data_type())?;
        probe_native_column(units, rows, index).map(|_| units)
    };
    let natives = if spread {
        crate::ingest_pool::ingest_map(specs.iter().collect(), |_, spec| {
            Ok::<_, std::convert::Infallible>(probe(spec))
        })
        .unwrap_or_else(|never| match never {})
    } else {
        specs.iter().map(probe).collect::<Vec<_>>()
    };
    for (spec, native) in specs.iter_mut().zip(natives) {
        if let Some(units) = native {
            spec.logical_type = LogicalType::Int64;
            spec.native = Some(units);
        }
    }
    let file_name = format!("segment-{id:020}.ptseg");
    let path = directory.join(&file_name);
    let temporary = directory.join(format!(".{file_name}.tmp"));
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&temporary)
        .map_err(|error| StoreError::io(format!("create {}", temporary.display()), error))?;
    let mut header = Encoder::new();
    header.raw(MAGIC);
    let format_version = written_format_version();
    header.u8(format_version);
    header.u32(schema.version());
    header.u64(fingerprint);
    header.u64(rows.len() as u64);
    header.length(specs.len(), "segment column count")?;
    header.length(block_rows, "segment block row target")?;
    let header = header.finish();
    file.write_all(&header)
        .map_err(|error| StoreError::io(format!("write {}", temporary.display()), error))?;
    let mut position = header.len();
    let mut column_offsets = Vec::with_capacity(specs.len());
    let mut descriptors = Vec::with_capacity(specs.len() * COLUMN_DESCRIPTOR_LENGTH);
    let mut sketches = BTreeMap::new();
    let encode = |spec: &ColumnSpec| {
        // A test writes an earlier format through a per-thread switch,
        // which the thread encoding this column has to share.
        #[cfg(test)]
        write_format_version_for_test(format_version);
        let mut column = Encoder::new();
        let sketch = write_column(&mut column, spec, rows, block_rows, compression)?;
        Ok::<_, StoreError>((column.finish(), sketch))
    };
    // Spread, every column is encoded before the first is written; kept
    // on this thread, each is written as it is encoded and then dropped.
    let mut spread_columns = if spread {
        Some(
            crate::ingest_pool::ingest_map(specs.iter().collect(), |_, spec| encode(spec))?
                .into_iter(),
        )
    } else {
        None
    };
    for spec in &specs {
        column_offsets.push(position as u64);
        let (column, sketch) = match spread_columns.as_mut().and_then(Iterator::next) {
            Some(encoded) => encoded,
            None => encode(spec)?,
        };
        sketches.insert(spec.id, sketch);
        descriptors.extend_from_slice(&column[..COLUMN_DESCRIPTOR_LENGTH]);
        file.write_all(&column)
            .map_err(|error| StoreError::io(format!("write {}", temporary.display()), error))?;
        position = position.saturating_add(column.len());
    }
    let mut postings = Vec::new();
    if format_version >= POSTINGS_VERSION {
        for (column_id, index) in crate::store::side_index::persisted_columns(directory, schema) {
            let Some(section) = crate::store::side_index::encode_row_postings(rows, index) else {
                continue;
            };
            postings.push(PostingsEntry {
                column_id,
                offset: position as u64,
                length: section.len() as u64,
                checksum: xxh3_64(&section),
            });
            file.write_all(&section)
                .map_err(|error| StoreError::io(format!("write {}", temporary.display()), error))?;
            position = position.saturating_add(section.len());
        }
    }

    let footer_offset = position as u64;
    let mut footer = Encoder::new();
    footer.raw(FOOTER_MAGIC);
    footer.u64(rows.len() as u64);
    footer.u64(min_version);
    footer.u64(max_version);
    footer.u64(fingerprint);
    footer.u64(rows.len() as u64);
    encode_key(&mut footer, &min_key)?;
    encode_key(&mut footer, &max_key)?;
    footer.length(column_offsets.len(), "footer column count")?;
    for offset in column_offsets {
        footer.u64(offset);
    }

    let sparse_count = rows.len().div_ceil(block_rows);
    footer.length(sparse_count, "sparse primary-key index")?;
    for row_index in (0..rows.len()).step_by(block_rows) {
        footer.u64(row_index as u64);
        encode_key(&mut footer, rows[row_index].key())?;
    }
    footer.bytes(&bloom, "primary-key bloom filter")?;
    if format_version >= DESCRIPTOR_DIGEST_VERSION {
        footer.u64(descriptor_digest(&header[MAGIC.len()..], &descriptors));
    }
    if format_version >= POSTINGS_VERSION {
        footer.length(postings.len(), "side-index postings directory")?;
        for entry in &postings {
            footer.u32(entry.column_id);
            footer.u64(entry.offset);
            footer.u64(entry.length);
            footer.u64(entry.checksum);
        }
    }
    let footer_checksum = xxh3_64(footer.as_slice());
    footer.u64(footer_checksum);
    footer.u64(footer_offset);
    let footer = footer.finish();
    let written = footer_offset.saturating_add(footer.len() as u64);
    file.write_all(&footer)
        .and_then(|()| file.sync_all())
        .map_err(|error| StoreError::io(format!("write {}", temporary.display()), error))?;
    std::fs::rename(&temporary, &path).map_err(|error| {
        StoreError::io(
            format!(
                "publish segment {} as {}",
                temporary.display(),
                path.display()
            ),
            error,
        )
    })?;
    sync_directory(directory)?;

    Ok(SegmentMeta::entered(
        SegmentFacts {
            id,
            file_name,
            row_count: rows.len() as u64,
            min_version,
            max_version,
            schema_fingerprint: fingerprint,
            min_key,
            max_key,
            bloom,
            unique_keys,
            smas: Some(compute_segment_smas(schema, rows, &sketches, spread)),
        },
        Some(written),
        Some(decoded),
    ))
}

/// A block of rows wider than this in all is divided, 32 MB: eight of them
/// are what one merge may hold.
fn wide_block_bytes() -> usize {
    crate::store::decoded_of_one() / 8
}
/// What the blocks of such a segment hold at most, 8 MB, or its widest row
/// and as much again, up to 8 MB of others.
fn divided_block_bytes() -> usize {
    crate::store::decoded_of_one() / 32
}

/// How many rows a block of `rows` holds, and what they take in memory. A
/// reader of rows, and every merge, holds a block of each segment it reads,
/// so a block of `block_rows` documents would be hundreds of megabytes. The
/// format has always named the number, so any build reads another one.
fn divide_into_blocks(rows: &[StoredRow], block_rows: usize) -> (usize, Decoded) {
    let bytes = rows
        .iter()
        .map(StoredRow::estimated_bytes)
        .collect::<Vec<_>>();
    let decoded = |block_rows: usize| {
        let blocks = bytes.chunks(block_rows).map(|block| block.iter().sum());
        Decoded::of_blocks(block_rows, blocks)
    };
    let mut block_rows = block_rows;
    let mut held = decoded(block_rows);
    if held.block > wide_block_bytes() {
        // One very large row is a block of its own size, and no reason to
        // leave the others in blocks of a few rows. Where every row is as
        // large, two in a block would halve the layers one merge can hold.
        let widest = bytes.iter().copied().max().unwrap_or(0);
        let few = divided_block_bytes();
        let beside_the_widest = widest.saturating_add(widest.min(few));
        let most = few.max(beside_the_widest);
        // At least once: that is how a divided one is known.
        while block_rows > 1 {
            block_rows /= 2;
            held = decoded(block_rows);
            if held.block <= most {
                break;
            }
        }
    }
    (block_rows, held)
}

/// What a row takes in memory without the text in it.
pub(crate) fn row_bytes_at_least(schema: &TableSchema) -> usize {
    size_of::<StoredRow>() + schema.columns().len() * size_of::<Value>()
}

/// Reads what a segment's rows take in memory from the headers of its
/// blocks. A block of values stored one by one says how long they are; one
/// that stores a repeated value once has to be looked into.
pub(crate) fn read_decoded(
    path: &Path,
    schema: &TableSchema,
) -> Result<(Decoded, usize), StoreError> {
    let mut decoder = FileDecoder::open(path)?;
    let here = |decoder: &FileDecoder, reason| corrupt_here(path, decoder, reason);
    let magic = decoder
        .raw(MAGIC.len())
        .map_err(|reason| here(&decoder, reason))?;
    if magic.as_slice() != MAGIC {
        return Err(corrupt(path, 0, "invalid segment magic"));
    }
    let format_version = read_format_version(path, &mut decoder)?;
    // Schema version and fingerprint, rows, then columns and rows a block.
    let mut header = || -> Result<(usize, usize), String> {
        decoder.skip(4 + 8 + 8)?;
        Ok((decoder.u32()? as usize, decoder.u32()? as usize))
    };
    let (columns, block_rows) = header().map_err(|reason| corrupt(path, 0, reason))?;
    let each_row = row_bytes_at_least(schema);
    let mut blocks: Vec<usize> = Vec::new();
    for _ in 0..columns {
        let mut head = || -> Result<(u32, u8, usize), String> {
            Ok((decoder.u32()?, decoder.u8()?, decoder.u32()? as usize))
        };
        let (id, logical_type, count) = head().map_err(|reason| here(&decoder, reason))?;
        let logical_type =
            LogicalType::decode(logical_type).map_err(|reason| here(&decoder, reason))?;
        // Dates and decimals lie in the file as numbers and in a row as text.
        let as_text = (logical_type == LogicalType::Int64)
            .then(|| schema.columns().iter().find(|column| column.id() == id))
            .flatten()
            .and_then(|column| NativeUnits::for_data_type(column.data_type()));
        for block in 0..count {
            let read =
                read_decoded_block(path, &mut decoder, logical_type, as_text, format_version)?;
            if block == blocks.len() {
                blocks.push(read.row_count.saturating_mul(each_row));
            }
            blocks[block] = blocks[block].saturating_add(read.bytes);
        }
    }
    let reads = decoder.reader.get_ref().reads;
    Ok((Decoded::of_blocks(block_rows, blocks.into_iter()), reads))
}

struct DecodedBlock {
    row_count: usize,
    /// What its values take beside their places in the rows.
    bytes: usize,
}

fn read_decoded_block(
    path: &Path,
    decoder: &mut FileDecoder,
    logical_type: LogicalType,
    as_text: Option<NativeUnits>,
    format_version: u8,
) -> Result<DecodedBlock, StoreError> {
    let start = decoder.decode_position();
    let mut head = || -> Result<(usize, usize, usize, Encoding, usize), String> {
        let payload = decoder.u32()? as usize;
        let row_count = decoder.u32()? as usize;
        // One bit a row, and none where nothing is NULL.
        let bitmap = decoder.u32()? as usize;
        if bitmap > row_count.div_ceil(8) {
            return Err("invalid null bitmap length".to_owned());
        }
        let nulls = decoder.raw(bitmap)?;
        let nulls = nulls.iter().map(|bits| bits.count_ones() as usize).sum();
        let encoding = Encoding::decode(decoder.u8()?)?;
        decoder.u8()?;
        let uncompressed = decoder.u32()? as usize;
        Ok((payload, row_count, nulls, encoding, uncompressed))
    };
    let (payload, row_count, nulls, encoding, uncompressed) =
        head().map_err(|reason| corrupt(path, start, reason))?;
    let at = |decoder: &FileDecoder, reason| corrupt_here(path, decoder, reason);
    let stored = row_count.saturating_sub(nulls);
    // The payload, its length before it and its checksum behind it.
    let end = start.saturating_add(payload).saturating_add(12);
    let on_heap = matches!(
        logical_type,
        LogicalType::Utf8 | LogicalType::Binary | LogicalType::PrimaryKey
    );
    let repeats = matches!(
        encoding,
        Encoding::Dictionary | Encoding::NarrowDictionary | Encoding::RunLength
    );
    let looked_into = matches!(as_text, Some(NativeUnits::Decimal { .. })) || (on_heap && repeats);
    let bytes = if looked_into {
        decoder
            .seek_to(start)
            .map_err(|reason| at(decoder, reason))?;
        let bytes = decoder
            .raw(payload.saturating_add(12))
            .map_err(|reason| at(decoder, reason))?;
        let mut block = Decoder::with_base_offset(&bytes, start);
        let parsed = parse_block(path, &mut block, format_version)?;
        let mut owned = Vec::new();
        let values = if parsed.compression == Compression::None {
            parsed.compressed
        } else {
            decompress_block_into(
                parsed.compression,
                parsed.compressed,
                parsed.uncompressed_length,
                &mut owned,
            )
            .map_err(|reason| corrupt(path, parsed.compressed_offset, reason))?;
            &owned
        };
        match as_text {
            Some(units) => {
                encoding::decode_payload(values, logical_type, encoding, stored).map(|cells| {
                    let text = |cell: &Cell| match cell {
                        Cell::Int64(value) => units.format(*value).map_or(0, |text| text.len()),
                        _ => 0,
                    };
                    cells.iter().map(text).sum()
                })
            }
            None => encoding::repeated_text_bytes(values, encoding, stored),
        }
        .map_err(|reason| corrupt(path, parsed.compressed_offset, reason))?
    } else {
        decoder
            .skip(end.saturating_sub(decoder.decode_position()))
            .map_err(|reason| at(decoder, reason))?;
        match as_text {
            // All of one length, but for the NULLs.
            Some(units) => {
                let length = units.format(0).map_or(0, |text| text.len());
                stored.saturating_mul(length)
            }
            // Each with its length before it.
            None if matches!(logical_type, LogicalType::Utf8 | LogicalType::Binary) => {
                uncompressed.saturating_sub(stored.saturating_mul(4))
            }
            None if on_heap => uncompressed,
            None => 0,
        }
    };
    Ok(DecodedBlock { row_count, bytes })
}

pub(crate) fn read(
    directory: &Path,
    meta: &SegmentMeta,
    schema: &TableSchema,
) -> Result<Vec<StoredRow>, StoreError> {
    let path = directory.join(&meta.file_name);
    verify(directory, meta, schema)?;

    let mut decoder = FileDecoder::open(&path)?;
    let magic = decoder
        .raw(MAGIC.len())
        .map_err(|reason| corrupt_here(&path, &decoder, reason))?;
    if magic.as_slice() != MAGIC {
        return Err(corrupt(&path, 0, "invalid segment magic"));
    }
    read_format_version(&path, &mut decoder)?;
    let schema_version = decoder
        .u32()
        .map_err(|reason| corrupt_here(&path, &decoder, reason))?;
    if schema_version > schema.version() {
        return Err(StoreError::SchemaMismatch {
            expected_version: schema.version(),
            actual_version: schema_version,
        });
    }
    let fingerprint = decoder
        .u64()
        .map_err(|reason| corrupt_here(&path, &decoder, reason))?;
    if fingerprint != meta.schema_fingerprint {
        return Err(StoreError::SchemaFingerprintMismatch {
            expected: meta.schema_fingerprint,
            actual: fingerprint,
        });
    }
    let row_count = usize::try_from(
        decoder
            .u64()
            .map_err(|reason| corrupt_here(&path, &decoder, reason))?,
    )
    .map_err(|_| corrupt_here(&path, &decoder, "row count does not fit usize"))?;
    check_header_row_count(&path, &decoder, row_count, meta)?;
    let column_count = decoder
        .u32()
        .map_err(|reason| corrupt_here(&path, &decoder, reason))? as usize;
    let _block_rows = decoder
        .u32()
        .map_err(|reason| corrupt_here(&path, &decoder, reason))?;

    let columns = read_file_segment_columns(
        &path,
        &mut decoder,
        schema,
        schema_version,
        row_count,
        column_count,
    )?;
    assemble_rows(&path, &decoder, columns, row_count)
}

struct DecodedColumns {
    keys: Vec<Cell>,
    versions: Vec<Cell>,
    tombstones: Vec<Cell>,
    values: Vec<Vec<Cell>>,
}

enum StreamColumnTarget {
    Key,
    Version,
    Tombstone,
    Value(usize),
}

struct StreamColumn {
    decoder: FileDecoder,
    logical_type: LogicalType,
    remaining_blocks: usize,
    target: StreamColumnTarget,
}

/// Bounded row cursor over one immutable columnar segment.
pub(crate) struct SegmentRowStream {
    path: PathBuf,
    columns: Vec<StreamColumn>,
    /// Schema columns the segment lacks, with the cell each of its rows
    /// reads for them: NULL, or the fill of a column added with a default.
    absent: Vec<(usize, Cell)>,
    /// Per schema column: the native-unit mapping its type is eligible for,
    /// used to rewrite v2 unit cells back into canonical text.
    native_values: Vec<Option<NativeUnits>>,
    schema_column_count: usize,
    include_values: bool,
    remaining_rows: usize,
    next_physical_index: usize,
    buffered_rows: std::vec::IntoIter<StoredRow>,
    /// Blocks of rows decoded so far, all columns of one as one.
    pub(crate) blocks_decoded: usize,
}

pub(crate) struct SegmentRowHeader {
    pub(crate) key: PrimaryKey,
    pub(crate) version: u64,
    pub(crate) deleted: bool,
    pub(crate) physical_index: usize,
}

impl SegmentRowStream {
    pub(crate) fn open(
        directory: &Path,
        meta: &SegmentMeta,
        schema: &TableSchema,
    ) -> Result<Self, StoreError> {
        Self::open_internal(directory, meta, schema, true)
    }

    pub(crate) fn open_headers(
        directory: &Path,
        meta: &SegmentMeta,
        schema: &TableSchema,
    ) -> Result<Self, StoreError> {
        Self::open_internal(directory, meta, schema, false)
    }

    #[allow(clippy::too_many_lines)]
    fn open_internal(
        directory: &Path,
        meta: &SegmentMeta,
        schema: &TableSchema,
        include_values: bool,
    ) -> Result<Self, StoreError> {
        verify(directory, meta, schema)?;
        let path = directory.join(&meta.file_name);
        let mut layout = FileDecoder::open(&path)?;
        let magic = layout
            .raw(MAGIC.len())
            .map_err(|reason| corrupt_here(&path, &layout, reason))?;
        if magic.as_slice() != MAGIC {
            return Err(corrupt(&path, 0, "invalid segment magic"));
        }
        let format_version = read_format_version(&path, &mut layout)?;
        let schema_version = layout
            .u32()
            .map_err(|reason| corrupt_here(&path, &layout, reason))?;
        if schema_version > schema.version() {
            return Err(StoreError::SchemaMismatch {
                expected_version: schema.version(),
                actual_version: schema_version,
            });
        }
        let fingerprint = layout
            .u64()
            .map_err(|reason| corrupt_here(&path, &layout, reason))?;
        if fingerprint != meta.schema_fingerprint {
            return Err(StoreError::SchemaFingerprintMismatch {
                expected: meta.schema_fingerprint,
                actual: fingerprint,
            });
        }
        let remaining_rows = usize::try_from(
            layout
                .u64()
                .map_err(|reason| corrupt_here(&path, &layout, reason))?,
        )
        .map_err(|_| corrupt_here(&path, &layout, "segment row count exceeds usize"))?;
        let column_count = layout
            .u32()
            .map_err(|reason| corrupt_here(&path, &layout, reason))?
            as usize;
        let block_rows = layout
            .u32()
            .map_err(|reason| corrupt_here(&path, &layout, reason))?;
        if block_rows == 0 {
            return Err(corrupt_here(
                &path,
                &layout,
                "segment block row target is zero",
            ));
        }

        let mut columns = Vec::with_capacity(column_count);
        let mut found_key = false;
        let mut found_version = false;
        let mut found_tombstone = false;
        let mut found_values = vec![false; schema.columns().len()];
        let mut expected_blocks = None;
        for _ in 0..column_count {
            let column_offset = layout.decode_position();
            let id = layout
                .u32()
                .map_err(|reason| corrupt_here(&path, &layout, reason))?;
            let logical_type = LogicalType::decode(
                layout
                    .u8()
                    .map_err(|reason| corrupt_here(&path, &layout, reason))?,
            )
            .map_err(|reason| corrupt_here(&path, &layout, reason))?;
            let block_count = layout
                .u32()
                .map_err(|reason| corrupt_here(&path, &layout, reason))?
                as usize;
            if expected_blocks
                .replace(block_count)
                .is_some_and(|count| count != block_count)
            {
                return Err(corrupt_here(&path, &layout, "column block counts differ"));
            }

            let target = match id {
                KEY_COLUMN_ID => {
                    if std::mem::replace(&mut found_key, true)
                        || logical_type != LogicalType::PrimaryKey
                    {
                        return Err(corrupt_here(
                            &path,
                            &layout,
                            "invalid or duplicate primary-key column",
                        ));
                    }
                    Some(StreamColumnTarget::Key)
                }
                VERSION_COLUMN_ID => {
                    if std::mem::replace(&mut found_version, true)
                        || logical_type != LogicalType::UInt64
                    {
                        return Err(corrupt_here(
                            &path,
                            &layout,
                            "invalid or duplicate version column",
                        ));
                    }
                    Some(StreamColumnTarget::Version)
                }
                TOMBSTONE_COLUMN_ID => {
                    if std::mem::replace(&mut found_tombstone, true)
                        || logical_type != LogicalType::Boolean
                    {
                        return Err(corrupt_here(
                            &path,
                            &layout,
                            "invalid or duplicate tombstone column",
                        ));
                    }
                    Some(StreamColumnTarget::Tombstone)
                }
                _ => {
                    let value_target = schema
                        .columns()
                        .iter()
                        .enumerate()
                        .find(|(_, column)| column.id() == id)
                        .map(|(index, column)| {
                            if found_values[index] {
                                return Err(corrupt_here(
                                    &path,
                                    &layout,
                                    format!("duplicate user column id {id}"),
                                ));
                            }
                            if !wire_type_compatible(column.data_type(), logical_type) {
                                return Err(StoreError::IncompatibleSchema(format!(
                                    "column {} ({id}) changed physical type",
                                    column.name()
                                )));
                            }
                            found_values[index] = true;
                            Ok(StreamColumnTarget::Value(index))
                        })
                        .transpose()?;
                    if include_values { value_target } else { None }
                }
            };

            if let Some(target) = target {
                let mut decoder = FileDecoder::over(std::sync::Arc::clone(layout.file()));
                decoder.format_version = Some(format_version);
                decoder
                    .seek_to(column_offset)
                    .map_err(|reason| corrupt_here(&path, &decoder, reason))?;
                let decoded_id = decoder
                    .u32()
                    .map_err(|reason| corrupt_here(&path, &decoder, reason))?;
                let decoded_type = LogicalType::decode(
                    decoder
                        .u8()
                        .map_err(|reason| corrupt_here(&path, &decoder, reason))?,
                )
                .map_err(|reason| corrupt_here(&path, &decoder, reason))?;
                let decoded_blocks = decoder
                    .u32()
                    .map_err(|reason| corrupt_here(&path, &decoder, reason))?
                    as usize;
                if (decoded_id, decoded_type, decoded_blocks) != (id, logical_type, block_count) {
                    return Err(corrupt_here(&path, &decoder, "column layout changed"));
                }
                columns.push(StreamColumn {
                    decoder,
                    logical_type,
                    remaining_blocks: block_count,
                    target,
                });
            }
            for _ in 0..block_count {
                let payload_length = layout
                    .u32()
                    .map_err(|reason| corrupt_here(&path, &layout, reason))?
                    as usize;
                layout
                    .skip(payload_length.saturating_add(8))
                    .map_err(|reason| corrupt_here(&path, &layout, reason))?;
            }
        }
        if !found_key || !found_version || !found_tombstone {
            return Err(corrupt_here(
                &path,
                &layout,
                "segment is missing a system column",
            ));
        }
        let mut absent = Vec::new();
        for (index, (column, found)) in schema.columns().iter().zip(found_values).enumerate() {
            if found {
                continue;
            }
            if !column.readable_when_absent() {
                return Err(StoreError::IncompatibleSchema(format!(
                    "required column {} ({}) is absent from schema version {schema_version}",
                    column.name(),
                    column.id()
                )));
            }
            if include_values {
                absent.push((index, absent_cell(column)));
            }
        }
        Ok(Self {
            path,
            columns,
            absent,
            native_values: schema
                .columns()
                .iter()
                .map(|column| NativeUnits::for_data_type(column.data_type()))
                .collect(),
            schema_column_count: schema.columns().len(),
            include_values,
            remaining_rows,
            next_physical_index: 0,
            buffered_rows: Vec::new().into_iter(),
            blocks_decoded: 0,
        })
    }

    pub(crate) fn next_row(&mut self) -> Result<Option<StoredRow>, StoreError> {
        loop {
            if let Some(row) = self.buffered_rows.next() {
                self.next_physical_index = self.next_physical_index.saturating_add(1);
                return Ok(Some(row));
            }
            if self.remaining_rows == 0 {
                if self
                    .columns
                    .iter()
                    .any(|column| column.remaining_blocks != 0)
                {
                    return Err(corrupt(&self.path, 0, "segment has extra column blocks"));
                }
                return Ok(None);
            }
            self.refill()?;
        }
    }

    /// Positions a freshly opened stream at the first block whose keys can
    /// reach `lo`, passing over the blocks before it without reading them.
    /// The rows skipped keep their physical indices, so late materialization
    /// still addresses them. Must be called before the first row is read.
    pub(crate) fn skip_to_key(
        &mut self,
        meta: &SegmentMeta,
        lo: &PrimaryKey,
    ) -> Result<(), StoreError> {
        if self.next_physical_index != 0 || self.buffered_rows.len() != 0 {
            return Err(StoreError::FormatLimit(
                "a segment stream can only seek before its first row".into(),
            ));
        }
        let layout = read_footer_layout(&self.path, meta)?;
        let first = match blocks_touching_key_range(
            &layout.sparse,
            &meta.max_key,
            meta.unique_keys,
            lo,
            &meta.max_key,
        ) {
            Some(blocks) => *blocks.start(),
            // Nothing at or after `lo`: skip everything.
            None => layout.sparse.len(),
        };
        if first == 0 {
            return Ok(());
        }
        let mut skipped_rows = None;
        for column in &mut self.columns {
            if column.remaining_blocks < first {
                return Err(corrupt(
                    &self.path,
                    column.decoder.decode_position(),
                    "column has fewer blocks than the sparse index",
                ));
            }
            let mut rows = 0_usize;
            for _ in 0..first {
                rows = rows
                    .saturating_add(skip_file_block(&self.path, &mut column.decoder)?.row_count);
            }
            column.remaining_blocks -= first;
            if skipped_rows
                .replace(rows)
                .is_some_and(|previous| previous != rows)
            {
                return Err(corrupt(
                    &self.path,
                    column.decoder.decode_position(),
                    "column block row count mismatch",
                ));
            }
        }
        let skipped = skipped_rows.unwrap_or(0);
        if skipped > self.remaining_rows {
            return Err(corrupt(
                &self.path,
                0,
                "skipped blocks hold more rows than the segment",
            ));
        }
        self.remaining_rows -= skipped;
        self.next_physical_index = skipped;
        Ok(())
    }

    pub(crate) fn next_header(&mut self) -> Result<Option<SegmentRowHeader>, StoreError> {
        let Some(row) = self.next_row()? else {
            return Ok(None);
        };
        Ok(Some(SegmentRowHeader {
            key: row.key().clone(),
            version: row.version(),
            deleted: row.is_deleted(),
            physical_index: self.next_physical_index.saturating_sub(1),
        }))
    }

    fn refill(&mut self) -> Result<(), StoreError> {
        self.blocks_decoded += 1;
        let mut keys = None;
        let mut versions = None;
        let mut tombstones = None;
        let value_count = if self.include_values {
            self.schema_column_count
        } else {
            0
        };
        let mut values = vec![None; value_count];
        let mut block_rows = None;
        let mut decode_position = 0;
        for column in &mut self.columns {
            if column.remaining_blocks == 0 {
                return Err(corrupt(
                    &self.path,
                    column.decoder.decode_position(),
                    "column ended before the segment row count",
                ));
            }
            let cells = read_file_block(&self.path, &mut column.decoder, column.logical_type)?;
            column.remaining_blocks -= 1;
            decode_position = column.decoder.decode_position();
            if block_rows
                .replace(cells.len())
                .is_some_and(|count| count != cells.len())
            {
                return Err(corrupt(
                    &self.path,
                    decode_position,
                    "column block row count mismatch",
                ));
            }
            match column.target {
                StreamColumnTarget::Key => keys = Some(cells),
                StreamColumnTarget::Version => versions = Some(cells),
                StreamColumnTarget::Tombstone => tombstones = Some(cells),
                StreamColumnTarget::Value(index) => {
                    let mut cells = cells;
                    if column.logical_type == LogicalType::Int64
                        && let Some(units) = self.native_values[index]
                    {
                        format_native_cells(&self.path, units, &mut cells)?;
                    }
                    values[index] = Some(cells);
                }
            }
        }
        let block_rows =
            block_rows.ok_or_else(|| corrupt(&self.path, 0, "segment has no columns"))?;
        if block_rows == 0 || block_rows > self.remaining_rows {
            return Err(corrupt(
                &self.path,
                decode_position,
                "invalid streamed block row count",
            ));
        }
        for (index, cell) in &self.absent {
            values[*index] = Some(vec![cell.clone(); block_rows]);
        }
        let decoded = DecodedColumns {
            keys: keys.ok_or_else(|| corrupt(&self.path, decode_position, "missing key block"))?,
            versions: versions
                .ok_or_else(|| corrupt(&self.path, decode_position, "missing version block"))?,
            tombstones: tombstones
                .ok_or_else(|| corrupt(&self.path, decode_position, "missing tombstone block"))?,
            values: values
                .into_iter()
                .map(|column| {
                    column
                        .ok_or_else(|| corrupt(&self.path, decode_position, "missing value block"))
                })
                .collect::<Result<Vec<_>, _>>()?,
        };
        let position = DecodeOffset(decode_position);
        let rows = assemble_rows(&self.path, &position, decoded, block_rows)?;
        self.remaining_rows -= block_rows;
        self.buffered_rows = rows.into_iter();
        Ok(())
    }
}

struct DecodeOffset(usize);

impl DecodePosition for DecodeOffset {
    fn decode_position(&self) -> usize {
        self.0
    }
}

fn read_file_segment_columns(
    path: &Path,
    decoder: &mut FileDecoder,
    schema: &TableSchema,
    schema_version: u32,
    row_count: usize,
    column_count: usize,
) -> Result<DecodedColumns, StoreError> {
    let mut keys = None;
    let mut versions = None;
    let mut tombstones = None;
    let mut values = vec![None; schema.columns().len()];
    for _ in 0..column_count {
        let (id, logical_type, column_cells) = read_file_column(path, decoder, row_count)?;
        match id {
            KEY_COLUMN_ID => assign_system_column(
                path,
                decoder,
                &mut keys,
                logical_type,
                LogicalType::PrimaryKey,
                column_cells,
                "primary key",
            )?,
            VERSION_COLUMN_ID => assign_system_column(
                path,
                decoder,
                &mut versions,
                logical_type,
                LogicalType::UInt64,
                column_cells,
                "version",
            )?,
            TOMBSTONE_COLUMN_ID => assign_system_column(
                path,
                decoder,
                &mut tombstones,
                logical_type,
                LogicalType::Boolean,
                column_cells,
                "tombstone",
            )?,
            _ => {
                let Some((index, column)) = schema
                    .columns()
                    .iter()
                    .enumerate()
                    .find(|(_, column)| column.id() == id)
                else {
                    continue;
                };
                if !wire_type_compatible(column.data_type(), logical_type) {
                    return Err(StoreError::IncompatibleSchema(format!(
                        "column {} ({id}) changed physical type",
                        column.name()
                    )));
                }
                let mut column_cells = column_cells;
                if logical_type == LogicalType::Int64
                    && let Some(units) = NativeUnits::for_data_type(column.data_type())
                {
                    format_native_cells(path, units, &mut column_cells)?;
                }
                if values[index].replace(column_cells).is_some() {
                    return Err(corrupt_here(
                        path,
                        decoder,
                        format!("duplicate user column id {id}"),
                    ));
                }
            }
        }
    }
    for (column, cells) in schema.columns().iter().zip(&mut values) {
        if cells.is_none() {
            if !column.readable_when_absent() {
                return Err(StoreError::IncompatibleSchema(format!(
                    "required column {} ({}) is absent from schema version {schema_version}",
                    column.name(),
                    column.id()
                )));
            }
            *cells = Some(vec![absent_cell(column); row_count]);
        }
    }
    Ok(DecodedColumns {
        keys: keys.ok_or_else(|| corrupt_here(path, decoder, "missing key column"))?,
        versions: versions.ok_or_else(|| corrupt_here(path, decoder, "missing version column"))?,
        tombstones: tombstones
            .ok_or_else(|| corrupt_here(path, decoder, "missing tombstone column"))?,
        values: values
            .into_iter()
            .map(|column| column.ok_or_else(|| corrupt_here(path, decoder, "missing user column")))
            .collect::<Result<Vec<_>, _>>()?,
    })
}

fn assemble_rows(
    path: &Path,
    decoder: &impl DecodePosition,
    columns: DecodedColumns,
    row_count: usize,
) -> Result<Vec<StoredRow>, StoreError> {
    let mut rows = Vec::with_capacity(row_count);
    let mut value_columns = columns
        .values
        .into_iter()
        .map(Vec::into_iter)
        .collect::<Vec<_>>();
    let row_cells = columns
        .keys
        .into_iter()
        .zip(columns.versions)
        .zip(columns.tombstones);
    for ((key, version), deleted) in row_cells {
        let Cell::Key(key) = key else {
            return Err(corrupt_here(path, decoder, "invalid key cell"));
        };
        let Cell::UInt64(version) = version else {
            return Err(corrupt_here(path, decoder, "invalid version cell"));
        };
        let Cell::Boolean(deleted) = deleted else {
            return Err(corrupt_here(path, decoder, "invalid tombstone cell"));
        };
        let row_values = value_columns
            .iter_mut()
            .map(|column| {
                column
                    .next()
                    .map(Cell::into_value)
                    .ok_or_else(|| corrupt_here(path, decoder, "missing user value"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        rows.push(StoredRow::new(key, row_values, version, deleted));
    }
    if rows.len() != row_count
        || value_columns
            .iter_mut()
            .any(|column| column.next().is_some())
    {
        return Err(corrupt_here(
            path,
            decoder,
            "decoded column row counts differ",
        ));
    }
    Ok(rows)
}

/// Loads and checksum-verifies a segment's footer bytes, returning them with
/// the footer offset and the 18-byte header.
fn read_verified_footer(path: &Path) -> Result<(Vec<u8>, usize, [u8; 18]), StoreError> {
    let mut file = File::open(path)
        .map_err(|error| StoreError::io(format!("open segment {}", path.display()), error))?;
    let length = usize::try_from(
        file.metadata()
            .map_err(|error| StoreError::io("stat segment footer", error))?
            .len(),
    )
    .map_err(|_| StoreError::FormatLimit("segment file length exceeds usize".into()))?;
    if length < 18 {
        return Err(corrupt(path, 0, "segment is shorter than its trailer"));
    }

    let mut header = [0_u8; 18];
    file.read_exact(&mut header)
        .map_err(|error| StoreError::io("read segment header", error))?;
    let trailer_offset = length - 16;
    file.seek(SeekFrom::Start(u64::try_from(trailer_offset).map_err(
        |_| StoreError::FormatLimit("segment trailer offset exceeds u64".into()),
    )?))
    .map_err(|error| StoreError::io("seek segment trailer", error))?;
    let mut trailer = [0_u8; 16];
    file.read_exact(&mut trailer)
        .map_err(|error| StoreError::io("read segment trailer", error))?;
    let expected = u64::from_le_bytes(
        trailer[..8]
            .try_into()
            .map_err(|_| corrupt(path, trailer_offset, "invalid footer checksum"))?,
    );
    let footer_offset =
        usize::try_from(u64::from_le_bytes(trailer[8..].try_into().map_err(
            |_| corrupt(path, trailer_offset + 8, "invalid footer offset"),
        )?))
        .map_err(|_| corrupt(path, trailer_offset + 8, "footer offset does not fit usize"))?;
    if footer_offset >= trailer_offset {
        return Err(corrupt(
            path,
            trailer_offset + 8,
            "footer offset is outside segment",
        ));
    }
    file.seek(SeekFrom::Start(u64::try_from(footer_offset).map_err(
        |_| StoreError::FormatLimit("segment footer offset exceeds u64".into()),
    )?))
    .map_err(|error| StoreError::io("seek segment footer", error))?;
    let mut footer = vec![0_u8; trailer_offset - footer_offset];
    file.read_exact(&mut footer)
        .map_err(|error| StoreError::io("read segment footer", error))?;
    if xxh3_64(&footer) != expected {
        return Err(corrupt(path, footer_offset, "footer checksum mismatch"));
    }
    if footer.get(..FOOTER_MAGIC.len()) != Some(FOOTER_MAGIC) {
        return Err(corrupt(path, footer_offset, "invalid footer magic"));
    }
    Ok((footer, footer_offset, header))
}

/// Reads the sparse primary-key index (one `(row ordinal, first key)` entry
/// per block) from a segment's checksum-verified footer.
pub(crate) fn read_sparse_index(
    directory: &Path,
    meta: &SegmentMeta,
) -> Result<Vec<(u64, PrimaryKey)>, StoreError> {
    let path = directory.join(&meta.file_name);
    Ok(read_footer_layout(&path, meta)?.sparse)
}

/// A segment's sparse primary-key index, read once per segment as it
/// exists on disk and shared after that.
///
/// A lookup of one key reads this to find the block that can hold the key,
/// and reading it means opening the file, reading and checksumming its
/// footer and parsing a key per block - more than the lookup itself once
/// the block is at hand.
pub(crate) fn sparse_index_shared(
    directory: &Path,
    meta: &SegmentMeta,
    schema: &TableSchema,
) -> Result<std::sync::Arc<Vec<(u64, PrimaryKey)>>, StoreError> {
    const CACHE_BYTES: usize = 16 * 1024 * 1024;
    #[derive(Default)]
    struct Cache {
        entries: HashMap<VerifiedKey, std::sync::Arc<Vec<(u64, PrimaryKey)>>>,
        bytes: usize,
    }
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Cache>> = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(Cache::default()));
    let path = directory.join(&meta.file_name);
    let key = verified_key(&path, meta, schema);
    if let Some(key) = &key
        && let Some(sparse) = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .get(key)
    {
        return Ok(sparse.clone());
    }
    // No I/O while holding the cache lock; two first readers may both read
    // the footer, and publishing either copy is harmless.
    let sparse = std::sync::Arc::new(read_footer_layout(&path, meta)?.sparse);
    if let Some(key) = key {
        let bytes = sparse_index_bytes(&sparse)
            .saturating_add(size_of::<VerifiedKey>() + key.0.as_os_str().len());
        if bytes <= CACHE_BYTES {
            let mut cache = cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !cache.entries.contains_key(&key) {
                if cache.bytes.saturating_add(bytes) > CACHE_BYTES || cache.entries.len() >= 8192 {
                    cache.entries.clear();
                    cache.bytes = 0;
                }
                cache.bytes += bytes;
                cache.entries.insert(key, sparse.clone());
            }
        }
    }
    Ok(sparse)
}

/// What a sparse index holds in memory: its entries' slots, each key's
/// parts and the text and bytes those parts own.
fn sparse_index_bytes(sparse: &[(u64, PrimaryKey)]) -> usize {
    sparse
        .iter()
        .map(|(_, first)| {
            size_of::<(u64, PrimaryKey)>()
                .saturating_add(
                    first
                        .parts()
                        .len()
                        .saturating_mul(size_of::<pintail_types::KeyPart>()),
                )
                .saturating_add(first.heap_bytes())
        })
        .fold(0_usize, usize::saturating_add)
}

/// The blocks a lookup of one key reads: one block of each column asked
/// for, decoded.
pub(crate) struct PointBlocks {
    /// The block of each column, in the order asked.
    pub(crate) columns: Vec<std::sync::Arc<DecodedColumn>>,
    /// How many of them had to be decoded for this lookup; the rest were
    /// already held.
    pub(crate) blocks_decoded: usize,
    /// Bytes each column's block decompressed to for this lookup: zero for
    /// a block already held.
    pub(crate) bytes_decompressed: Vec<u64>,
}

/// One block (`rows`, block-aligned) of each of `columns`, decoded, for a
/// lookup of a key that block can hold.
///
/// A row cannot be read out of a block without decoding the block: its
/// payload is compressed as a whole, and a delta-coded or length-prefixed
/// value is found only by walking the ones before it. So a lookup that
/// wants one row pays for a block of every column it names - unless the
/// block is one a recent lookup already decoded. Decoded blocks are
/// therefore held, and a lookup into a block held decodes nothing. A
/// segment file is immutable and the key names it as it is on disk under
/// one schema generation, so a held block cannot differ from what decoding
/// it again would give; a segment a later flush or compaction replaces is
/// another file, and its blocks age out with the rest.
///
/// What is held lives in the block cache, under its process-wide budget,
/// and belongs to no query: the reservation a decode makes against
/// `memory` is released before returning.
pub(crate) fn point_blocks(
    directory: &Path,
    meta: &SegmentMeta,
    schema: &TableSchema,
    columns: &[usize],
    rows: std::ops::Range<usize>,
    memory: &ScanMemoryBudget<'_>,
) -> Result<PointBlocks, StoreError> {
    let path = directory.join(&meta.file_name);
    let slot = verified_key(&path, meta, schema)
        .as_ref()
        .and_then(block_cache::segment_slot);
    let column_id = |column: usize| schema.columns().get(column).map(pintail_types::Column::id);
    let mut held: Vec<Option<std::sync::Arc<DecodedColumn>>> = columns
        .iter()
        .map(|column| {
            let slot = slot?;
            block_cache::decoded(slot, column_id(*column)?, rows.start)
        })
        .collect();
    let missing = columns
        .iter()
        .zip(&held)
        .filter(|(_, block)| block.is_none())
        .map(|(column, _)| *column)
        .collect::<Vec<_>>();
    let mut bytes_decompressed = vec![0_u64; columns.len()];
    if missing.is_empty() {
        return Ok(PointBlocks {
            columns: held.into_iter().flatten().collect(),
            blocks_decoded: 0,
            bytes_decompressed,
        });
    }
    // The decoded block is what is kept; its payload is not kept as well.
    let fetch = read_projected_pick(
        directory,
        meta,
        schema,
        &missing,
        RowPick::Ranges(std::slice::from_ref(&rows)),
        memory,
        false,
    )?;
    memory.release(fetch.reserved_bytes);
    let blocks_decoded = fetch.blocks_decoded;
    let mut decoded = fetch
        .columns
        .into_iter()
        .zip(fetch.column_decode)
        .map(|(column, decode)| (std::sync::Arc::new(column), decode.bytes_decompressed));
    for ((slot_held, column), bytes) in held.iter_mut().zip(columns).zip(&mut bytes_decompressed) {
        if slot_held.is_none() {
            let Some((block, decompressed)) = decoded.next() else {
                return Err(corrupt(&path, 0, "a projected column was not decoded"));
            };
            *bytes = decompressed;
            if let (Some(slot), Some(id)) = (slot, column_id(*column)) {
                block_cache::hold_decoded(slot, id, rows.start, block.clone());
            }
            *slot_held = Some(block);
        }
    }
    Ok(PointBlocks {
        columns: held.into_iter().flatten().collect(),
        blocks_decoded,
        bytes_decompressed,
    })
}

/// Reads and verifies the footer, returning the column directory offsets
/// and the sparse primary-key index.
pub(crate) fn read_footer_layout(
    path: &Path,
    meta: &SegmentMeta,
) -> Result<FooterLayout, StoreError> {
    let (footer, footer_offset, header) = read_verified_footer(path)?;
    parse_footer_body(path, &footer, footer_offset, meta, header[MAGIC.len()])
}

/// The checksum-verified bytes of the side-index postings a segment carries
/// for `column_id`, or `None` when it carries none (every segment before
/// format version 5, and columns no flush chose to index).
pub(crate) fn read_postings_section(
    directory: &Path,
    meta: &SegmentMeta,
    column_id: u32,
) -> Result<Option<Vec<u8>>, StoreError> {
    let path = directory.join(&meta.file_name);
    let layout = read_footer_layout(&path, meta)?;
    let Some(entry) = layout
        .postings
        .iter()
        .find(|entry| entry.column_id == column_id)
    else {
        return Ok(None);
    };
    let length = usize::try_from(entry.length)
        .map_err(|_| StoreError::FormatLimit("postings section exceeds usize".into()))?;
    let mut file = File::open(&path)
        .map_err(|error| StoreError::io(format!("open segment {}", path.display()), error))?;
    file.seek(SeekFrom::Start(entry.offset))
        .map_err(|error| StoreError::io("seek side-index postings", error))?;
    let mut bytes = vec![0_u8; length];
    file.read_exact(&mut bytes)
        .map_err(|error| StoreError::io("read side-index postings", error))?;
    if xxh3_64(&bytes) != entry.checksum {
        return Err(corrupt(
            &path,
            usize::try_from(entry.offset).unwrap_or(usize::MAX),
            "side-index postings checksum mismatch",
        ));
    }
    Ok(Some(bytes))
}

/// The contiguous run of blocks whose keys can fall in `start..=end`, from
/// the sparse index: block `b` begins at the index's key and ends before
/// the next block's first key (the last block ends at the segment's
/// maximum). When the segment holds one row per key that bound is strict;
/// a segment retaining several versions of a key may carry one across a
/// block boundary, so its blocks are bounded inclusively and the per-row
/// key filter resolves the edge. Returns `None` when no block can match.
fn blocks_touching_key_range(
    sparse: &[(u64, PrimaryKey)],
    max_key: &PrimaryKey,
    unique_keys: bool,
    start: &PrimaryKey,
    end: &PrimaryKey,
) -> Option<std::ops::RangeInclusive<usize>> {
    if sparse.is_empty() || start > end {
        return None;
    }
    // First block whose last key can reach `start`: its successor's first
    // key (or the segment maximum) is at least `start`.
    let mut first = 0;
    while first < sparse.len() {
        let (upper, inclusive) = sparse
            .get(first + 1)
            .map_or((max_key, true), |(_, key)| (key, !unique_keys));
        if upper > start || (inclusive && upper == start) {
            break;
        }
        first += 1;
    }
    if first == sparse.len() {
        return None;
    }
    // Last block whose first key is at most `end`.
    let last = sparse.partition_point(|(_, key)| key <= end);
    if last == 0 || last - 1 < first {
        return None;
    }
    Some(first..=last - 1)
}

/// Seeks to one column directory entry and reads its id, logical type and
/// block count, leaving the decoder at the column's first block.
fn read_column_directory_entry(
    path: &Path,
    decoder: &mut FileDecoder,
    offset: u64,
) -> Result<(u32, LogicalType, usize), StoreError> {
    let offset = usize::try_from(offset)
        .map_err(|_| corrupt(path, 0, "column offset does not fit usize"))?;
    decoder
        .seek_to(offset)
        .map_err(|reason| corrupt_here(path, decoder, reason))?;
    let id = decoder
        .u32()
        .map_err(|reason| corrupt_here(path, decoder, reason))?;
    let logical_type = LogicalType::decode(
        decoder
            .u8()
            .map_err(|reason| corrupt_here(path, decoder, reason))?,
    )
    .map_err(|reason| corrupt_here(path, decoder, reason))?;
    let block_count = decoder
        .u32()
        .map_err(|reason| corrupt_here(path, decoder, reason))? as usize;
    Ok((id, logical_type, block_count))
}

/// Identity of a segment file as it exists on disk under
/// one schema generation. Any on-disk change or schema evolution changes
/// the key, and what was kept under it is read again.
type VerifiedKey = (PathBuf, FileIdentity, u32, u64);

/// The file at `path` as it exists on disk now; `None` when it cannot be
/// read.
pub(crate) fn file_identity(path: &Path) -> Option<FileIdentity> {
    FileIdentity::of(&std::fs::metadata(path).ok()?).ok()
}

/// How a segment file was written: what a rewrite into the current format
/// has to know about it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct WrittenAs {
    /// The format version in its header.
    pub(crate) version: u8,
    /// Whether its blocks are zstd-compressed, the coldest tier a merge of
    /// a whole table writes; a rewrite keeps a cold segment cold.
    pub(crate) zstd: bool,
}

/// Blocks of the first column looked at for their compression: a segment's
/// blocks share one writer policy, and a framed text block says nothing of
/// it, so the first few that are not framed decide.
const COMPRESSION_PROBE_BLOCKS: usize = 4;

/// Each segment file read, by path: the identity it had and how it was
/// written.
type WrittenAsCache = std::sync::Mutex<HashMap<PathBuf, (FileIdentity, WrittenAs)>>;

fn written_as_cache() -> &'static WrittenAsCache {
    static CACHE: std::sync::OnceLock<WrittenAsCache> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

/// Drops what [`written_as`] remembers of a file that is being removed.
pub(crate) fn forget_written_as(path: &Path) {
    written_as_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(path);
}

/// Reads how the segment file at `path` was written from its header and
/// its first blocks' headers, without decoding or verifying any payload.
/// Remembered per file identity: a segment never changes once published.
///
/// # Errors
///
/// Returns an error when the file cannot be read or its header is not a
/// segment's.
pub(crate) fn written_as(path: &Path) -> Result<WrittenAs, StoreError> {
    let identity = file_identity(path);
    if let Some(identity) = identity
        && let Some((known, written)) = written_as_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(path)
        && *known == identity
    {
        return Ok(*written);
    }
    let mut decoder = FileDecoder::open(path)?;
    let magic = decoder
        .raw(MAGIC.len())
        .map_err(|reason| corrupt_here(path, &decoder, reason))?;
    if magic.as_slice() != MAGIC {
        return Err(corrupt(path, 0, "invalid segment magic"));
    }
    let version = read_format_version(path, &mut decoder)?;
    let mut zstd = false;
    // An empty segment is never written, so the first column holds a block;
    // a file cut short simply answers what its header says.
    if let Ok((_, _, block_count)) =
        read_column_directory_entry(path, &mut decoder, HEADER_LENGTH as u64)
    {
        for _ in 0..block_count.min(COMPRESSION_PROBE_BLOCKS) {
            let Ok(Some(tag)) = probe_block_compression(&mut decoder) else {
                break;
            };
            if tag == Compression::Framed as u8 {
                continue;
            }
            zstd = tag == Compression::Zstd as u8;
            break;
        }
    }
    let written = WrittenAs { version, zstd };
    if let Some(identity) = identity {
        written_as_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(path.to_path_buf(), (identity, written));
    }
    Ok(written)
}

/// Reads one block's compression tag and leaves the decoder at the next
/// block: the payload's row count and null bitmap come before the
/// encoding and the tag. `None` for a payload too short to hold them.
fn probe_block_compression(decoder: &mut FileDecoder) -> Result<Option<u8>, String> {
    let length = usize::try_from(decoder.u32()?).map_err(|_| "block length".to_owned())?;
    let start = decoder.position;
    let mut tag = None;
    if length >= 10 {
        let _rows = decoder.u32()?;
        let bitmap = usize::try_from(decoder.u32()?).map_err(|_| "bitmap length".to_owned())?;
        if bitmap.saturating_add(10) <= length {
            decoder.skip(bitmap)?;
            let _encoding = decoder.u8()?;
            tag = Some(decoder.u8()?);
        }
    }
    // The payload, then its checksum.
    decoder.seek_to(start.saturating_add(length).saturating_add(8))?;
    Ok(tag)
}

fn verified_key(path: &Path, meta: &SegmentMeta, schema: &TableSchema) -> Option<VerifiedKey> {
    Some((
        path.to_path_buf(),
        meta.file_identity(path)?,
        schema.version(),
        meta.schema_fingerprint,
    ))
}

/// Checks that a segment's file is the one the manifest describes: its
/// header and footer read and checksummed the first time, and after that
/// only its identity, unless that changed. Every read of a segment starts
/// here; block payloads still checksum individually at decode.
pub(crate) fn verify(
    directory: &Path,
    meta: &SegmentMeta,
    schema: &TableSchema,
) -> Result<(), StoreError> {
    verify_in(directory, meta, schema, None)
}

/// How long opens pass over a file verified in an unbroken lineage before
/// one looks at it again.
const LOOK_AGAIN_AFTER: std::time::Duration = std::time::Duration::from_secs(60);
/// The most files one open looks at again for that reason.
const LOOKED_AT_AGAIN: usize = 512;
/// Files from which an open spreads looking at them over threads.
const VERIFIED_BY_ONE_THREAD: usize = 512;
/// The most threads one open looks at files with.
const VERIFY_THREADS: usize = 8;

/// Verifies the segments of a table being opened, looking only at the files
/// that can have changed since they were verified.
///
/// `lineage` is the table's, taken before its manifest was. While it
/// stands, this process has held the table's writer lock throughout and
/// only its writers have changed the files, which they never do to a
/// published segment: one verified under the same lineage is passed over
/// without asking the file system. A directory replaced or let go of starts
/// another lineage, and every one of its files is looked at.
///
/// A file replaced or removed from outside while the lock was held is still
/// found: by any read of it, since each starts with [`verify`], and by the
/// opens, each of which looks again at the files left alone for longest,
/// once that is [`LOOK_AGAIN_AFTER`].
pub(crate) fn verify_all(
    directory: &Path,
    segments: &[SegmentMeta],
    schema: &TableSchema,
    lineage: Option<u64>,
) -> Result<(), StoreError> {
    let now = std::time::Instant::now();
    let mut unproven = Vec::new();
    let mut due = Vec::new();
    for meta in segments {
        match meta.verified() {
            Some(known)
                if lineage.is_some()
                    && known.lineage == lineage
                    && known.schema_version <= schema.version() =>
            {
                if now.duration_since(known.looked) >= LOOK_AGAIN_AFTER {
                    due.push((known.looked, meta));
                }
            }
            _ => unproven.push(meta),
        }
    }
    // The ones left alone for longest: taken in the table's order, the
    // first files of a large table came due again before its last ones had
    // had their turn, and those were never looked at.
    if due.len() > LOOKED_AT_AGAIN {
        due.select_nth_unstable_by_key(LOOKED_AT_AGAIN, |(looked, _)| *looked);
        due.truncate(LOOKED_AT_AGAIN);
    }
    unproven.extend(due.into_iter().map(|(_, meta)| meta));
    let check = |metas: &[&SegmentMeta]| {
        metas
            .iter()
            .try_for_each(|meta| verify_in(directory, meta, schema, lineage))
    };
    let threads = std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .min(VERIFY_THREADS);
    if unproven.len() <= VERIFIED_BY_ONE_THREAD || threads == 1 {
        return check(&unproven);
    }
    std::thread::scope(|scope| {
        let workers = unproven
            .chunks(unproven.len().div_ceil(threads))
            .map(|metas| scope.spawn(|| check(metas)))
            .collect::<Vec<_>>();
        workers.into_iter().try_for_each(|worker| {
            worker
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        })
    })
}

/// Makes every verification of `segments` as old as an open looks again at.
#[cfg(test)]
pub(crate) fn age_verifications(segments: &[SegmentMeta]) {
    for meta in segments {
        if let Some(known) = meta.verified()
            && let Some(looked) = known.looked.checked_sub(LOOK_AGAIN_AFTER)
        {
            meta.set_verified(Some(Verified { looked, ..known }));
        }
    }
}

/// How long ago an open looked at the one of `segments` left alone longest.
#[cfg(test)]
pub(crate) fn longest_left_alone(segments: &[SegmentMeta]) -> Option<std::time::Duration> {
    segments
        .iter()
        .map(|meta| meta.verified().map(|known| known.looked.elapsed()))
        .collect::<Option<Vec<_>>>()?
        .into_iter()
        .max()
}

/// Files looked at by the threads of this process, by table directory.
#[cfg(test)]
pub(crate) static LOOKED_AT: std::sync::Mutex<BTreeMap<PathBuf, usize>> =
    std::sync::Mutex::new(BTreeMap::new());

fn verify_in(
    directory: &Path,
    meta: &SegmentMeta,
    schema: &TableSchema,
    lineage: Option<u64>,
) -> Result<(), StoreError> {
    #[cfg(test)]
    {
        *LOOKED_AT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(directory.to_path_buf())
            .or_default() += 1;
    }
    let path = directory.join(&meta.file_name);
    let looked = std::time::Instant::now();
    let identity = meta.file_identity(&path);
    if let Some(known) = meta.verified()
        && identity == Some(known.identity)
        && known.schema_version <= schema.version()
    {
        // A read knows no lineage and leaves the one an open recorded.
        if lineage.is_some() {
            meta.set_verified(Some(Verified {
                lineage,
                looked,
                ..known
            }));
        }
        return Ok(());
    }
    // What was known is of another file. Forgotten before this one is read,
    // so one that is refused stays unproven: every open looks at it, not
    // only the one that found it.
    meta.set_verified(None);
    let checked = check_footer(&path, meta)?;
    if checked.schema_version > schema.version() {
        return Err(StoreError::SchemaMismatch {
            expected_version: schema.version(),
            actual_version: checked.schema_version,
        });
    }
    if let Some(identity) = identity {
        meta.set_verified(Some(Verified {
            identity,
            schema_version: schema.version(),
            lineage,
            looked,
        }));
    }
    Ok(())
}

/// What a segment's file says of itself, held to its manifest entry.
struct CheckedFooter {
    layout: FooterLayout,
    footer_offset: usize,
    /// The schema version the segment was written under.
    schema_version: u32,
}

/// Reads the header, the footer and the column descriptors of the segment
/// at `path` and checks them against their checksums and `meta`. The blocks
/// are left to the reads that decode them, and to [`check_every_byte`].
fn check_footer(path: &Path, meta: &SegmentMeta) -> Result<CheckedFooter, StoreError> {
    let (footer, footer_offset, header) = read_verified_footer(path)?;
    if &header[..MAGIC.len()] != MAGIC {
        return Err(corrupt(path, 0, "invalid segment header"));
    }
    if !format_version_supported(header[MAGIC.len()]) {
        return Err(unsupported_format(path, header[MAGIC.len()]));
    }
    let layout = parse_footer_body(path, &footer, footer_offset, meta, header[MAGIC.len()])?;
    if let Some(expected) = layout.descriptor_digest {
        verify_descriptors(path, &layout.column_offsets, expected)?;
    }
    let schema_version = u32::from_le_bytes(
        header[6..10]
            .try_into()
            .map_err(|_| corrupt(path, 6, "invalid schema version"))?,
    );
    let fingerprint = u64::from_le_bytes(
        header[10..18]
            .try_into()
            .map_err(|_| corrupt(path, 10, "invalid schema fingerprint"))?,
    );
    if meta.schema_fingerprint != fingerprint {
        return Err(StoreError::SchemaFingerprintMismatch {
            expected: meta.schema_fingerprint,
            actual: fingerprint,
        });
    }
    Ok(CheckedFooter {
        layout,
        footer_offset,
        schema_version,
    })
}

/// Reads the whole segment at `path` and checks every part of it against
/// the checksum it carries, whatever is remembered of the file: the footer
/// and the header as [`check_footer`] does, then each block of each column
/// and each postings section, which together leave no byte between the
/// header and the footer unread. Nothing is decoded.
pub(crate) fn check_every_byte(path: &Path, meta: &SegmentMeta) -> Result<(), StoreError> {
    let CheckedFooter {
        layout,
        footer_offset,
        ..
    } = check_footer(path, meta)?;
    let section_start = |offset: u64| {
        usize::try_from(offset).map_err(|_| corrupt(path, 0, "section offset does not fit usize"))
    };
    let after_columns = layout
        .postings
        .first()
        .map_or(Ok(footer_offset), |entry| section_start(entry.offset))?;
    let mut decoder = FileDecoder::open(path)?;
    // A length no checksum covers sizes what is read for it.
    let checked = |decoder: &mut FileDecoder, length: usize, expected: Option<u64>| {
        let start = decoder.position;
        let room = footer_offset.saturating_sub(start);
        if length > room {
            return Err(corrupt(path, start, "a section reaches into the footer"));
        }
        let bytes = decoder
            .raw(length)
            .map_err(|reason| corrupt_here(path, decoder, reason))?;
        let expected = match expected {
            Some(expected) => expected,
            None => decoder
                .u64()
                .map_err(|reason| corrupt_here(path, decoder, reason))?,
        };
        if xxh3_64(&bytes) != expected {
            return Err(corrupt(path, start, "checksum mismatch"));
        }
        Ok(())
    };
    for (index, offset) in layout.column_offsets.iter().enumerate() {
        let (_, _, blocks) = read_column_directory_entry(path, &mut decoder, *offset)?;
        for _ in 0..blocks {
            let length = decoder
                .u32()
                .map_err(|reason| corrupt_here(path, &decoder, reason))?;
            checked(&mut decoder, length as usize, None)?;
        }
        let end = layout
            .column_offsets
            .get(index + 1)
            .map_or(Ok(after_columns), |next| section_start(*next))?;
        if decoder.position != end {
            return Err(corrupt_here(path, &decoder, "a column ends out of place"));
        }
    }
    for entry in &layout.postings {
        if decoder.position != section_start(entry.offset)? {
            return Err(corrupt_here(path, &decoder, "postings start out of place"));
        }
        checked(
            &mut decoder,
            section_start(entry.length)?,
            Some(entry.checksum),
        )?;
    }
    if decoder.position != footer_offset {
        return Err(corrupt_here(
            path,
            &decoder,
            "the footer starts out of place",
        ));
    }
    Ok(())
}

/// Recomputes a version 4 segment's header and column-descriptor digest from
/// the file and holds it to the footer's.
fn verify_descriptors(
    path: &Path,
    column_offsets: &[u64],
    expected: u64,
) -> Result<(), StoreError> {
    let mut file = File::open(path)
        .map_err(|error| StoreError::io(format!("open segment {}", path.display()), error))?;
    let mut header = [0_u8; HEADER_LENGTH];
    file.read_exact(&mut header)
        .map_err(|_| corrupt(path, 0, "segment is shorter than its header"))?;
    let mut descriptors = vec![0_u8; column_offsets.len() * COLUMN_DESCRIPTOR_LENGTH];
    for (index, offset) in column_offsets.iter().enumerate() {
        let start = index * COLUMN_DESCRIPTOR_LENGTH;
        file.seek(SeekFrom::Start(*offset))
            .and_then(|_| {
                file.read_exact(&mut descriptors[start..start + COLUMN_DESCRIPTOR_LENGTH])
            })
            .map_err(|_| {
                corrupt(
                    path,
                    usize::try_from(*offset).unwrap_or(usize::MAX),
                    "column descriptor is outside the segment",
                )
            })?;
    }
    if descriptor_digest(&header[MAGIC.len()..], &descriptors) != expected {
        return Err(corrupt(
            path,
            0,
            "segment header or column descriptors do not match the footer digest",
        ));
    }
    Ok(())
}

pub(crate) fn might_contain_key(
    _directory: &Path,
    meta: &SegmentMeta,
    _schema: &TableSchema,
    key: &PrimaryKey,
) -> Result<bool, StoreError> {
    if key < &meta.min_key || key > &meta.max_key {
        return Ok(false);
    }
    let mut encoder = Encoder::new();
    encode_key(&mut encoder, key)?;
    Ok(bloom_might_contain(&meta.bloom, xxh3_64(&encoder.finish())))
}

pub(crate) fn overlaps_key_range(meta: &SegmentMeta, start: &PrimaryKey, end: &PrimaryKey) -> bool {
    meta.min_key <= *end && meta.max_key >= *start
}

pub(crate) struct ProjectedSegmentRow {
    pub(crate) key: PrimaryKey,
    pub(crate) version: u64,
    pub(crate) deleted: bool,
    pub(crate) physical_index: usize,
}

#[derive(Default)]
pub(crate) struct SegmentReadStats {
    pub(crate) read: usize,
    pub(crate) decoded: usize,
    pub(crate) pruned: usize,
}

pub(crate) struct ProjectedSegmentScan {
    pub(crate) rows: Vec<ProjectedSegmentRow>,
    pub(crate) stats: SegmentReadStats,
    pub(crate) reserved_bytes: usize,
}

pub(crate) struct ProjectedValueFetch {
    pub(crate) columns: Vec<Vec<Value>>,
    pub(crate) blocks_decoded: usize,
    pub(crate) reserved_bytes: usize,
}

/// Whether the segment can be read under `schema`, from its header and its
/// column directory alone: what a full read would refuse because of the
/// schema, it refuses here - a newer or different schema, a column whose
/// stored type the new one cannot read, a required column the segment
/// lacks - without decoding a row. Corruption inside a block is left to the
/// reads that decode it.
pub(crate) fn check_readable_under(
    directory: &Path,
    meta: &SegmentMeta,
    schema: &TableSchema,
) -> Result<(), StoreError> {
    let path = directory.join(&meta.file_name);
    verify(directory, meta, schema)?;
    let layout = read_footer_layout(&path, meta)?;
    let mut decoder = FileDecoder::open(&path)?;
    let mut present = std::collections::HashSet::new();
    for offset in &layout.column_offsets {
        let (id, logical_type, _) = read_column_directory_entry(&path, &mut decoder, *offset)?;
        match id {
            KEY_COLUMN_ID if logical_type == LogicalType::PrimaryKey => {}
            VERSION_COLUMN_ID if logical_type == LogicalType::UInt64 => {}
            TOMBSTONE_COLUMN_ID if logical_type == LogicalType::Boolean => {}
            KEY_COLUMN_ID | VERSION_COLUMN_ID | TOMBSTONE_COLUMN_ID => {
                return Err(corrupt_here(
                    &path,
                    &decoder,
                    "system column has the wrong logical type",
                ));
            }
            _ => {
                if !present.insert(id) {
                    return Err(corrupt_here(
                        &path,
                        &decoder,
                        format!("duplicate user column id {id}"),
                    ));
                }
                if let Some(column) = schema.columns().iter().find(|column| column.id() == id)
                    && !wire_type_compatible(column.data_type(), logical_type)
                {
                    return Err(StoreError::IncompatibleSchema(format!(
                        "column {} ({id}) changed physical type",
                        column.name()
                    )));
                }
            }
        }
    }
    if let Some(column) = schema
        .columns()
        .iter()
        .find(|column| !present.contains(&column.id()) && !column.readable_when_absent())
    {
        return Err(StoreError::IncompatibleSchema(format!(
            "required column {} ({}) is absent from segment {}",
            column.name(),
            column.id(),
            meta.file_name
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
pub(crate) fn read_row_headers_range(
    directory: &Path,
    meta: &SegmentMeta,
    schema: &TableSchema,
    start: &PrimaryKey,
    end: &PrimaryKey,
    memory: &ScanMemoryBudget<'_>,
) -> Result<ProjectedSegmentScan, StoreError> {
    let path = directory.join(&meta.file_name);
    verify(directory, meta, schema)?;
    let layout = read_footer_layout(&path, meta)?;
    let mut decoder = FileDecoder::open(&path)?;
    let magic = decoder
        .raw(MAGIC.len())
        .map_err(|reason| corrupt_here(&path, &decoder, reason))?;
    if magic.as_slice() != MAGIC {
        return Err(corrupt(&path, 0, "invalid segment magic"));
    }
    read_format_version(&path, &mut decoder)?;
    let segment_schema_version = decoder
        .u32()
        .map_err(|reason| corrupt_here(&path, &decoder, reason))?;
    if segment_schema_version > schema.version() {
        return Err(StoreError::SchemaMismatch {
            expected_version: schema.version(),
            actual_version: segment_schema_version,
        });
    }
    let fingerprint = decoder
        .u64()
        .map_err(|reason| corrupt_here(&path, &decoder, reason))?;
    if fingerprint != meta.schema_fingerprint {
        return Err(StoreError::SchemaFingerprintMismatch {
            expected: meta.schema_fingerprint,
            actual: fingerprint,
        });
    }
    let row_count = usize::try_from(
        decoder
            .u64()
            .map_err(|reason| corrupt_here(&path, &decoder, reason))?,
    )
    .map_err(|_| corrupt_here(&path, &decoder, "segment row count exceeds usize"))?;
    check_header_row_count(&path, &decoder, row_count, meta)?;
    let column_count = decoder
        .u32()
        .map_err(|reason| corrupt_here(&path, &decoder, reason))? as usize;
    let block_rows = decoder
        .u32()
        .map_err(|reason| corrupt_here(&path, &decoder, reason))? as usize;
    if block_rows == 0 {
        return Err(corrupt_here(
            &path,
            &decoder,
            "segment block row target is zero",
        ));
    }
    if layout.column_offsets.len() != column_count {
        return Err(corrupt_here(
            &path,
            &decoder,
            "footer column count differs from the header",
        ));
    }
    let block_count = row_count.div_ceil(block_rows);
    if layout.sparse.len() != block_count {
        return Err(corrupt_here(
            &path,
            &decoder,
            "sparse index entry count differs from the block count",
        ));
    }

    // The column directory, by footer offset: the three system columns are
    // what this pass decodes; user columns are only checked for type
    // compatibility, never read.
    let mut key_column = None;
    let mut version_column = None;
    let mut tombstone_column = None;
    for offset in &layout.column_offsets {
        let (id, logical_type, blocks) = read_column_directory_entry(&path, &mut decoder, *offset)?;
        if blocks != block_count {
            return Err(corrupt_here(
                &path,
                &decoder,
                "column block count differs from the segment row count",
            ));
        }
        let slot = match id {
            KEY_COLUMN_ID if logical_type == LogicalType::PrimaryKey => &mut key_column,
            VERSION_COLUMN_ID if logical_type == LogicalType::UInt64 => &mut version_column,
            TOMBSTONE_COLUMN_ID if logical_type == LogicalType::Boolean => &mut tombstone_column,
            KEY_COLUMN_ID | VERSION_COLUMN_ID | TOMBSTONE_COLUMN_ID => {
                return Err(corrupt_here(
                    &path,
                    &decoder,
                    "system column has the wrong logical type",
                ));
            }
            _ => {
                if let Some(column) = schema.columns().iter().find(|column| column.id() == id)
                    && !wire_type_compatible(column.data_type(), logical_type)
                {
                    return Err(StoreError::IncompatibleSchema(format!(
                        "column {} ({id}) changed physical type",
                        column.name()
                    )));
                }
                continue;
            }
        };
        if slot
            .replace((decoder.decode_position(), logical_type))
            .is_some()
        {
            return Err(corrupt_here(&path, &decoder, "duplicate system column"));
        }
    }
    let (key_offset, key_type) =
        key_column.ok_or_else(|| corrupt_here(&path, &decoder, "missing primary-key column"))?;
    let (version_offset, version_type) =
        version_column.ok_or_else(|| corrupt_here(&path, &decoder, "missing version column"))?;
    let (tombstone_offset, tombstone_type) = tombstone_column
        .ok_or_else(|| corrupt_here(&path, &decoder, "missing tombstone column"))?;

    let mut stats = SegmentReadStats::default();
    let Some(selected) =
        blocks_touching_key_range(&layout.sparse, &meta.max_key, meta.unique_keys, start, end)
    else {
        stats.pruned = block_count;
        return Ok(ProjectedSegmentScan {
            rows: Vec::new(),
            stats,
            reserved_bytes: 0,
        });
    };
    let selected_blocks = selected.end() - selected.start() + 1;
    stats.read = selected_blocks;
    stats.pruned = block_count - selected_blocks;
    // The rows this pass can hold: those of the selected blocks, not the
    // segment's. The last block may be shorter than the target; the bound
    // is an upper one.
    let selected_rows_upper = selected_blocks.saturating_mul(block_rows).min(row_count);
    let header_reserved = selected_rows_upper
        .saturating_mul(
            std::mem::size_of::<usize>().saturating_add(std::mem::size_of::<ProjectedSegmentRow>()),
        )
        .saturating_add(
            selected_rows_upper
                .saturating_mul(3)
                .saturating_mul(std::mem::size_of::<Cell>())
                .saturating_mul(2),
        );
    memory.reserve(header_reserved)?;
    let mut reserved_bytes = header_reserved;

    // Walks one system column: passes over the blocks before the selected
    // run, decodes the run, and stops; the blocks after it are never
    // touched. Returns the decoded cells and the run's block row counts.
    let mut read_system_column = |offset: usize,
                                  logical_type: LogicalType,
                                  expected_rows: Option<&[usize]>|
     -> Result<(Vec<Cell>, Vec<usize>, usize, usize), StoreError> {
        decoder
            .seek_to(offset)
            .map_err(|reason| corrupt_here(&path, &decoder, reason))?;
        let mut first_row = 0_usize;
        for _ in 0..*selected.start() {
            first_row = first_row.saturating_add(skip_file_block(&path, &mut decoder)?.row_count);
        }
        let mut cells = Vec::new();
        let mut row_counts = Vec::with_capacity(selected_blocks);
        let mut reserved = 0_usize;
        for (index, _) in selected.clone().enumerate() {
            let block =
                read_file_block_if_bounded(&path, &mut decoder, logical_type, memory, |_, _| {
                    Ok(true)
                })?;
            if let Some(expected) = expected_rows
                && expected.get(index) != Some(&block.row_count)
            {
                return Err(corrupt_here(
                    &path,
                    &decoder,
                    "column block row count mismatch",
                ));
            }
            reserved = reserved.saturating_add(block.reserved_bytes);
            row_counts.push(block.row_count);
            if let Some(block_cells) = block.cells {
                cells.extend(block_cells);
            }
        }
        Ok((cells, row_counts, first_row, reserved))
    };
    let (keys, key_row_counts, first_row, key_reserved) =
        read_system_column(key_offset, key_type, None)?;
    reserved_bytes = reserved_bytes.saturating_add(key_reserved);
    let sparse_first_row = usize::try_from(layout.sparse[*selected.start()].0)
        .map_err(|_| corrupt(&path, 0, "sparse index ordinal exceeds usize"))?;
    if first_row != sparse_first_row {
        return Err(corrupt(
            &path,
            0,
            "sparse index ordinal differs from the block row counts",
        ));
    }
    let (versions, _, _, version_reserved) =
        read_system_column(version_offset, version_type, Some(&key_row_counts))?;
    let (tombstones, _, _, tombstone_reserved) =
        read_system_column(tombstone_offset, tombstone_type, Some(&key_row_counts))?;
    reserved_bytes = reserved_bytes
        .saturating_add(version_reserved)
        .saturating_add(tombstone_reserved);
    stats.decoded = selected_blocks * 3;

    let cloned_key_bytes = keys
        .iter()
        .filter_map(|cell| match cell {
            Cell::Key(key) if key >= start && key <= end => Some(
                key.parts()
                    .len()
                    .saturating_mul(std::mem::size_of::<pintail_types::KeyPart>())
                    .saturating_add(key.heap_bytes()),
            ),
            _ => None,
        })
        .fold(0_usize, usize::saturating_add);
    memory.reserve(cloned_key_bytes)?;
    reserved_bytes = reserved_bytes.saturating_add(cloned_key_bytes);
    let mut rows = Vec::with_capacity(keys.len());
    for (row_index, key) in keys.iter().enumerate() {
        let Cell::Key(key) = key else {
            return Err(corrupt(&path, 0, "invalid primary-key cell"));
        };
        if key < start || key > end {
            continue;
        }
        let Cell::UInt64(version) = versions[row_index] else {
            return Err(corrupt(&path, 0, "invalid version cell"));
        };
        let Cell::Boolean(deleted) = tombstones[row_index] else {
            return Err(corrupt(&path, 0, "invalid tombstone cell"));
        };
        rows.push(ProjectedSegmentRow {
            key: key.clone(),
            version,
            deleted,
            physical_index: first_row + row_index,
        });
    }
    Ok(ProjectedSegmentScan {
        rows,
        stats,
        reserved_bytes,
    })
}

#[allow(clippy::too_many_lines)]
pub(crate) fn read_projected_rows(
    directory: &Path,
    meta: &SegmentMeta,
    schema: &TableSchema,
    projection: &[usize],
    row_indices: &[usize],
    memory: &ScanMemoryBudget<'_>,
) -> Result<ProjectedValueFetch, StoreError> {
    if row_indices.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(StoreError::FormatLimit(
            "late-materialization row indices must be strictly increasing".into(),
        ));
    }
    let path = directory.join(&meta.file_name);
    verify(directory, meta, schema)?;
    let mut decoder = FileDecoder::open(&path)?;
    let header = read_segment_columns_header(&path, &mut decoder, meta, schema)?;
    let row_count = header.row_count;
    let block_rows = header.block_rows;
    let column_count = header.column_count;
    if row_indices.iter().any(|index| *index >= row_count) {
        return Err(StoreError::FormatLimit(
            "late-materialization row index exceeds segment row count".into(),
        ));
    }

    let column_matrix_reserved = projection
        .len()
        .saturating_mul(
            std::mem::size_of::<Vec<Value>>().saturating_add(
                row_indices
                    .len()
                    .saturating_mul(std::mem::size_of::<Value>()),
            ),
        )
        .saturating_add(projection.len().saturating_mul(std::mem::size_of::<bool>()));
    memory.reserve(column_matrix_reserved)?;
    let mut reserved_bytes = column_matrix_reserved;
    let mut columns = vec![vec![Value::Null; row_indices.len()]; projection.len()];
    let mut found = vec![false; projection.len()];
    let mut blocks_decoded = 0;
    for _ in 0..column_count {
        let id = decoder
            .u32()
            .map_err(|reason| corrupt_here(&path, &decoder, reason))?;
        let logical_type = LogicalType::decode(
            decoder
                .u8()
                .map_err(|reason| corrupt_here(&path, &decoder, reason))?,
        )
        .map_err(|reason| corrupt_here(&path, &decoder, reason))?;
        let block_count = decoder
            .u32()
            .map_err(|reason| corrupt_here(&path, &decoder, reason))?
            as usize;
        let schema_index = schema.columns().iter().position(|column| column.id() == id);
        if let Some(schema_index) = schema_index
            && !wire_type_compatible(schema.columns()[schema_index].data_type(), logical_type)
        {
            return Err(StoreError::IncompatibleSchema(format!(
                "column {} ({id}) changed physical type",
                schema.columns()[schema_index].name()
            )));
        }
        let projected_position = schema_index
            .and_then(|schema_index| projection.iter().position(|value| *value == schema_index));
        if let Some(position) = projected_position
            && std::mem::replace(&mut found[position], true)
        {
            return Err(corrupt_here(&path, &decoder, "duplicate user column"));
        }

        let mut block_start = 0_usize;
        for _ in 0..block_count {
            let block_limit = block_start.saturating_add(block_rows);
            let selected = projected_position.is_some()
                && row_indices
                    .iter()
                    .any(|index| *index >= block_start && *index < block_limit);
            let block = if selected {
                read_file_block_if_bounded(&path, &mut decoder, logical_type, memory, |_, _| {
                    Ok(true)
                })?
            } else {
                skip_file_block(&path, &mut decoder)?
            };
            reserved_bytes = reserved_bytes.saturating_add(block.reserved_bytes);
            let block_end = block_start
                .checked_add(block.row_count)
                .ok_or_else(|| corrupt_here(&path, &decoder, "column row count overflow"))?;
            if let (Some(position), Some(mut cells)) = (projected_position, block.cells) {
                blocks_decoded += 1;
                if logical_type == LogicalType::Int64
                    && let Some(units) = schema_index.and_then(|index| {
                        NativeUnits::for_data_type(schema.columns()[index].data_type())
                    })
                {
                    format_native_cells(&path, units, &mut cells)?;
                }
                let cloned_value_bytes = row_indices
                    .iter()
                    .copied()
                    .filter(|row_index| *row_index >= block_start && *row_index < block_end)
                    .map(|row_index| cells[row_index - block_start].heap_bytes())
                    .fold(0_usize, usize::saturating_add);
                memory.reserve(cloned_value_bytes)?;
                reserved_bytes = reserved_bytes.saturating_add(cloned_value_bytes);
                for (result_index, row_index) in row_indices.iter().copied().enumerate() {
                    if row_index < block_start || row_index >= block_end {
                        continue;
                    }
                    columns[position][result_index] = cells[row_index - block_start].to_value();
                }
            }
            block_start = block_end;
        }
        if block_start != row_count {
            return Err(corrupt_here(
                &path,
                &decoder,
                "column row count differs from segment header",
            ));
        }
    }

    for (position, schema_index) in projection.iter().copied().enumerate() {
        if found[position] {
            continue;
        }
        let column = &schema.columns()[schema_index];
        if !column.readable_when_absent() {
            return Err(StoreError::IncompatibleSchema(format!(
                "required projected column {} ({}) is absent",
                column.name(),
                column.id()
            )));
        }
        if let Some(fill) = column.absent_fill() {
            let fill_bytes = absent_cell(column)
                .heap_bytes()
                .saturating_mul(row_indices.len());
            memory.reserve(fill_bytes)?;
            reserved_bytes = reserved_bytes.saturating_add(fill_bytes);
            columns[position].fill(fill.clone());
        }
    }
    Ok(ProjectedValueFetch {
        columns,
        blocks_decoded,
        reserved_bytes,
    })
}

/// The fixed segment header preceding the column directory.
struct SegmentColumnsHeader {
    row_count: usize,
    column_count: u32,
    block_rows: usize,
}

/// The row count of one block of `meta`, from the segment's header: the
/// unit a projected read decodes at once, so the unit a memory-bounded
/// slice of the segment should be cut on.
pub(crate) fn block_rows(
    directory: &Path,
    meta: &SegmentMeta,
    schema: &TableSchema,
) -> Result<usize, StoreError> {
    verify(directory, meta, schema)?;
    let path = directory.join(&meta.file_name);
    let mut decoder = FileDecoder::open(&path)?;
    Ok(read_segment_columns_header(&path, &mut decoder, meta, schema)?.block_rows)
}

fn read_segment_columns_header(
    path: &Path,
    decoder: &mut FileDecoder,
    meta: &SegmentMeta,
    schema: &TableSchema,
) -> Result<SegmentColumnsHeader, StoreError> {
    if decoder
        .raw(MAGIC.len())
        .map_err(|reason| corrupt(path, 0, reason))?
        != MAGIC
    {
        return Err(corrupt(path, 0, "invalid segment magic"));
    }
    read_format_version(path, decoder)?;
    let segment_schema_version = decoder
        .u32()
        .map_err(|reason| corrupt_here(path, decoder, reason))?;
    if segment_schema_version > schema.version() {
        return Err(StoreError::SchemaMismatch {
            expected_version: schema.version(),
            actual_version: segment_schema_version,
        });
    }
    let fingerprint = decoder
        .u64()
        .map_err(|reason| corrupt_here(path, decoder, reason))?;
    if fingerprint != meta.schema_fingerprint {
        return Err(StoreError::SchemaFingerprintMismatch {
            expected: meta.schema_fingerprint,
            actual: fingerprint,
        });
    }
    let row_count = usize::try_from(
        decoder
            .u64()
            .map_err(|reason| corrupt_here(path, decoder, reason))?,
    )
    .map_err(|_| corrupt_here(path, decoder, "segment row count exceeds usize"))?;
    check_header_row_count(path, decoder, row_count, meta)?;
    let column_count = decoder
        .u32()
        .map_err(|reason| corrupt_here(path, decoder, reason))?;
    let block_rows = decoder
        .u32()
        .map_err(|reason| corrupt_here(path, decoder, reason))? as usize;
    if block_rows == 0 {
        return Err(corrupt_here(
            path,
            decoder,
            "segment block row target is zero",
        ));
    }
    Ok(SegmentColumnsHeader {
        row_count,
        column_count,
        block_rows,
    })
}

/// A bounded, disposable directory over immutable block headers. Payloads
/// remain on disk and are checksum-verified whenever they are decoded.
struct ProjectedBlock {
    offset: usize,
    /// Stored bytes from `offset`: the length prefix, the payload and its
    /// checksum.
    length: usize,
    start: usize,
    end: usize,
}

struct ProjectedColumnLayout {
    id: u32,
    logical_type: LogicalType,
    blocks: Vec<ProjectedBlock>,
}

#[derive(Default)]
struct ProjectedLayoutCache {
    entries: HashMap<VerifiedKey, HeldLayout>,
    bytes: usize,
}

/// A segment's block directory with what its header said, so a read that
/// finds it held opens the file and goes straight to the blocks.
#[derive(Clone)]
struct HeldLayout {
    columns: std::sync::Arc<Vec<ProjectedColumnLayout>>,
    row_count: usize,
    format_version: u8,
}

/// The directory held for the segment `key` names, when one is.
fn held_layout(key: &VerifiedKey) -> Option<HeldLayout> {
    projected_layout_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entries
        .get(key)
        .cloned()
}

fn projected_layout_cache() -> &'static std::sync::Mutex<ProjectedLayoutCache> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<ProjectedLayoutCache>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(ProjectedLayoutCache::default()))
}

fn projected_layout(
    path: &Path,
    meta: &SegmentMeta,
    schema: &TableSchema,
    decoder: &mut FileDecoder,
    header: &SegmentColumnsHeader,
) -> Result<std::sync::Arc<Vec<ProjectedColumnLayout>>, StoreError> {
    const CACHE_BYTES: usize = 16 * 1024 * 1024;
    let key = verified_key(path, meta, schema);
    if let Some(key) = &key
        && let Some(held) = held_layout(key)
    {
        return Ok(held.columns);
    }
    // No I/O while holding the cache lock. Concurrent first readers may
    // construct the same directory; publishing either copy is harmless.
    let mut columns = Vec::new();
    let mut bytes = 0_usize;
    for _ in 0..header.column_count {
        let (id, logical_type, block_count) =
            read_column_directory_entry(path, decoder, decoder.position as u64)?;
        let mut blocks = Vec::new();
        let mut start = 0_usize;
        for _ in 0..block_count {
            let offset = decoder.position;
            let block = skip_file_block(path, decoder)?;
            let end = start
                .checked_add(block.row_count)
                .ok_or_else(|| corrupt_here(path, decoder, "column row count overflow"))?;
            if end > header.row_count {
                return Err(corrupt_here(
                    path,
                    decoder,
                    "column exceeds segment row count",
                ));
            }
            blocks.push(ProjectedBlock {
                offset,
                length: decoder.position - offset,
                start,
                end,
            });
            start = end;
        }
        if start != header.row_count {
            return Err(corrupt_here(
                path,
                decoder,
                "column row count differs from segment header",
            ));
        }
        bytes = bytes.saturating_add(blocks.capacity() * size_of::<ProjectedBlock>());
        columns.push(ProjectedColumnLayout {
            id,
            logical_type,
            blocks,
        });
    }
    bytes = bytes.saturating_add(columns.capacity() * size_of::<ProjectedColumnLayout>());
    let layout = std::sync::Arc::new(columns);
    if let Some(key) = key {
        bytes = bytes.saturating_add(size_of::<VerifiedKey>() + key.0.as_os_str().len());
        if bytes <= CACHE_BYTES {
            let mut cache = projected_layout_cache()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !cache.entries.contains_key(&key) {
                if cache.bytes.saturating_add(bytes) > CACHE_BYTES || cache.entries.len() >= 8192 {
                    cache.entries.clear();
                    cache.bytes = 0;
                }
                cache.bytes += bytes;
                cache.entries.insert(
                    key,
                    HeldLayout {
                        columns: layout.clone(),
                        row_count: header.row_count,
                        format_version: decoder
                            .format_version()
                            .map_err(|reason| corrupt_here(path, decoder, reason))?,
                    },
                );
            }
        }
    }
    Ok(layout)
}

/// One block's stored value range for a column, in a bound domain's
/// integer units, as the block's own minimum and maximum record it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct BlockExtremes {
    /// First segment row of the block.
    pub(crate) start: usize,
    /// One past the block's last segment row.
    pub(crate) end: usize,
    /// Least and greatest non-NULL value; `None` when every row is NULL.
    pub(crate) range: Option<(i128, i128)>,
}

type ExtremesKey = (VerifiedKey, u32, BoundDomain);

/// One cached answer. The slot is filled under its own lock, so the scan
/// threads that reach a segment's slices together read its blocks once
/// rather than once each.
type ExtremesSlot =
    std::sync::Arc<std::sync::Mutex<Option<Option<std::sync::Arc<Vec<BlockExtremes>>>>>>;

#[derive(Default)]
struct BlockExtremesCache {
    entries: HashMap<ExtremesKey, ExtremesSlot>,
    bytes: usize,
}

fn block_extremes_cache() -> &'static std::sync::Mutex<BlockExtremesCache> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<BlockExtremesCache>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(BlockExtremesCache::default()))
}

/// The per-block value ranges of one column of a segment, read from the
/// minimum and maximum every block stores beside its payload, so a scan can
/// skip blocks whose values cannot satisfy a range predicate.
///
/// `None` when the segment cannot answer in `domain`: the column is absent
/// from it (added after the segment was written), or it is stored in a
/// carrier other than the one `domain` compares (text, a different unit
/// family). Each block's checksum is verified before its extremes are
/// trusted; the payload is never decompressed. Answers are cached per
/// segment identity and schema generation, as the block directory is.
pub(crate) fn block_extremes(
    directory: &Path,
    meta: &SegmentMeta,
    schema: &TableSchema,
    column_id: u32,
    domain: BoundDomain,
) -> Result<Option<std::sync::Arc<Vec<BlockExtremes>>>, StoreError> {
    const CACHE_BYTES: usize = 16 * 1024 * 1024;
    let path = directory.join(&meta.file_name);
    let Some(key) = verified_key(&path, meta, schema).map(|key| (key, column_id, domain)) else {
        return Ok(
            read_block_extremes(directory, meta, schema, column_id, domain)?
                .map(std::sync::Arc::new),
        );
    };
    let slot = block_extremes_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entries
        .entry(key.clone())
        .or_default()
        .clone();
    let mut answer = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(found) = answer.as_ref() {
        return Ok(found.clone());
    }
    // A failed read leaves the slot empty for the next scan to retry.
    let extremes =
        read_block_extremes(directory, meta, schema, column_id, domain)?.map(std::sync::Arc::new);
    *answer = Some(extremes.clone());
    drop(answer);
    let bytes = extremes
        .as_ref()
        .map_or(0, |blocks| blocks.capacity() * size_of::<BlockExtremes>())
        + size_of::<ExtremesKey>()
        + key.0.0.as_os_str().len();
    let mut cache = block_extremes_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.bytes.saturating_add(bytes) > CACHE_BYTES || cache.entries.len() > 16_384 {
        // Readers holding a slot keep it; the map starts over.
        cache.entries.clear();
        cache.bytes = 0;
    }
    cache.bytes += bytes;
    Ok(extremes)
}

fn read_block_extremes(
    directory: &Path,
    meta: &SegmentMeta,
    schema: &TableSchema,
    column_id: u32,
    domain: BoundDomain,
) -> Result<Option<Vec<BlockExtremes>>, StoreError> {
    let path = directory.join(&meta.file_name);
    verify(directory, meta, schema)?;
    let Some(schema_column) = schema
        .columns()
        .iter()
        .find(|column| column.id() == column_id)
    else {
        return Ok(None);
    };
    let mut decoder = FileDecoder::open(&path)?;
    let header = read_segment_columns_header(&path, &mut decoder, meta, schema)?;
    let layout = projected_layout(&path, meta, schema, &mut decoder, &header)?;
    let Some(column) = layout.iter().find(|column| column.id == column_id) else {
        return Ok(None);
    };
    // The scan interprets a stored column through the schema's type, so the
    // extremes are read the same way: wire Int64 is units for a native type
    // and a plain integer otherwise.
    let native = NativeUnits::for_data_type(schema_column.data_type());
    let comparable = match (domain, column.logical_type) {
        (BoundDomain::Int, LogicalType::Int64) => native.is_none(),
        (BoundDomain::UInt, LogicalType::UInt64) => true,
        (BoundDomain::Temporal(units), LogicalType::Int64) => native == Some(units),
        _ => false,
    };
    if !comparable {
        return Ok(None);
    }
    let unsigned = column.logical_type == LogicalType::UInt64;
    let read_units = |bytes: &[u8]| -> Option<i128> {
        let bytes: [u8; 8] = bytes.try_into().ok()?;
        Some(if unsigned {
            i128::from(u64::from_le_bytes(bytes))
        } else {
            i128::from(i64::from_le_bytes(bytes))
        })
    };
    let used = AtomicUsize::new(0);
    let budget = ScanMemoryBudget::new(&used, usize::MAX);
    let mut blocks = Vec::with_capacity(column.blocks.len());
    for block in &column.blocks {
        decoder
            .seek_to(block.offset)
            .map_err(|reason| corrupt_here(&path, &decoder, reason))?;
        let mut stored: Option<(Vec<u8>, Vec<u8>)> = None;
        let read = read_file_block_if_bounded(
            &path,
            &mut decoder,
            column.logical_type,
            &budget,
            |minimum, maximum| {
                stored = Some((minimum.to_vec(), maximum.to_vec()));
                Ok(false)
            },
        )?;
        if read.row_count != block.end - block.start {
            return Err(corrupt_here(
                &path,
                &decoder,
                "column block row count mismatch",
            ));
        }
        let Some((minimum, maximum)) = stored else {
            return Ok(None);
        };
        let range = if minimum.is_empty() && maximum.is_empty() {
            None
        } else {
            match (read_units(&minimum), read_units(&maximum)) {
                (Some(least), Some(greatest)) if least <= greatest => Some((least, greatest)),
                // Extremes this reader does not understand prove nothing.
                _ => return Ok(None),
            }
        };
        blocks.push(BlockExtremes {
            start: block.start,
            end: block.end,
            range,
        });
    }
    Ok(Some(blocks))
}

/// A scan predicate over one text column, as the store can ask it of a
/// value without knowing the comparison: whether a row holding the value
/// could pass. The executor answers under the column's own collation, so a
/// block is skipped exactly when the filter above would reject every row
/// of it.
#[derive(Clone)]
pub struct TextValueFilter {
    /// Stable schema column id the predicate reads.
    pub column_id: u32,
    /// Whether a row holding this value (`None` for NULL) could pass.
    pub admits: std::sync::Arc<TextAdmits>,
}

/// The question a [`TextValueFilter`] asks of one value.
pub type TextAdmits = dyn Fn(Option<&str>) -> bool + Send + Sync;

impl std::fmt::Debug for TextValueFilter {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TextValueFilter")
            .field("column_id", &self.column_id)
            .finish_non_exhaustive()
    }
}

/// The most distinct values of one column of a segment a value directory
/// holds; a column with more has none.
const BLOCK_TEXT_VALUES: usize = 256;

/// Which of a segment column's few distinct values each block holds.
pub(crate) struct BlockTextValues {
    /// The column's distinct values in the segment.
    pub(crate) values: Vec<String>,
    pub(crate) blocks: Vec<BlockTextSet>,
}

/// One block's rows and the values among them.
pub(crate) struct BlockTextSet {
    pub(crate) start: usize,
    pub(crate) end: usize,
    /// Bit `n` set: some row holds `values[n]`.
    pub(crate) held: [u64; BLOCK_TEXT_VALUES / 64],
    /// Whether some row is NULL.
    pub(crate) nulls: bool,
}

type TextValuesKey = (VerifiedKey, u32);
type TextValuesSlot =
    std::sync::Arc<std::sync::Mutex<Option<Option<std::sync::Arc<BlockTextValues>>>>>;

#[derive(Default)]
struct BlockTextValuesCache {
    entries: HashMap<TextValuesKey, TextValuesSlot>,
    bytes: usize,
}

fn block_text_values_cache() -> &'static std::sync::Mutex<BlockTextValuesCache> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<BlockTextValuesCache>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(BlockTextValuesCache::default()))
}

/// The distinct values each block of one text column of a segment holds,
/// so a scan can skip the blocks holding none a predicate accepts: the
/// value a filter names is usually one of a handful, and min/max bounds say
/// nothing about text under a collation.
///
/// `None` when the column is absent from the segment, is not stored as
/// text, or holds more than a few hundred distinct values. The directory
/// is not stored: the first scan to ask reads the column once (a dictionary
/// block gives up its values without building a row), and the answer is
/// kept per segment identity and schema generation, as the block extremes
/// are. A segment is immutable, so the answer cannot go stale.
pub(crate) fn block_text_values(
    directory: &Path,
    meta: &SegmentMeta,
    schema: &TableSchema,
    column_id: u32,
) -> Result<Option<std::sync::Arc<BlockTextValues>>, StoreError> {
    const CACHE_BYTES: usize = 16 * 1024 * 1024;
    let path = directory.join(&meta.file_name);
    let Some(key) = verified_key(&path, meta, schema).map(|key| (key, column_id)) else {
        return Ok(
            read_block_text_values(directory, meta, schema, column_id)?.map(std::sync::Arc::new)
        );
    };
    let slot = block_text_values_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entries
        .entry(key.clone())
        .or_default()
        .clone();
    let mut answer = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(found) = answer.as_ref() {
        return Ok(found.clone());
    }
    // A failed read leaves the slot empty for the next scan to retry.
    let values =
        read_block_text_values(directory, meta, schema, column_id)?.map(std::sync::Arc::new);
    *answer = Some(values.clone());
    drop(answer);
    let bytes = values.as_ref().map_or(0, |found| {
        found.blocks.capacity() * size_of::<BlockTextSet>()
            + found
                .values
                .iter()
                .map(|value| value.len() + size_of::<String>())
                .sum::<usize>()
    }) + size_of::<TextValuesKey>()
        + key.0.0.as_os_str().len();
    let mut cache = block_text_values_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.bytes.saturating_add(bytes) > CACHE_BYTES || cache.entries.len() > 16_384 {
        // Readers holding a slot keep it; the map starts over.
        cache.entries.clear();
        cache.bytes = 0;
    }
    cache.bytes += bytes;
    Ok(values)
}

#[allow(clippy::too_many_lines)]
fn read_block_text_values(
    directory: &Path,
    meta: &SegmentMeta,
    schema: &TableSchema,
    column_id: u32,
) -> Result<Option<BlockTextValues>, StoreError> {
    let path = directory.join(&meta.file_name);
    verify(directory, meta, schema)?;
    let Some(schema_column) = schema
        .columns()
        .iter()
        .find(|column| column.id() == column_id)
    else {
        return Ok(None);
    };
    if schema_column.data_type() != DataType::Utf8 {
        return Ok(None);
    }
    let mut decoder = FileDecoder::open(&path)?;
    let header = read_segment_columns_header(&path, &mut decoder, meta, schema)?;
    let layout = projected_layout(&path, meta, schema, &mut decoder, &header)?;
    let Some(column) = layout.iter().find(|column| column.id == column_id) else {
        return Ok(None);
    };
    if column.logical_type != LogicalType::Utf8 {
        return Ok(None);
    }
    let used = AtomicUsize::new(0);
    let budget = ScanMemoryBudget::new(&used, usize::MAX);
    let mut values: Vec<String> = Vec::new();
    let mut index: HashMap<Vec<u8>, usize> = HashMap::new();
    let mut blocks = Vec::with_capacity(column.blocks.len());
    for block in &column.blocks {
        decoder
            .seek_to(block.offset)
            .map_err(|reason| corrupt_here(&path, &decoder, reason))?;
        let rows = block.end - block.start;
        let mut builder = ColumnBuilder::new(LogicalType::Utf8, rows);
        let read = read_file_block_utf8_into(
            &path,
            &mut decoder,
            &budget,
            Utf8Sink {
                builder: &mut builder,
                ranges: RangeCursor::new(vec![(0, rows)]),
            },
            rows,
        )?;
        if read.row_count != rows {
            return Err(corrupt_here(
                &path,
                &decoder,
                "column block row count mismatch",
            ));
        }
        let mut set = BlockTextSet {
            start: block.start,
            end: block.end,
            held: [0; BLOCK_TEXT_VALUES / 64],
            nulls: false,
        };
        let mut hold = |bytes: &[u8], set: &mut BlockTextSet| -> bool {
            let position = if let Some(position) = index.get(bytes) {
                *position
            } else {
                let Ok(text) = std::str::from_utf8(bytes) else {
                    return false;
                };
                if values.len() == BLOCK_TEXT_VALUES {
                    return false;
                }
                values.push(text.to_owned());
                index.insert(bytes.to_vec(), values.len() - 1);
                values.len() - 1
            };
            set.held[position / 64] |= 1 << (position % 64);
            true
        };
        match &builder {
            ColumnBuilder::DictUtf8 {
                dict_heap,
                dict_offsets,
                codes,
                validity,
            } => {
                let mut carried = vec![false; dict_offsets.len() - 1];
                match validity {
                    Validity::AllValid(_) => {
                        for code in codes {
                            carried[*code as usize] = true;
                        }
                    }
                    Validity::Bits(bits) => {
                        for (code, valid) in codes.iter().zip(bits) {
                            if *valid {
                                carried[*code as usize] = true;
                            } else {
                                set.nulls = true;
                            }
                        }
                    }
                }
                for (code, _) in carried.iter().enumerate().filter(|(_, carried)| **carried) {
                    if !hold(
                        &dict_heap[dict_offsets[code]..dict_offsets[code + 1]],
                        &mut set,
                    ) {
                        return Ok(None);
                    }
                }
            }
            ColumnBuilder::Utf8 {
                heap,
                offsets,
                validity,
            } => {
                for (row, valid) in validity.iter().enumerate() {
                    if !valid {
                        set.nulls = true;
                    } else if !hold(&heap[offsets[row]..offsets[row + 1]], &mut set) {
                        return Ok(None);
                    }
                }
            }
            _ => return Ok(None),
        }
        blocks.push(set);
    }
    Ok(Some(BlockTextValues { values, blocks }))
}

/// Packed columns produced by [`read_projected_columns`].
pub(crate) struct ProjectedColumnFetch {
    pub(crate) columns: Vec<DecodedColumn>,
    pub(crate) blocks_decoded: usize,
    /// Blocks whose payload was fetched, and blocks skipped because no
    /// requested row range touched them. Counted the same way the merge
    /// path counts them, so the two paths report comparable statistics
    /// rather than the direct path silently reporting nothing.
    pub(crate) blocks_read: usize,
    pub(crate) blocks_pruned: usize,
    pub(crate) reserved_bytes: usize,
    /// What each projected column cost to read, in projection order.
    pub(crate) column_decode: Vec<ColumnDecode>,
}

/// What reading one column cost a scan: the bytes its blocks decompressed
/// to and the values it put in the output. A filter-first read that keeps
/// few rows shows it here - fewer values for the same bytes when it keeps
/// a few rows of every block, fewer bytes when whole blocks hold none.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ColumnDecode {
    /// The column's stable id.
    pub column_id: u32,
    /// Bytes its decoded blocks decompressed to.
    pub bytes_decompressed: u64,
    /// Values it delivered to the scan's output.
    pub values_decoded: u64,
}

/// An in-progress [`DecodedColumn`] receiving one block of cells at a time.
enum ColumnBuilder {
    Int64 {
        values: Vec<i64>,
        validity: Validity,
    },
    UInt64 {
        values: Vec<u64>,
        validity: Validity,
    },
    Float64 {
        bits: Vec<u64>,
        validity: Validity,
    },
    Utf8 {
        heap: Vec<u8>,
        offsets: Vec<usize>,
        validity: Validity,
    },
    /// Dictionary-coded UTF-8: block dictionaries remap into one chunk
    /// dictionary and rows accumulate as u32 codes. Degrades to the arena
    /// shape if a non-dictionary block interrupts.
    DictUtf8 {
        dict_heap: Vec<u8>,
        dict_offsets: Vec<usize>,
        codes: Vec<u32>,
        validity: Validity,
    },
    /// A v2 native-unit column: unit cells accumulate packed and flow to
    /// the executor untouched (step B); text regenerates only where a
    /// consumer asks.
    NativeUnits {
        units: NativeUnits,
        values: Vec<i64>,
        validity: Validity,
    },
    Values(Vec<Value>),
}

/// Per-row validity while a column is being built.
///
/// A column with no nulls - every NOT NULL column, which is the common case -
/// carries only a count while it is built, rather than a byte per row that is
/// uniformly true. `DecodedColumn` still holds the byte-per-row form, so this
/// changes how that vector is produced and not what anything downstream sees:
/// one fill at the end instead of twenty million pushes on a 20M-row scan.
#[derive(Clone, Debug)]
enum Validity {
    /// No null has been seen; this many rows, all valid.
    AllValid(usize),
    /// A null has been seen, so every row needs its own bit.
    Bits(Vec<bool>),
}

/// Where a bulk integer decode lands: the builder's own typed vector plus
/// its validity, borrowed together so the append and the validity bump
/// cannot drift apart.
enum IntBulkDestination<'builder> {
    Signed {
        values: &'builder mut Vec<i64>,
        validity: &'builder mut Validity,
    },
    Unsigned {
        values: &'builder mut Vec<u64>,
        validity: &'builder mut Validity,
    },
}

impl Default for Validity {
    fn default() -> Self {
        Self::new()
    }
}

impl Validity {
    const fn new() -> Self {
        Self::AllValid(0)
    }

    /// Appends `additional` valid rows at once - the bulk decode paths call
    /// this once per block instead of pushing per row.
    fn extend_valid(&mut self, additional: usize) {
        match self {
            Self::AllValid(count) => *count += additional,
            Self::Bits(bits) => bits.extend(std::iter::repeat_n(true, additional)),
        }
    }

    fn push(&mut self, valid: bool) {
        match self {
            Self::AllValid(count) if valid => *count += 1,
            // First null: pay for the vector once, then carry bits.
            Self::AllValid(count) => {
                let mut bits = vec![true; *count];
                bits.push(false);
                *self = Self::Bits(bits);
            }
            Self::Bits(bits) => bits.push(valid),
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::AllValid(count) => *count,
            Self::Bits(bits) => bits.len(),
        }
    }

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn iter(&self) -> Box<dyn Iterator<Item = bool> + '_> {
        match self {
            Self::AllValid(count) => Box::new(std::iter::repeat_n(true, *count)),
            Self::Bits(bits) => Box::new(bits.iter().copied()),
        }
    }

    /// The decoded column's form, preserving all-valid as a count so a
    /// NOT NULL column never materialises a byte per row.
    fn into_column_validity(self) -> crate::ColumnValidity {
        match self {
            Self::AllValid(count) => crate::ColumnValidity::AllValid(count),
            Self::Bits(bits) => crate::ColumnValidity::Bytes(bits),
        }
    }
}

/// Validate packed codes independently of widening and dictionary translation.
/// A byte code indexes a fixed table, so translation has no per-row bounds test.
// Keep widening separate so it cannot inhibit the four-byte copy loop.
#[inline(never)]
fn append_narrow_codes(
    codes: &mut Vec<u32>,
    raw: &[u8],
    width: usize,
    translation: &[u32],
) -> Result<(), String> {
    if width == 1 {
        let greatest = raw.iter().copied().max();
        if greatest.is_some_and(|code| usize::from(code) >= translation.len()) {
            return Err("dictionary index is out of bounds".to_owned());
        }
        if translation
            .iter()
            .enumerate()
            .all(|(index, code)| *code as usize == index)
        {
            codes.extend(raw.iter().copied().map(u32::from));
            return Ok(());
        }
        let mut table = [0_u32; 256];
        let entries = translation.len().min(table.len());
        table[..entries].copy_from_slice(&translation[..entries]);
        codes.extend(raw.iter().map(|code| table[usize::from(*code)]));
    } else {
        let decode = |chunk: &[u8]| usize::from(u16::from_le_bytes([chunk[0], chunk[1]]));
        let greatest = raw.chunks_exact(2).map(decode).max();
        if greatest.is_some_and(|code| code >= translation.len()) {
            return Err("dictionary index is out of bounds".to_owned());
        }
        codes.extend(raw.chunks_exact(2).map(|chunk| translation[decode(chunk)]));
    }
    Ok(())
}

impl ColumnBuilder {
    /// Chooses the builder for one projected column: native-unit columns
    /// build text by formatting units; everything else follows the wire
    /// type.
    fn new_for_column(
        logical_type: LogicalType,
        native: Option<NativeUnits>,
        capacity: usize,
    ) -> Self {
        if let Some(units) = native {
            return Self::NativeUnits {
                units,
                values: Vec::with_capacity(capacity),
                validity: Validity::new(),
            };
        }
        Self::new(logical_type, capacity)
    }

    fn new(logical_type: LogicalType, capacity: usize) -> Self {
        match logical_type {
            LogicalType::Int64 => Self::Int64 {
                values: Vec::with_capacity(capacity),
                validity: Validity::new(),
            },
            LogicalType::UInt64 => Self::UInt64 {
                values: Vec::with_capacity(capacity),
                validity: Validity::new(),
            },
            LogicalType::Float64 => Self::Float64 {
                bits: Vec::with_capacity(capacity),
                validity: Validity::new(),
            },
            LogicalType::Utf8 => {
                let mut offsets = Vec::with_capacity(capacity.saturating_add(1));
                offsets.push(0);
                Self::Utf8 {
                    heap: Vec::new(),
                    offsets,
                    validity: Validity::new(),
                }
            }
            LogicalType::Boolean | LogicalType::Binary | LogicalType::PrimaryKey => {
                Self::Values(Vec::with_capacity(capacity))
            }
        }
    }

    fn push(&mut self, cell: Cell) -> Result<(), String> {
        match (&mut *self, cell) {
            (
                Self::Int64 { values, validity }
                | Self::NativeUnits {
                    values, validity, ..
                },
                Cell::Int64(value),
            ) => {
                values.push(value);
                validity.push(true);
            }
            (
                Self::Int64 { values, validity }
                | Self::NativeUnits {
                    values, validity, ..
                },
                Cell::Null,
            ) => {
                values.push(0);
                validity.push(false);
            }
            (Self::UInt64 { values, validity }, Cell::UInt64(value)) => {
                values.push(value);
                validity.push(true);
            }
            (Self::UInt64 { values, validity }, Cell::Null) => {
                values.push(0);
                validity.push(false);
            }
            (Self::Float64 { bits, validity }, Cell::Float64(value)) => {
                bits.push(value);
                validity.push(true);
            }
            (Self::Float64 { bits, validity }, Cell::Null) => {
                bits.push(0);
                validity.push(false);
            }
            (
                Self::Utf8 {
                    heap,
                    offsets,
                    validity,
                },
                Cell::Utf8(text),
            ) => {
                heap.extend_from_slice(text.as_bytes());
                offsets.push(heap.len());
                validity.push(true);
            }
            (
                Self::Utf8 {
                    offsets, validity, ..
                },
                Cell::Null,
            ) => {
                let end = *offsets.last().expect("offsets seeded with zero");
                offsets.push(end);
                validity.push(false);
            }
            (this @ Self::DictUtf8 { .. }, cell @ (Cell::Utf8(_) | Cell::Null)) => {
                this.degrade_dictionary();
                return this.push(cell);
            }
            (Self::Values(_), Cell::Key(_)) => {
                return Err("primary-key cell in a user column block".to_owned());
            }
            (Self::Values(values), cell) => values.push(cell.into_value()),
            _ => return Err("block cell type differs from its column type".to_owned()),
        }
        Ok(())
    }

    /// Registers one block's dictionary, upgrading an empty arena builder
    /// to dictionary mode. Returns per-block-entry translations into the
    /// chunk dictionary, or `None` when this builder cannot take codes
    /// (arena rows already accumulated, or a non-Utf8 shape).
    fn begin_dictionary_block(&mut self, entries: &[&[u8]]) -> Option<Vec<u32>> {
        if let Self::Utf8 {
            heap,
            offsets,
            validity,
        } = self
        {
            if !validity.is_empty() || !heap.is_empty() {
                return None;
            }
            // The rows the builder was sized for are its offsets' capacity,
            // less the leading zero; the validity starts empty, so sizing
            // the codes from it left them to grow by reallocation, copying
            // the column several times over at addresses that varied
            // from run to run.
            let capacity = offsets.capacity().saturating_sub(1);
            let _ = heap;
            *self = Self::DictUtf8 {
                dict_heap: Vec::new(),
                dict_offsets: vec![0],
                codes: Vec::with_capacity(capacity),
                validity: Validity::new(),
            };
        }
        let Self::DictUtf8 {
            dict_heap,
            dict_offsets,
            ..
        } = self
        else {
            return None;
        };
        let translation = entries
            .iter()
            .enumerate()
            .map(|(position, entry)| {
                let at = |index: usize| &dict_heap[dict_offsets[index]..dict_offsets[index + 1]];
                // Blocks coded against their column's dictionary list its
                // entries in one order: the entry is where it was last time.
                let existing = if position + 1 < dict_offsets.len() && at(position) == *entry {
                    Some(position)
                } else {
                    (0..dict_offsets.len() - 1).find(|index| at(*index) == *entry)
                };
                if let Some(index) = existing {
                    u32::try_from(index).expect("chunk dictionary fits u32")
                } else {
                    dict_heap.extend_from_slice(entry);
                    dict_offsets.push(dict_heap.len());
                    u32::try_from(dict_offsets.len() - 2).expect("chunk dictionary fits u32")
                }
            })
            .collect();
        Some(translation)
    }

    /// Bulk code append for the no-null full-range decode fast path:
    /// block codes translate to chunk codes through `translation` (the
    /// container's snapshot-written segments rarely carry the identity
    /// mapping, so the translated form is the one that matters).
    fn push_codes_bulk(
        &mut self,
        raw: &[u8],
        width: usize,
        translation: &[u32],
    ) -> Result<(), String> {
        match self {
            Self::DictUtf8 {
                codes, validity, ..
            } => {
                // One sized extend and one validity bump per block. A push
                // per row, each with its own capacity check, an early
                // return and a validity push, left the loop's speed to how
                // the surrounding code happened to inline: an unrelated
                // change elsewhere in the crate made it ~40% slower.
                let rows = raw.len() / width;
                if width < 4 {
                    append_narrow_codes(codes, raw, width, translation)?;
                    #[cfg(test)]
                    NARROW_CODE_BLOCKS.with(|count| count.set(count.get() + 1));
                    validity.extend_valid(rows);
                    return Ok(());
                }
                let start = codes.len();
                // Blocks that share their column's dictionary number their
                // values as the chunk does: the codes are copied, and one
                // comparison with the greatest of them is the bounds check.
                let identity = translation
                    .iter()
                    .enumerate()
                    .all(|(index, code)| *code as usize == index);
                let mut greatest = 0_u32;
                let mut place = |block_code: u32| {
                    greatest = greatest.max(block_code);
                    if identity {
                        block_code
                    } else {
                        translation.get(block_code as usize).copied().unwrap_or(0)
                    }
                };
                match width {
                    1 => codes.extend(raw.iter().map(|byte| place(u32::from(*byte)))),
                    2 => {
                        codes.extend(raw.chunks_exact(2).map(|chunk| {
                            place(u32::from(u16::from_le_bytes([chunk[0], chunk[1]])))
                        }));
                    }
                    _ => codes.extend(raw.chunks_exact(4).map(|chunk| {
                        place(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
                    })),
                }
                if rows > 0 && greatest as usize >= translation.len() {
                    codes.truncate(start);
                    return Err("dictionary index is out of bounds".to_owned());
                }
                validity.extend_valid(rows);
                Ok(())
            }
            _ => Err("dictionary code in a non-dictionary column".to_owned()),
        }
    }

    /// Typed append for integer-wire decode: the same conversions as
    /// `integer_from_i128` without building a `Cell`.
    /// The typed destination a bulk integer decode writes into, when this
    /// builder has one. `None` sends the caller to the per-cell path.
    fn int_bulk(&mut self) -> Option<IntBulkDestination<'_>> {
        match self {
            Self::Int64 { values, validity }
            | Self::NativeUnits {
                values, validity, ..
            } => Some(IntBulkDestination::Signed { values, validity }),
            Self::UInt64 { values, validity } => {
                Some(IntBulkDestination::Unsigned { values, validity })
            }
            _ => None,
        }
    }

    fn push_integer(&mut self, value: i128) -> Result<(), String> {
        match self {
            Self::Int64 { values, validity }
            | Self::NativeUnits {
                values, validity, ..
            } => {
                values
                    .push(i64::try_from(value).map_err(|_| "bit-packed signed integer overflow")?);
                validity.push(true);
                Ok(())
            }
            Self::UInt64 { values, validity } => {
                values.push(
                    u64::try_from(value).map_err(|_| "bit-packed unsigned integer overflow")?,
                );
                validity.push(true);
                Ok(())
            }
            _ => Err("integer decode into a non-integer column".to_owned()),
        }
    }

    fn push_code(&mut self, code: u32) -> Result<(), String> {
        match self {
            Self::DictUtf8 {
                codes, validity, ..
            } => {
                codes.push(code);
                validity.push(true);
                Ok(())
            }
            _ => Err("dictionary code in a non-dictionary column".to_owned()),
        }
    }

    fn push_null_code(&mut self) -> Result<(), String> {
        match self {
            Self::DictUtf8 {
                codes, validity, ..
            } => {
                codes.push(0);
                validity.push(false);
                Ok(())
            }
            _ => Err("dictionary code in a non-dictionary column".to_owned()),
        }
    }

    /// Converts an accumulated dictionary builder back to the arena shape,
    /// for chunks whose blocks mix encodings.
    fn degrade_dictionary(&mut self) {
        if std::env::var_os("PINTAIL_DECODE_DEBUG").is_some()
            && matches!(self, Self::DictUtf8 { .. })
        {
            crate::trace_line(format_args!("[decode] dictionary degraded"));
        }
        if let Self::DictUtf8 {
            dict_heap,
            dict_offsets,
            codes,
            validity,
        } = self
        {
            let mut heap = Vec::new();
            let mut offsets = Vec::with_capacity(codes.len() + 1);
            offsets.push(0);
            for (code, valid) in codes.iter().zip(validity.iter()) {
                if valid {
                    let code = *code as usize;
                    heap.extend_from_slice(&dict_heap[dict_offsets[code]..dict_offsets[code + 1]]);
                }
                offsets.push(heap.len());
            }
            *self = Self::Utf8 {
                heap,
                offsets,
                validity: std::mem::take(validity),
            };
        }
    }

    /// Appends one pre-validated UTF-8 value without an intermediate `Cell`.
    fn push_utf8(&mut self, bytes: &[u8]) -> Result<(), String> {
        match self {
            Self::Utf8 {
                heap,
                offsets,
                validity,
            } => {
                heap.extend_from_slice(bytes);
                offsets.push(heap.len());
                validity.push(true);
                Ok(())
            }
            _ => Err("string block value in a non-string column".to_owned()),
        }
    }

    /// Bytes retained by owned buffers, by length (used for reserve deltas).
    fn heap_len_bytes(&self) -> usize {
        match self {
            Self::Int64 { values, validity }
            | Self::NativeUnits {
                values, validity, ..
            } => values
                .len()
                .saturating_mul(std::mem::size_of::<i64>())
                .saturating_add(validity.len()),
            Self::DictUtf8 {
                dict_heap,
                dict_offsets,
                codes,
                validity,
            } => dict_heap
                .len()
                .saturating_add(
                    dict_offsets
                        .len()
                        .saturating_mul(std::mem::size_of::<usize>()),
                )
                .saturating_add(codes.len().saturating_mul(std::mem::size_of::<u32>()))
                .saturating_add(validity.len()),
            Self::UInt64 { values, validity } => values
                .len()
                .saturating_mul(std::mem::size_of::<u64>())
                .saturating_add(validity.len()),
            Self::Float64 { bits, validity } => bits
                .len()
                .saturating_mul(std::mem::size_of::<u64>())
                .saturating_add(validity.len()),
            Self::Utf8 {
                heap,
                offsets,
                validity,
            } => heap
                .len()
                .saturating_add(offsets.len().saturating_mul(std::mem::size_of::<usize>()))
                .saturating_add(validity.len()),
            Self::Values(values) => values
                .len()
                .saturating_mul(std::mem::size_of::<Value>())
                .saturating_add(values.iter().map(Value::heap_bytes).sum()),
        }
    }

    fn finish(self) -> DecodedColumn {
        match self {
            Self::Int64 { values, validity } => DecodedColumn::Int64 {
                values,
                validity: validity.into_column_validity(),
            },
            Self::UInt64 { values, validity } => DecodedColumn::UInt64 {
                values,
                validity: validity.into_column_validity(),
            },
            Self::Float64 { bits, validity } => DecodedColumn::Float64 {
                bits,
                validity: validity.into_column_validity(),
            },
            Self::Utf8 {
                heap,
                offsets,
                validity,
            } => DecodedColumn::Utf8 {
                heap,
                offsets,
                validity: validity.into_column_validity(),
            },
            Self::NativeUnits {
                units,
                values,
                validity,
            } => DecodedColumn::NativeUnits {
                units,
                values,
                validity: validity.into_column_validity(),
            },
            Self::DictUtf8 {
                dict_heap,
                dict_offsets,
                codes,
                validity,
            } => DecodedColumn::DictionaryUtf8 {
                dict_heap,
                dict_offsets,
                codes,
                validity: validity.into_column_validity(),
            },
            Self::Values(values) => DecodedColumn::Values(values),
        }
    }
}

/// Decodes one contiguous row range of every projected column into packed
/// columnar storage, skipping blocks wholly outside the range.
#[allow(clippy::too_many_lines)]
pub(crate) fn read_projected_columns(
    directory: &Path,
    meta: &SegmentMeta,
    schema: &TableSchema,
    projection: &[usize],
    start_row: usize,
    end_row: usize,
    memory: &ScanMemoryBudget<'_>,
) -> Result<ProjectedColumnFetch, StoreError> {
    read_projected_column_ranges(
        directory,
        meta,
        schema,
        projection,
        std::slice::from_ref(&(start_row..end_row)),
        memory,
    )
}

/// Decodes several disjoint ascending row ranges of every projected column
/// into packed columnar storage, skipping blocks wholly outside every range
/// (the storage primitive behind filter-first late materialization).
pub(crate) fn read_projected_column_ranges(
    directory: &Path,
    meta: &SegmentMeta,
    schema: &TableSchema,
    projection: &[usize],
    ranges: &[std::ops::Range<usize>],
    memory: &ScanMemoryBudget<'_>,
) -> Result<ProjectedColumnFetch, StoreError> {
    read_projected_pick(
        directory,
        meta,
        schema,
        projection,
        RowPick::Ranges(ranges),
        memory,
        true,
    )
}

/// [`read_projected_column_ranges`] for the rows a mask over the whole
/// segment selects: bit `r % 64` of `words[r / 64]` stands for row `r`.
///
/// A filter that keeps scattered rows names them in far fewer words than
/// ranges, and an integer block takes its share of the mask as it is.
pub(crate) fn read_projected_column_mask(
    directory: &Path,
    meta: &SegmentMeta,
    schema: &TableSchema,
    projection: &[usize],
    words: &[u64],
    memory: &ScanMemoryBudget<'_>,
) -> Result<ProjectedColumnFetch, StoreError> {
    read_projected_pick(
        directory,
        meta,
        schema,
        projection,
        RowPick::Mask(words),
        memory,
        true,
    )
}

/// The rows a projected read decodes.
#[derive(Clone, Copy)]
enum RowPick<'a> {
    /// Ascending, disjoint row ranges.
    Ranges(&'a [std::ops::Range<usize>]),
    /// One bit per segment row.
    Mask(&'a [u64]),
}

#[allow(clippy::too_many_lines)]
fn read_projected_pick(
    directory: &Path,
    meta: &SegmentMeta,
    schema: &TableSchema,
    projection: &[usize],
    pick: RowPick<'_>,
    memory: &ScanMemoryBudget<'_>,
    hold_payloads: bool,
) -> Result<ProjectedColumnFetch, StoreError> {
    let path = directory.join(&meta.file_name);
    verify(directory, meta, schema)?;
    // A segment read before has its header's answers and its block
    // directory held under its identity on disk: nothing but blocks is
    // read from it again. The header's checks depend only on what that
    // identity and the manifest entry name, except the row count, which is
    // compared again here.
    let identity = verified_key(&path, meta, schema);
    let (layout, row_count, format_version, file) =
        if let Some(held) = identity.as_ref().and_then(held_layout) {
            if u64::try_from(held.row_count).ok() != Some(meta.row_count) {
                return Err(corrupt(
                    &path,
                    0,
                    format!(
                        "segment header declares {} rows, the manifest {}",
                        held.row_count, meta.row_count
                    ),
                ));
            }
            let file = meta.open_file(&path)?;
            (held.columns, held.row_count, held.format_version, file)
        } else {
            let mut decoder = FileDecoder::open(&path)?;
            let header = read_segment_columns_header(&path, &mut decoder, meta, schema)?;
            let layout = projected_layout(&path, meta, schema, &mut decoder, &header)?;
            let format_version = decoder
                .format_version()
                .map_err(|reason| corrupt_here(&path, &decoder, reason))?;
            (
                layout,
                header.row_count,
                format_version,
                std::sync::Arc::clone(decoder.file()),
            )
        };
    // Blocks arrive through positioned reads of this handle.
    let mut runs = StoredRuns::new(&file, memory);
    // Opened only for a block read frame by frame.
    let mut framed_decoder: Option<FileDecoder> = None;
    // Where this segment's block payloads are held, when they are.
    let slot = if hold_payloads {
        identity.as_ref().and_then(block_cache::segment_slot)
    } else {
        None
    };
    let (ranges, selected_rows): (&[std::ops::Range<usize>], usize) = match pick {
        RowPick::Ranges(ranges) => {
            let mut previous_end = 0_usize;
            for range in ranges {
                if range.start > range.end || range.end > row_count || range.start < previous_end {
                    return Err(StoreError::FormatLimit(
                        "projected row ranges must be ascending, disjoint, and in bounds".into(),
                    ));
                }
                previous_end = range.end;
            }
            (ranges, ranges.iter().map(std::ops::Range::len).sum())
        }
        RowPick::Mask(words) => {
            if words.len() != row_count.div_ceil(64) || window_words(words, 0, row_count) != words {
                return Err(StoreError::FormatLimit(
                    "projected row mask must cover exactly the segment's rows".into(),
                ));
            }
            (
                &[],
                words.iter().map(|word| word.count_ones() as usize).sum(),
            )
        }
    };
    let mut builders: Vec<Option<ColumnBuilder>> = (0..projection.len()).map(|_| None).collect();
    let mut found = vec![false; projection.len()];
    let mut column_decode = projection
        .iter()
        .map(|index| ColumnDecode {
            column_id: schema
                .columns()
                .get(*index)
                .map_or(0, pintail_types::Column::id),
            ..ColumnDecode::default()
        })
        .collect::<Vec<_>>();
    let mut reserved_bytes = 0_usize;
    let mut blocks_decoded = 0_usize;
    // Counted alongside the decode tally so this path reports the same
    // statistics the merge path does; without them a caller cannot tell a
    // pruned block from an unreported one.
    let mut blocks_read = 0_usize;
    let mut blocks_pruned = 0_usize;
    for column_layout in layout.iter() {
        let id = column_layout.id;
        let logical_type = column_layout.logical_type;
        let schema_index = schema.columns().iter().position(|column| column.id() == id);
        if let Some(schema_index) = schema_index
            && !wire_type_compatible(schema.columns()[schema_index].data_type(), logical_type)
        {
            return Err(StoreError::IncompatibleSchema(format!(
                "column {} ({id}) changed physical type",
                schema.columns()[schema_index].name()
            )));
        }
        let projected_position = schema_index
            .and_then(|schema_index| projection.iter().position(|value| *value == schema_index));
        if let Some(position) = projected_position {
            if std::mem::replace(&mut found[position], true) {
                return Err(corrupt(&path, 0, "duplicate user column"));
            }
            let native = (logical_type == LogicalType::Int64)
                .then(|| {
                    schema_index.and_then(|index| {
                        NativeUnits::for_data_type(schema.columns()[index].data_type())
                    })
                })
                .flatten();
            let builder = ColumnBuilder::new_for_column(logical_type, native, selected_rows);
            let builder_bytes = builder.heap_len_bytes();
            memory.reserve(builder_bytes)?;
            reserved_bytes = reserved_bytes.saturating_add(builder_bytes);
            builders[position] = Some(builder);
        }
        let Some(_) = projected_position else {
            continue;
        };
        // Which blocks hold a selected row, settled before any is read so
        // that neighbours are fetched together.
        let blocks = column_layout.blocks.as_slice();
        let mut selected_blocks = Vec::with_capacity(blocks.len());
        let mut selection_cursor = 0;
        for block in blocks {
            while selection_cursor < ranges.len() && ranges[selection_cursor].end <= block.start {
                selection_cursor += 1;
            }
            selected_blocks.push(match pick {
                RowPick::Mask(words) => mask_selects_any(words, block.start, block.end),
                RowPick::Ranges(_) => ranges
                    .get(selection_cursor)
                    .is_some_and(|range| range.start < block.end && range.end > block.start),
            });
        }
        // Payloads already held are decoded from memory and left out of
        // the reads.
        let held = blocks
            .iter()
            .zip(&selected_blocks)
            .map(|(block, selected)| {
                slot.filter(|_| *selected)
                    .and_then(|slot| block_cache::payload(slot, id, block.start))
            })
            .collect::<Vec<_>>();
        let fetched = selected_blocks
            .iter()
            .zip(&held)
            .map(|(selected, held)| *selected && held.is_none())
            .collect::<Vec<_>>();
        // A wide text block may be stored as frames, which a sparse read
        // fetches one at a time: it is never pulled in with its neighbours.
        let may_be_framed = |block: &ProjectedBlock| {
            logical_type == LogicalType::Utf8
                && format_version >= FRAMED_BLOCK_VERSION
                && block.length > FRAMED_PEEK_BYTES
        };
        let mut range_cursor = 0;
        for (block_index, indexed_block) in blocks.iter().enumerate() {
            let block_start = indexed_block.start;
            let block_limit = indexed_block.end;
            while range_cursor < ranges.len() && ranges[range_cursor].end <= block_start {
                range_cursor += 1;
            }
            if !selected_blocks[block_index] {
                blocks_pruned += 1;
                continue;
            }
            // A mask pick: this block's share of the mask.
            let block_words = match pick {
                RowPick::Mask(words) => Some(window_words(words, block_start, block_limit)),
                RowPick::Ranges(_) => None,
            };
            blocks_read += 1;
            // Block-relative intersections of the requested ranges, clamped
            // to the target block span (the last block may be shorter; row
            // loops clamp naturally).
            // Only the ranges from the cursor on can touch this block, and
            // they stop at the first one starting past it: a selection kept
            // as thousands of single-row ranges must not be walked whole
            // for every block of every column.
            let touching = ranges[range_cursor..]
                .iter()
                .take_while(|range| range.start < block_limit)
                .count();
            let block_ranges = || {
                if let Some(words) = &block_words {
                    return word_runs(words, block_limit - block_start)
                        .into_iter()
                        .map(|range| (range.start, range.end))
                        .collect::<Vec<_>>();
                }
                ranges[range_cursor..range_cursor + touching]
                    .iter()
                    .filter(|range| block_start < range.end && block_limit > range.start)
                    .map(|range| {
                        (
                            range.start.saturating_sub(block_start),
                            range.end.saturating_sub(block_start),
                        )
                    })
                    .collect::<Vec<_>>()
            };
            let int_eligible = matches!(logical_type, LogicalType::Int64 | LogicalType::UInt64)
                && projected_position.is_some_and(|position| {
                    matches!(
                        builders[position],
                        Some(
                            ColumnBuilder::Int64 { .. }
                                | ColumnBuilder::UInt64 { .. }
                                | ColumnBuilder::NativeUnits { .. }
                        )
                    )
                });
            let position = projected_position.expect("only projected columns are read");
            let block = if int_eligible {
                // Integer-wire blocks decode straight into the typed
                // builder; non-bit-packed encodings fall back to cells
                // below (issue #6 WS2 — the ranged read built a Vec<Cell>
                // per selected block for every filtered scan).
                let builder = builders[position]
                    .as_mut()
                    .expect("builder exists for a projected column");
                let before = builder.heap_len_bytes();
                let block = read_held_or_stored_block(
                    &path,
                    &mut runs,
                    &BlockPlace {
                        blocks,
                        fetched: &fetched,
                        index: block_index,
                        alone: &may_be_framed,
                        held: held[block_index].as_deref(),
                        slot: slot.map(|slot| (slot, id)),
                    },
                    logical_type,
                    format_version,
                    memory,
                    None,
                    Some(IntSink {
                        builder,
                        ranges: match &block_words {
                            Some(words) => {
                                RangeCursor::from_words(words.clone(), block_limit - block_start)
                            }
                            None => RangeCursor::new(block_ranges()),
                        },
                    }),
                )?;
                if block.cells.is_none() {
                    blocks_decoded += 1;
                }
                let builder = builders[position]
                    .as_ref()
                    .expect("builder exists for a projected column");
                let appended = builder.heap_len_bytes().saturating_sub(before);
                memory.reserve(appended)?;
                reserved_bytes = reserved_bytes.saturating_add(appended);
                block
            } else if logical_type == LogicalType::Utf8 {
                // String blocks decode straight into the column arena — no
                // per-cell String allocation on the columnar scan path.
                let block_rows = block_limit - block_start;
                let cursor = RangeCursor::new(block_ranges());
                // A sparse selection of a framed block reads only the
                // frames it needs, from the file.
                let by_frames = format_version >= FRAMED_BLOCK_VERSION
                    && !cursor.covers_all(block_rows)
                    && held[block_index].is_none()
                    && (may_be_framed(indexed_block)
                        || stored_block_is_framed(runs.block(
                            &path,
                            blocks,
                            &fetched,
                            block_index,
                            &may_be_framed,
                        )?));
                let builder = builders[position]
                    .as_mut()
                    .expect("builder exists for a projected column");
                let before = builder.heap_len_bytes();
                let sink = Utf8Sink {
                    builder,
                    ranges: cursor,
                };
                let block = if by_frames {
                    if framed_decoder.is_none() {
                        let mut opened = FileDecoder::open(&path)?;
                        opened.format_version = Some(format_version);
                        framed_decoder = Some(opened);
                    }
                    let decoder = framed_decoder.as_mut().expect("opened above");
                    decoder
                        .seek_to(indexed_block.offset)
                        .map_err(|reason| corrupt_here(&path, decoder, reason))?;
                    read_file_block_utf8_into(&path, decoder, memory, sink, block_rows)?
                } else {
                    read_held_or_stored_block(
                        &path,
                        &mut runs,
                        &BlockPlace {
                            blocks,
                            fetched: &fetched,
                            index: block_index,
                            alone: &may_be_framed,
                            held: held[block_index].as_deref(),
                            slot: slot.map(|slot| (slot, id)),
                        },
                        LogicalType::Utf8,
                        format_version,
                        memory,
                        Some(sink),
                        None,
                    )?
                };
                blocks_decoded += 1;
                let builder = builders[position]
                    .as_ref()
                    .expect("builder exists for a projected column");
                let appended = builder.heap_len_bytes().saturating_sub(before);
                memory.reserve(appended)?;
                reserved_bytes = reserved_bytes.saturating_add(appended);
                block
            } else {
                read_held_or_stored_block(
                    &path,
                    &mut runs,
                    &BlockPlace {
                        blocks,
                        fetched: &fetched,
                        index: block_index,
                        alone: &may_be_framed,
                        held: held[block_index].as_deref(),
                        slot: slot.map(|slot| (slot, id)),
                    },
                    logical_type,
                    format_version,
                    memory,
                    None,
                    None,
                )?
            };
            reserved_bytes = reserved_bytes.saturating_add(block.reserved_bytes);
            if let Some(position) = projected_position {
                let tally = &mut column_decode[position];
                tally.bytes_decompressed = tally
                    .bytes_decompressed
                    .saturating_add(block.decompressed_bytes as u64);
            }
            let block_end = block_start
                .checked_add(block.row_count)
                .ok_or_else(|| corrupt(&path, indexed_block.offset, "column row count overflow"))?;
            if let (Some(position), Some(cells)) = (projected_position, block.cells) {
                blocks_decoded += 1;
                let builder = builders[position]
                    .as_mut()
                    .expect("builder exists for a projected column");
                let before = builder.heap_len_bytes();
                let block_rows = block_end - block_start;
                let mut cells = cells.into_iter();
                let mut consumed = 0_usize;
                for (lo, hi) in block_ranges() {
                    let lo = lo.min(block_rows);
                    let hi = hi.min(block_rows);
                    if lo >= hi {
                        continue;
                    }
                    for _ in consumed..lo {
                        cells.next();
                    }
                    for cell in cells.by_ref().take(hi - lo) {
                        builder
                            .push(cell)
                            .map_err(|reason| corrupt(&path, indexed_block.offset, reason))?;
                    }
                    consumed = hi;
                }
                let appended = builder.heap_len_bytes().saturating_sub(before);
                memory.reserve(appended)?;
                reserved_bytes = reserved_bytes.saturating_add(appended);
            }
            if block_end != indexed_block.end {
                return Err(corrupt(
                    &path,
                    indexed_block.offset,
                    "block row count differs from directory",
                ));
            }
        }
    }

    let mut columns = Vec::with_capacity(projection.len());
    for (position, schema_index) in projection.iter().copied().enumerate() {
        if found[position] {
            let column = builders[position]
                .take()
                .expect("found column has a builder")
                .finish();
            if column.len() != selected_rows {
                return Err(corrupt(
                    &path,
                    0,
                    "projected column row count differs from the requested range",
                ));
            }
            column_decode[position].values_decoded = selected_rows as u64;
            columns.push(column);
            continue;
        }
        let column = &schema.columns()[schema_index];
        if !column.readable_when_absent() {
            return Err(StoreError::IncompatibleSchema(format!(
                "required projected column {} ({}) is absent",
                column.name(),
                column.id()
            )));
        }
        let (absent, absent_bytes) = absent_column(column, selected_rows);
        memory.reserve(absent_bytes)?;
        reserved_bytes = reserved_bytes.saturating_add(absent_bytes);
        columns.push(absent);
    }
    Ok(ProjectedColumnFetch {
        columns,
        blocks_decoded,
        blocks_read,
        blocks_pruned,
        reserved_bytes,
        column_decode,
    })
}

/// The most stored bytes one positioned read fetches when it gathers
/// neighbouring blocks. A block larger than this is read alone.
const READ_RUN_BYTES: usize = 1 << 20;

/// A block's payload is held decompressed only when that is at most this
/// many times its stored size.
const HELD_PAYLOAD_EXPANSION: usize = 3;

/// A text block stored in more bytes than this is assumed to be framed
/// until its head says otherwise, and is not read whole on the chance.
const FRAMED_PEEK_BYTES: usize = 64 * 1024;

thread_local! {
    /// The stored bytes of the run of blocks a scan thread is reading. Its
    /// length is kept between runs, so only growth is ever zeroed.
    static RUN_SCRATCH: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Reads into `bytes` from `file` at `offset`, whatever the handle's cursor.
#[cfg(unix)]
fn read_at(file: &File, bytes: &mut [u8], offset: u64) -> std::io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, bytes, offset)
}

#[cfg(not(unix))]
fn read_at(mut file: &File, bytes: &mut [u8], offset: u64) -> std::io::Result<usize> {
    file.seek(SeekFrom::Start(offset))?;
    file.read(bytes)
}

/// Fills `bytes` from `file` at `offset` without moving the handle's cursor.
#[cfg(unix)]
fn read_exact_at(file: &File, bytes: &mut [u8], offset: u64) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, bytes, offset)
}

#[cfg(not(unix))]
fn read_exact_at(mut file: &File, bytes: &mut [u8], offset: u64) -> std::io::Result<()> {
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(bytes)
}

/// The stored blocks of one segment file, fetched a run at a time.
///
/// A scan decodes the selected blocks of a column in file order, and
/// blocks of one column lie end to end. Asking for a block therefore reads
/// it together with the selected blocks that follow it, up to
/// [`READ_RUN_BYTES`], in one positioned read into this thread's buffer:
/// one system call for many blocks, where reading through a buffered
/// cursor cost a seek and three or four reads for each, most of them
/// refilling a buffer the next seek threw away.
struct StoredRuns<'a, 'm> {
    file: &'a File,
    memory: &'a ScanMemoryBudget<'m>,
    bytes: Vec<u8>,
    /// File span `bytes` holds.
    start: usize,
    end: usize,
    reservation: Option<ScanMemoryReservation<'m>>,
}

impl<'a, 'm> StoredRuns<'a, 'm> {
    fn new(file: &'a File, memory: &'a ScanMemoryBudget<'m>) -> Self {
        Self {
            file,
            memory,
            bytes: RUN_SCRATCH.with(std::cell::RefCell::take),
            start: 0,
            end: 0,
            reservation: None,
        }
    }

    /// The stored bytes of `blocks[index]`. A read gathers the selected
    /// blocks after it too, stopping at the first unselected one and at one
    /// `alone` names.
    fn block(
        &mut self,
        path: &Path,
        blocks: &[ProjectedBlock],
        selected: &[bool],
        index: usize,
        alone: &dyn Fn(&ProjectedBlock) -> bool,
    ) -> Result<&[u8], StoreError> {
        let block = &blocks[index];
        let block_end = block
            .offset
            .checked_add(block.length)
            .ok_or_else(|| corrupt(path, block.offset, "block extent overflow"))?;
        if block.offset < self.start || block_end > self.end {
            let mut run_end = block_end;
            if !alone(block) {
                for (next, picked) in blocks.iter().zip(selected).skip(index + 1) {
                    if !*picked
                        || next.offset != run_end
                        || alone(next)
                        || run_end + next.length - block.offset > READ_RUN_BYTES
                    {
                        break;
                    }
                    run_end += next.length;
                }
            }
            let length = run_end - block.offset;
            // The previous run's reservation goes before the next is made.
            self.reservation = None;
            self.reservation = Some(self.memory.reserve_temporary(length)?);
            self.start = 0;
            self.end = 0;
            if self.bytes.len() < length {
                self.bytes.resize(length, 0);
            }
            read_exact_at(self.file, &mut self.bytes[..length], block.offset as u64).map_err(
                |error| corrupt(path, block.offset, format!("read stored blocks: {error}")),
            )?;
            self.start = block.offset;
            self.end = run_end;
        }
        let from = block.offset - self.start;
        Ok(&self.bytes[from..from + block.length])
    }
}

impl Drop for StoredRuns<'_, '_> {
    fn drop(&mut self) {
        if self.bytes.capacity() <= SCRATCH_RETAIN_BYTES {
            let bytes = std::mem::take(&mut self.bytes);
            RUN_SCRATCH.with(|slot| *slot.borrow_mut() = bytes);
        }
    }
}

/// Where a projected read finds one block: among its column's blocks, in
/// the block cache, and which reads may be gathered with it.
struct BlockPlace<'a> {
    blocks: &'a [ProjectedBlock],
    /// Per block, whether this read fetches it from the file.
    fetched: &'a [bool],
    index: usize,
    alone: &'a dyn Fn(&ProjectedBlock) -> bool,
    /// The block's payload, when the cache holds it.
    held: Option<&'a block_cache::CachedPayload>,
    /// The segment's slot in the cache and the column, when payloads read
    /// here may be kept.
    slot: Option<(block_cache::SegmentSlot, u32)>,
}

/// Decodes one block: from its held payload when there is one, otherwise
/// from its stored bytes (length prefix, payload, checksum), read with its
/// neighbours and kept for the next reader when the cache admits it.
#[allow(clippy::too_many_arguments)]
fn read_held_or_stored_block(
    path: &Path,
    runs: &mut StoredRuns<'_, '_>,
    place: &BlockPlace<'_>,
    logical_type: LogicalType,
    format_version: u8,
    memory: &ScanMemoryBudget<'_>,
    utf8_sink: Option<Utf8Sink<'_>>,
    int_sink: Option<IntSink<'_>>,
) -> Result<BlockRead, StoreError> {
    let block = &place.blocks[place.index];
    if let Some(held) = place.held {
        return decode_block_payload(
            path,
            block.offset,
            &PayloadView {
                row_count: held.row_count,
                null_bitmap: &held.null_bitmap,
                null_count: held.null_count,
                encoding: held.encoding,
                bytes: &held.bytes,
            },
            logical_type,
            Some(memory),
            utf8_sink,
            int_sink,
        );
    }
    let stored = runs.block(path, place.blocks, place.fetched, place.index, place.alone)?;
    let mut decoder = Decoder::with_base_offset(stored, block.offset);
    let parsed = parse_block(path, &mut decoder, format_version)?;
    // What is worth holding is a payload that costs something to produce
    // and little to keep. A raw block costs a read the page cache already
    // serves, and holding it copied every block a scan touched for no gain
    // measured on full scans. A block that decompresses to several times
    // its stored size is cheaper to expand again, into a buffer the
    // processor already has, than to read back from memory it does not:
    // holding a column of repeating text indexes made its scans slower.
    // That leaves blocks LZ4 shrinks only moderately, and zstd blocks,
    // whose decompression is the slow kind whatever the ratio.
    let worth_holding = match parsed.compression {
        Compression::None => false,
        Compression::Zstd => true,
        _ => {
            parsed
                .compressed
                .len()
                .saturating_mul(HELD_PAYLOAD_EXPANSION)
                >= parsed.uncompressed_length
        }
    };
    let slot = place.slot.filter(|(slot, column)| {
        worth_holding && block_cache::admits_payload(*slot, *column, block.start)
    });
    let mut kept = None;
    let read = decode_parsed_block(
        path,
        &parsed,
        logical_type,
        Some(memory),
        utf8_sink,
        int_sink,
        slot.map(|_| &mut kept),
    )?;
    if let (Some(payload), Some((slot, column))) = (kept, slot) {
        block_cache::hold_payload(slot, column, block.start, payload);
    }
    Ok(read)
}

/// Whether a stored block's head declares the framed layout. A head that
/// does not parse answers no: decoding the block reports what is wrong.
fn stored_block_is_framed(stored: &[u8]) -> bool {
    let mut decoder = Decoder::new(stored);
    let head = (|| {
        decoder.u32()?;
        decoder.u32()?;
        decoder.bytes()?;
        decoder.u8()?;
        decoder.u8()
    })();
    head == Ok(Compression::Framed as u8)
}

/// Whether the row mask `words` selects any row in `start..end`.
fn mask_selects_any(words: &[u64], start: usize, end: usize) -> bool {
    if start >= end {
        return false;
    }
    let (first, last) = (start / 64, (end - 1) / 64);
    (first..=last).any(|index| {
        let mut word = words.get(index).copied().unwrap_or(0);
        if index == first {
            word &= u64::MAX << (start % 64);
        }
        if index == last && !end.is_multiple_of(64) {
            word &= (1_u64 << (end % 64)) - 1;
        }
        word != 0
    })
}

fn column_specs(schema: &TableSchema) -> Vec<ColumnSpec> {
    let mut specs = vec![
        ColumnSpec {
            id: KEY_COLUMN_ID,
            logical_type: LogicalType::PrimaryKey,
            source: ColumnSource::Key,
            native: None,
        },
        ColumnSpec {
            id: VERSION_COLUMN_ID,
            logical_type: LogicalType::UInt64,
            source: ColumnSource::Version,
            native: None,
        },
        ColumnSpec {
            id: TOMBSTONE_COLUMN_ID,
            logical_type: LogicalType::Boolean,
            source: ColumnSource::Tombstone,
            native: None,
        },
    ];
    specs.extend(
        schema
            .columns()
            .iter()
            .enumerate()
            .map(|(index, column)| ColumnSpec {
                id: column.id(),
                logical_type: LogicalType::from_data_type(column.data_type()),
                source: ColumnSource::Value(index),
                native: None,
            }),
    );
    specs
}

fn write_column(
    encoder: &mut Encoder,
    spec: &ColumnSpec,
    rows: &[StoredRow],
    block_rows: usize,
    compression: Compression,
) -> Result<crate::sketch::DistinctSketch, StoreError> {
    encoder.u32(spec.id);
    encoder.u8(spec.logical_type as u8);
    encoder.length(rows.len().div_ceil(block_rows), "column block count")?;
    // The blocks' own registers, merged: the column's sketch costs no
    // hashing beyond what each block's statistics already do.
    let mut sketch = crate::sketch::DistinctSketch::default();
    let mut dictionary =
        (spec.logical_type == LogicalType::Utf8).then(encoding::ColumnDictionary::default);
    for block in rows.chunks(block_rows) {
        let cells = block
            .iter()
            .map(|row| cell_for(spec, row))
            .collect::<Result<Vec<_>, _>>()?;
        let registers = write_block(
            encoder,
            spec.logical_type,
            &cells,
            compression,
            dictionary.as_mut(),
        )?;
        sketch.merge(&crate::sketch::DistinctSketch::from_registers(registers));
    }
    Ok(sketch)
}

/// Writes one block and answers its distinct-value registers.
fn write_block(
    encoder: &mut Encoder,
    logical_type: LogicalType,
    cells: &[Cell],
    compression: Compression,
    dictionary: Option<&mut encoding::ColumnDictionary>,
) -> Result<[u8; 64], StoreError> {
    let mut block = Encoder::new();
    block.length(cells.len(), "block row count")?;
    let mut null_bitmap = vec![0_u8; cells.len().div_ceil(8)];
    let mut non_null = Vec::with_capacity(cells.len());
    let mut encoded_values = Vec::with_capacity(cells.len());
    let mut null_count = 0_u32;
    for (index, cell) in cells.iter().enumerate() {
        if matches!(cell, Cell::Null) {
            null_bitmap[index / 8] |= 1 << (index % 8);
            null_count += 1;
        } else {
            non_null.push(cell.clone());
            encoded_values.push(cell.stat_bytes()?);
        }
    }
    // A block with no NULL stores no bitmap: it would be a run of zero
    // bytes an eighth of the row count long, read and checked by every scan
    // of the block.
    if null_count == 0
        && cells.len() <= NO_NULLS.len() * 8
        && written_format_version() >= NARROW_DICTIONARY_VERSION
    {
        block.bytes(&[], "null bitmap")?;
    } else {
        block.bytes(&null_bitmap, "null bitmap")?;
    }
    let mut encoding = select_encoding(logical_type, &non_null);
    // A text column codes its blocks against one dictionary while its
    // values stay few: a block of one repeated value, or a short one whose
    // values the column has already numbered, is coded like the rest, so a
    // reader's column stays codes from block to block.
    let coded = match dictionary {
        Some(dictionary)
            if encoding == Encoding::Dictionary
                || (encoding == Encoding::RunLength && dictionary.is_open())
                || dictionary.holds_all(&non_null) =>
        {
            dictionary.encode(&non_null)?
        }
        _ => None,
    };
    let uncompressed = if let Some(coded) = coded {
        encoding = Encoding::Dictionary;
        coded
    } else {
        encode_payload(logical_type, encoding, &non_null)?
    };
    // A dictionary of a few values does not need four bytes to name one:
    // the indexes are most of the payload, and every byte of them is
    // decompressed and walked by each scan of the column.
    let uncompressed = if encoding == Encoding::Dictionary
        && written_format_version() >= NARROW_DICTIONARY_VERSION
        && let Some(narrow) = encoding::narrow_dictionary_payload(&uncompressed, non_null.len())
    {
        encoding = Encoding::NarrowDictionary;
        narrow
    } else {
        uncompressed
    };
    block.u8(encoding as u8);
    // Wide text (documents, long strings) is where one block's payload runs
    // to megabytes; a read of a handful of its rows would otherwise
    // decompress all of it.
    let framed = logical_type == LogicalType::Utf8
        && encoding == Encoding::Plain
        && uncompressed.len() >= FRAMED_MINIMUM_BYTES
        && written_format_version() >= FRAMED_BLOCK_VERSION;
    let (stored_compression, compressed) = if framed {
        let mut block_head = block.as_slice().to_vec();
        block_head.push(Compression::Framed as u8);
        block_head.extend_from_slice(
            &u32::try_from(uncompressed.len())
                .map_err(|_| StoreError::FormatLimit("uncompressed block exceeds u32::MAX".into()))?
                .to_le_bytes(),
        );
        compress_framed_for_storage(compression, &block_head, &uncompressed)?
    } else {
        compress_block_for_storage(compression, &uncompressed)?
    };
    block.u8(stored_compression as u8);
    block.length(uncompressed.len(), "uncompressed block")?;
    block.bytes(&compressed, "compressed block")?;
    block.u32(null_count);

    let min = non_null
        .iter()
        .min_by(|left, right| compare_cells(left, right))
        .map(Cell::stat_bytes)
        .transpose()?
        .unwrap_or_default();
    let max = non_null
        .iter()
        .max_by(|left, right| compare_cells(left, right))
        .map(Cell::stat_bytes)
        .transpose()?
        .unwrap_or_default();
    block.bytes(&min, "block minimum")?;
    block.bytes(&max, "block maximum")?;
    let registers = hll_registers(&encoded_values);
    block.bytes(&registers, "block HLL sketch")?;
    let payload = block.finish();
    encoder.bytes(&payload, "column block")?;
    encoder.u64(xxh3_64(&payload));
    Ok(registers)
}

/// Holds a segment header's row count to the manifest's. The header sits
/// outside every checksum and sizes the buffers a read allocates, so one
/// flipped bit there asked for a hundred gigabytes and aborted the process
/// instead of reporting a damaged file.
fn check_header_row_count(
    path: &Path,
    decoder: &impl DecodePosition,
    row_count: usize,
    meta: &SegmentMeta,
) -> Result<(), StoreError> {
    if u64::try_from(row_count).ok() == Some(meta.row_count) {
        return Ok(());
    }
    Err(corrupt_here(
        path,
        decoder,
        format!(
            "segment header declares {row_count} rows, the manifest {}",
            meta.row_count
        ),
    ))
}

fn read_file_column(
    path: &Path,
    decoder: &mut FileDecoder,
    expected_rows: usize,
) -> Result<(u32, LogicalType, Vec<Cell>), StoreError> {
    let id = decoder
        .u32()
        .map_err(|reason| corrupt_here(path, decoder, reason))?;
    let logical_type = LogicalType::decode(
        decoder
            .u8()
            .map_err(|reason| corrupt_here(path, decoder, reason))?,
    )
    .map_err(|reason| corrupt_here(path, decoder, reason))?;
    let block_count = decoder
        .u32()
        .map_err(|reason| corrupt_here(path, decoder, reason))?;
    let mut cells = Vec::with_capacity(expected_rows);
    for _ in 0..block_count {
        cells.extend(read_file_block(path, decoder, logical_type)?);
    }
    if cells.len() != expected_rows {
        return Err(corrupt_here(
            path,
            decoder,
            format!(
                "column has {} rows, header declares {expected_rows}",
                cells.len()
            ),
        ));
    }
    Ok((id, logical_type, cells))
}

fn assign_system_column(
    path: &Path,
    decoder: &impl DecodePosition,
    destination: &mut Option<Vec<Cell>>,
    actual_type: LogicalType,
    expected_type: LogicalType,
    cells: Vec<Cell>,
    name: &str,
) -> Result<(), StoreError> {
    if actual_type != expected_type {
        return Err(corrupt_here(
            path,
            decoder,
            format!("{name} column has the wrong logical type"),
        ));
    }
    if destination.replace(cells).is_some() {
        return Err(corrupt_here(
            path,
            decoder,
            format!("duplicate {name} column"),
        ));
    }
    Ok(())
}

fn read_block(
    path: &Path,
    decoder: &mut Decoder<'_>,
    logical_type: LogicalType,
    format_version: u8,
) -> Result<Vec<Cell>, StoreError> {
    read_block_if(path, decoder, logical_type, format_version, |_, _| Ok(true))?
        .cells
        .ok_or_else(|| corrupt_here(path, decoder, "selected block was not decoded"))
}

fn read_file_block(
    path: &Path,
    decoder: &mut FileDecoder,
    logical_type: LogicalType,
) -> Result<Vec<Cell>, StoreError> {
    let format_version = decoder
        .format_version()
        .map_err(|reason| corrupt_here(path, decoder, reason))?;
    let block_offset = decoder.decode_position();
    let payload_length = decoder
        .u32()
        .map_err(|reason| corrupt_here(path, decoder, reason))? as usize;
    let encoded_length = payload_length.saturating_add(12);
    let mut encoded = ScratchBuffer::take(&READ_SCRATCH, encoded_length);
    encoded.extend_from_slice(
        &u32::try_from(payload_length)
            .map_err(|_| StoreError::FormatLimit("block payload exceeds u32::MAX".into()))?
            .to_le_bytes(),
    );
    decoder
        .read_appending(payload_length, &mut encoded)
        .map_err(|reason| corrupt_here(path, decoder, reason))?;
    encoded.extend_from_slice(
        &decoder
            .u64()
            .map_err(|reason| corrupt_here(path, decoder, reason))?
            .to_le_bytes(),
    );
    let mut block_decoder = Decoder::with_base_offset(&encoded, block_offset);
    read_block(path, &mut block_decoder, logical_type, format_version)
}

thread_local! {
    /// The stored bytes of the block a scan thread is reading.
    static READ_SCRATCH: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The decompressed payload of that block.
    static DECOMPRESS_SCRATCH: std::cell::RefCell<Vec<u8>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// A buffer above this size is freed rather than kept for the next block:
/// one wide text block should not pin megabytes on every scan thread.
const SCRATCH_RETAIN_BYTES: usize = 4 << 20;

/// A per-thread block buffer, borrowed for one block and handed back when
/// dropped. Blocks are a few tens of KiB; allocating each one fresh had the
/// allocator purge and refault its pages, block after block, which put a
/// filtered count's kernel time above a third of the query. A nested read
/// on the same thread finds the slot empty and simply allocates.
struct ScratchBuffer {
    slot: &'static std::thread::LocalKey<std::cell::RefCell<Vec<u8>>>,
    buffer: Vec<u8>,
}

impl ScratchBuffer {
    fn take(
        slot: &'static std::thread::LocalKey<std::cell::RefCell<Vec<u8>>>,
        capacity: usize,
    ) -> Self {
        let mut buffer = slot.with(std::cell::RefCell::take);
        buffer.clear();
        buffer.reserve(capacity);
        Self { slot, buffer }
    }
}

impl std::ops::Deref for ScratchBuffer {
    type Target = Vec<u8>;

    fn deref(&self) -> &Vec<u8> {
        &self.buffer
    }
}

impl std::ops::DerefMut for ScratchBuffer {
    fn deref_mut(&mut self) -> &mut Vec<u8> {
        &mut self.buffer
    }
}

impl Drop for ScratchBuffer {
    fn drop(&mut self) {
        if self.buffer.capacity() <= SCRATCH_RETAIN_BYTES {
            let buffer = std::mem::take(&mut self.buffer);
            self.slot.with(|slot| *slot.borrow_mut() = buffer);
        }
    }
}

struct BlockRead {
    row_count: usize,
    cells: Option<Vec<Cell>>,
    reserved_bytes: usize,
    /// Bytes the block's payload decompressed to; zero for a skipped block.
    decompressed_bytes: usize,
}

/// A columnar destination for one string block: rows in `lo..hi`
/// (block-relative) append straight into the builder's arena, so decode
/// allocates no per-cell `String`.
struct Utf8Sink<'a> {
    builder: &'a mut ColumnBuilder,
    ranges: RangeCursor,
}

/// A columnar destination for one integer-wire block: selected rows append
/// straight into the builder's typed vector — no `Vec<Cell>` is built (the
/// prewhere ranged read materialized one per block, issue #6 WS2).
struct IntSink<'a> {
    builder: &'a mut ColumnBuilder,
    ranges: RangeCursor,
}

/// Bit-packed integer payload straight into an int-typed builder. Returns
/// `false` (sink untouched) for encodings this fast path does not cover —
/// the caller falls back to the generic cell decode.
fn decode_int_payload_into(
    bytes: &[u8],
    logical_type: LogicalType,
    encoding: Encoding,
    row_count: usize,
    non_null_count: usize,
    null_bitmap: &[u8],
    sink: IntSink<'_>,
) -> Result<bool, String> {
    let IntSink {
        builder,
        mut ranges,
    } = sink;
    if let Some(words) = ranges.words.take() {
        if matches!(encoding, Encoding::BitPacked) && non_null_count == row_count {
            let mut decoder = Decoder::new(bytes);
            let base = decode_integer_base(&mut decoder, logical_type)?;
            if decode_selected_into(&mut decoder, builder, &words, base, row_count)? {
                decoder.finish()?;
                return Ok(true);
            }
        }
        ranges.words = Some(words);
        ranges.settle(row_count);
    }
    let sink = IntSink { builder, ranges };
    if matches!(encoding, Encoding::DeltaBitPacked) {
        return decode_delta_payload_into(
            bytes,
            logical_type,
            row_count,
            non_null_count,
            null_bitmap,
            sink,
        )
        .map(|()| true);
    }
    if !matches!(encoding, Encoding::BitPacked) {
        return Ok(false);
    }
    let IntSink { builder, ranges } = sink;
    let mut decoder = Decoder::new(bytes);
    let base = decode_integer_base(&mut decoder, logical_type)?;
    // The dominant block shape - no nulls, every row selected, int-typed
    // destination - decodes in ONE streaming pass straight into the
    // builder's vector: no temporary Vec<u64>, no second per-row loop, no
    // per-value push_integer dispatch, and validity bumps once. The window
    // measured 16ns per value across those layers (e62 follow-up).
    if non_null_count == row_count
        && ranges.covers_all(row_count)
        && let Some(destination) = builder.int_bulk()
    {
        match destination {
            IntBulkDestination::Signed { values, validity } => {
                unpack_signed_into(&mut decoder, non_null_count, base, values)?;
                validity.extend_valid(non_null_count);
            }
            IntBulkDestination::Unsigned { values, validity } => {
                unpack_unsigned_into(&mut decoder, non_null_count, base, values)?;
                validity.extend_valid(non_null_count);
            }
        }
        decoder.finish()?;
        return Ok(true);
    }
    if non_null_count == row_count {
        let mut words = SELECTION_SCRATCH.with(std::cell::RefCell::take);
        range_words(&ranges.ranges, row_count, &mut words);
        let placed = decode_selected_into(&mut decoder, builder, &words, base, row_count);
        SELECTION_SCRATCH.with(|slot| *slot.borrow_mut() = words);
        if placed? {
            decoder.finish()?;
            return Ok(true);
        }
    }
    // Decoded into this thread's reused buffer: a fresh 128 KiB vector per
    // block faulted its pages in again on every block of a filtered scan.
    let mut normalized = UNPACK_SCRATCH.with(std::cell::RefCell::take);
    normalized.clear();
    unpack_into(&mut decoder, non_null_count, &mut normalized)?;
    decoder.finish()?;
    let placed = place_unpacked(
        builder,
        ranges,
        base,
        &normalized,
        row_count,
        non_null_count,
        null_bitmap,
    );
    UNPACK_SCRATCH.with(|slot| *slot.borrow_mut() = normalized);
    placed
}

/// A partly selected block with no NULLs, straight into a typed builder:
/// `words` hold one bit per block row, each 64-row group any bit selects
/// is unpacked into a stack buffer, and its selected values append from
/// there. Returns `false`, with nothing consumed or placed, when the builder
/// is not integer-typed or when the payload's widest value could leave the
/// destination type; the caller's row walk then raises the overflow for
/// exactly the rows it would have.
///
/// A filter that keeps rows scattered through a block hands it thousands of
/// one- and two-row ranges. Unpacking the whole block into a scratch vector
/// and copying range by range paid a call and a validity update per range,
/// and a max scan over every row to rule out overflow; the per-group loop
/// reads each value once, while the group is in cache.
fn decode_selected_into(
    decoder: &mut Decoder<'_>,
    builder: &mut ColumnBuilder,
    words: &[u64],
    base: i128,
    row_count: usize,
) -> Result<bool, String> {
    let ceiling = i128::from(packed_ceiling(packed_width(decoder)?));
    let Some(destination) = builder.int_bulk() else {
        return Ok(false);
    };
    let fits = match &destination {
        IntBulkDestination::Signed { .. } => {
            base >= i128::from(i64::MIN) && base + ceiling <= i128::from(i64::MAX)
        }
        IntBulkDestination::Unsigned { .. } => base >= 0 && base + ceiling <= i128::from(u64::MAX),
    };
    if !fits {
        return Ok(false);
    }
    if words.len() < row_count.div_ceil(64) {
        return Err("selection words are shorter than the block".to_owned());
    }
    // Counted from the bits, so ranges that touch or overlap count once.
    let selected = words.iter().map(|word| word.count_ones() as usize).sum();
    let outcome = match destination {
        IntBulkDestination::Signed { values, validity } => {
            #[allow(clippy::cast_possible_truncation)]
            let base = base as i64;
            values.reserve(selected);
            let placed = for_each_selected_group(decoder, row_count, words, |group, word| {
                let mut bits = word;
                while bits != 0 {
                    #[allow(clippy::cast_possible_wrap)]
                    values.push(base.wrapping_add(group[bits.trailing_zeros() as usize] as i64));
                    bits &= bits - 1;
                }
            });
            validity.extend_valid(selected);
            placed
        }
        IntBulkDestination::Unsigned { values, validity } => {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let base = base as u64;
            values.reserve(selected);
            let placed = for_each_selected_group(decoder, row_count, words, |group, word| {
                let mut bits = word;
                while bits != 0 {
                    values.push(base.wrapping_add(group[bits.trailing_zeros() as usize]));
                    bits &= bits - 1;
                }
            });
            validity.extend_valid(selected);
            placed
        }
    };
    outcome.map(|()| true)
}

/// `ranges` (block-relative, clamped to `row_count`) as one bit per row.
fn range_words(ranges: &[(usize, usize)], row_count: usize, words: &mut Vec<u64>) {
    words.clear();
    words.resize(row_count.div_ceil(64), 0);
    for &(lo, hi) in ranges {
        let hi = hi.min(row_count);
        let mut row = lo;
        while row < hi {
            let offset = row % 64;
            let take = (64 - offset).min(hi - row);
            words[row / 64] |= if take == 64 {
                u64::MAX
            } else {
                ((1_u64 << take) - 1) << offset
            };
            row += take;
        }
    }
}

thread_local! {
    /// Normalized values of the integer block a scan thread is placing.
    static UNPACK_SCRATCH: std::cell::RefCell<Vec<u64>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// One bit per row of the block a scan thread is placing selectively.
    static SELECTION_SCRATCH: std::cell::RefCell<Vec<u64>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Places an unpacked integer block's selected rows into the builder.
fn place_unpacked(
    builder: &mut ColumnBuilder,
    mut ranges: RangeCursor,
    base: i128,
    normalized: &[u64],
    row_count: usize,
    non_null_count: usize,
    null_bitmap: &[u8],
) -> Result<bool, String> {
    if non_null_count == row_count && extend_selected_ranges(builder, &ranges, base, normalized) {
        return Ok(true);
    }
    let is_null = |row: usize| null_bitmap[row / 8] & (1 << (row % 8)) != 0;
    let mut next = 0_usize;
    for row in 0..row_count {
        if is_null(row) {
            if ranges.contains(row) {
                builder.push(Cell::Null)?;
            }
            continue;
        }
        let normalized = *normalized
            .get(next)
            .ok_or("encoding produced too few values")?;
        next += 1;
        if ranges.contains(row) {
            let value = base
                .checked_add(i128::from(normalized))
                .ok_or_else(|| "bit-packed integer overflow".to_owned())?;
            builder.push_integer(value)?;
        }
    }
    if next != non_null_count {
        return Err("encoding produced too few values".to_owned());
    }
    Ok(true)
}

/// The selected ranges of a block with no nulls, copied range by range into
/// a typed builder. A filtered scan hands most blocks a partial selection,
/// and the row-at-a-time walk it replaces tested range membership, widened
/// to `i128` and dispatched on the builder for every row - about as long as
/// the decode itself on a range-filtered aggregate. Returns `false`, with
/// the builder untouched, when the builder is not integer-typed or when the
/// block's largest value could overflow the destination, so the per-row
/// walk still raises the overflow for exactly the rows it would have.
fn extend_selected_ranges(
    builder: &mut ColumnBuilder,
    ranges: &RangeCursor,
    base: i128,
    normalized: &[u64],
) -> bool {
    let rows = normalized.len();
    let top = normalized.iter().copied().max().unwrap_or(0);
    let selected = || {
        ranges.ranges.iter().filter_map(move |&(lo, hi)| {
            let (lo, hi) = (lo.min(rows), hi.min(rows));
            (lo < hi).then_some(lo..hi)
        })
    };
    match builder.int_bulk() {
        Some(IntBulkDestination::Signed { values, validity })
            if base >= i128::from(i64::MIN) && base + i128::from(top) <= i128::from(i64::MAX) =>
        {
            #[allow(clippy::cast_possible_truncation)]
            let base = base as i64;
            for range in selected() {
                validity.extend_valid(range.len());
                #[allow(clippy::cast_possible_wrap)]
                values.extend(
                    normalized[range]
                        .iter()
                        .map(|value| base.wrapping_add(*value as i64)),
                );
            }
            true
        }
        Some(IntBulkDestination::Unsigned { values, validity })
            if base >= 0 && base + i128::from(top) <= i128::from(u64::MAX) =>
        {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let base = base as u64;
            for range in selected() {
                validity.extend_valid(range.len());
                values.extend(
                    normalized[range]
                        .iter()
                        .map(|value| base.wrapping_add(*value)),
                );
            }
            true
        }
        _ => false,
    }
}

/// Delta blocks use the same typed destination as ordinary packed blocks,
/// rather than allocating normalized values, cells, then a typed copy.
fn decode_delta_payload_into(
    bytes: &[u8],
    logical_type: LogicalType,
    row_count: usize,
    non_null_count: usize,
    null_bitmap: &[u8],
    sink: IntSink<'_>,
) -> Result<(), String> {
    let IntSink {
        builder,
        mut ranges,
    } = sink;
    let mut decoder = Decoder::new(bytes);
    let first = decode_integer_base(&mut decoder, logical_type)?;
    if non_null_count == row_count
        && ranges.covers_all(row_count)
        && let Some(destination) = builder.int_bulk()
    {
        match destination {
            IntBulkDestination::Signed { values, validity } => {
                #[allow(clippy::cast_possible_wrap)]
                let step_signed = |current: i64, delta: u64| current.wrapping_add(delta as i64);
                unpack_delta_into(
                    &mut decoder,
                    non_null_count,
                    first,
                    logical_type,
                    values,
                    |value| {
                        i64::try_from(value).map_err(|_| "delta signed integer overflow".to_owned())
                    },
                    step_signed,
                )?;
                validity.extend_valid(non_null_count);
            }
            IntBulkDestination::Unsigned { values, validity } => {
                unpack_delta_into(
                    &mut decoder,
                    non_null_count,
                    first,
                    logical_type,
                    values,
                    |value| {
                        u64::try_from(value)
                            .map_err(|_| "delta unsigned integer overflow".to_owned())
                    },
                    u64::wrapping_add,
                )?;
                validity.extend_valid(non_null_count);
            }
        }
    } else {
        let mut row = 0;
        let is_null = |row: usize| null_bitmap[row / 8] & (1 << (row % 8)) != 0;
        unpack_delta_each(&mut decoder, non_null_count, first, logical_type, |value| {
            while row < row_count && is_null(row) {
                if ranges.contains(row) {
                    builder.push(Cell::Null)?;
                }
                row += 1;
            }
            if row >= row_count {
                return Err("encoding produced too many values".to_owned());
            }
            if ranges.contains(row) {
                builder.push_integer(value)?;
            }
            row += 1;
            Ok(())
        })?;
        while row < row_count {
            if !is_null(row) {
                return Err("encoding produced too few values".to_owned());
            }
            if ranges.contains(row) {
                builder.push(Cell::Null)?;
            }
            row += 1;
        }
    }
    decoder.finish()?;
    Ok(())
}

/// Ascending membership test over sorted, disjoint block-relative row
/// ranges; rows must be queried in ascending order.
struct RangeCursor {
    ranges: Vec<(usize, usize)>,
    index: usize,
    /// The selection as one bit per block row instead, when it came as a
    /// row mask; `ranges` is then empty until [`Self::settle`] fills it.
    words: Option<Vec<u64>>,
}

impl RangeCursor {
    fn new(ranges: Vec<(usize, usize)>) -> Self {
        Self {
            ranges,
            index: 0,
            words: None,
        }
    }

    /// A block's selection as one bit per row of its `rows`. A block it
    /// selects whole becomes the one full range, for the bulk paths.
    fn from_words(words: Vec<u64>, rows: usize) -> Self {
        if words_select_all(&words, rows) {
            return Self::new(vec![(0, rows)]);
        }
        Self {
            ranges: Vec::new(),
            index: 0,
            words: Some(words),
        }
    }

    /// Turns a word selection into ranges for the paths that walk ranges.
    fn settle(&mut self, rows: usize) {
        if let Some(words) = self.words.take() {
            self.ranges = word_runs(&words, rows)
                .into_iter()
                .map(|range| (range.start, range.end))
                .collect();
            self.index = 0;
        }
    }

    fn contains(&mut self, row: usize) -> bool {
        while self.index < self.ranges.len() && self.ranges[self.index].1 <= row {
            self.index += 1;
        }
        self.index < self.ranges.len() && self.ranges[self.index].0 <= row
    }

    /// Whether the cursor selects every row in `0..row_count` (the common
    /// full-block shape that unlocks bulk decode paths).
    fn covers_all(&self, row_count: usize) -> bool {
        self.ranges.first().is_some_and(|range| range.0 == 0)
            && self.ranges.last().is_some_and(|range| range.1 >= row_count)
            && self.ranges.windows(2).all(|pair| pair[0].1 >= pair[1].0)
    }
}

/// Whether `words` select every one of `rows` rows.
fn words_select_all(words: &[u64], rows: usize) -> bool {
    let whole = rows / 64;
    words.len() == rows.div_ceil(64)
        && words[..whole].iter().all(|word| *word == u64::MAX)
        && (rows.is_multiple_of(64) || words[whole] == (1_u64 << (rows % 64)) - 1)
}

/// The rows `words` select among the first `rows`, as ascending, disjoint,
/// maximal runs, found a word at a time.
pub(crate) fn word_runs(words: &[u64], rows: usize) -> Vec<std::ops::Range<usize>> {
    let mut runs: Vec<std::ops::Range<usize>> = Vec::new();
    let mut push = |start: usize, end: usize| match runs.last_mut() {
        Some(last) if last.end == start => last.end = end,
        _ => runs.push(start..end),
    };
    for (index, &word) in words.iter().enumerate() {
        let base = index * 64;
        if base >= rows {
            break;
        }
        if word == u64::MAX {
            push(base, base + 64);
            continue;
        }
        let mut bits = word;
        while bits != 0 {
            let start = bits.trailing_zeros() as usize;
            let length = (bits >> start).trailing_ones() as usize;
            push(base + start, base + start + length);
            bits = if start + length >= 64 {
                0
            } else {
                bits & (u64::MAX << (start + length))
            };
        }
    }
    while let Some(last) = runs.last_mut() {
        if last.start >= rows {
            runs.pop();
            continue;
        }
        last.end = last.end.min(rows);
        break;
    }
    runs
}

/// Bits `start..end` of the row mask `words`, as words of their own with
/// bit 0 standing for row `start`; bits past `end` are clear.
fn window_words(words: &[u64], start: usize, end: usize) -> Vec<u64> {
    let rows = end.saturating_sub(start);
    let first = start / 64;
    let shift = start % 64;
    let mut window: Vec<u64> = (0..rows.div_ceil(64))
        .map(|index| {
            let low = words.get(first + index).copied().unwrap_or(0) >> shift;
            let high = if shift == 0 {
                0
            } else {
                words.get(first + index + 1).copied().unwrap_or(0) << (64 - shift)
            };
            low | high
        })
        .collect();
    if !rows.is_multiple_of(64)
        && let Some(last) = window.last_mut()
    {
        *last &= (1_u64 << (rows % 64)) - 1;
    }
    window
}

#[allow(clippy::too_many_lines)]
fn read_block_if<F>(
    path: &Path,
    decoder: &mut Decoder<'_>,
    logical_type: LogicalType,
    format_version: u8,
    should_decode: F,
) -> Result<BlockRead, StoreError>
where
    F: FnOnce(&[u8], &[u8]) -> Result<bool, StoreError>,
{
    read_block_if_with_budget(
        path,
        decoder,
        logical_type,
        format_version,
        None,
        should_decode,
        None,
        None,
    )
}

fn read_block_if_bounded<F>(
    path: &Path,
    decoder: &mut Decoder<'_>,
    logical_type: LogicalType,
    format_version: u8,
    memory: &ScanMemoryBudget<'_>,
    should_decode: F,
) -> Result<BlockRead, StoreError>
where
    F: FnOnce(&[u8], &[u8]) -> Result<bool, StoreError>,
{
    read_block_if_with_budget(
        path,
        decoder,
        logical_type,
        format_version,
        Some(memory),
        should_decode,
        None,
        None,
    )
}

/// Passes over one block the caller has already decided not to decode.
/// Only the block's length prefix and the row count that opens every
/// payload are read; the payload and its checksum are skipped with a seek,
/// so a column the scan does not need costs a few bytes per block rather
/// than its full width. Block checksums cover what a scan decodes; a
/// skipped payload is verified when a scan that needs it reads it.
fn skip_file_block(path: &Path, decoder: &mut FileDecoder) -> Result<BlockRead, StoreError> {
    let block_offset = decoder.decode_position();
    let payload_length = decoder
        .u32()
        .map_err(|reason| corrupt_here(path, decoder, reason))? as usize;
    if payload_length < 4 {
        return Err(corrupt(
            path,
            block_offset,
            "block payload shorter than its row count",
        ));
    }
    let row_count = decoder
        .u32()
        .map_err(|reason| corrupt_here(path, decoder, reason))? as usize;
    // The rest of the payload, then the 8-byte checksum.
    decoder
        .skip(payload_length - 4 + 8)
        .map_err(|reason| corrupt_here(path, decoder, reason))?;
    Ok(BlockRead {
        row_count,
        cells: None,
        reserved_bytes: 0,
        decompressed_bytes: 0,
    })
}

fn read_file_block_if_bounded<F>(
    path: &Path,
    decoder: &mut FileDecoder,
    logical_type: LogicalType,
    memory: &ScanMemoryBudget<'_>,
    should_decode: F,
) -> Result<BlockRead, StoreError>
where
    F: FnOnce(&[u8], &[u8]) -> Result<bool, StoreError>,
{
    let format_version = decoder
        .format_version()
        .map_err(|reason| corrupt_here(path, decoder, reason))?;
    let block_offset = decoder.decode_position();
    let payload_length = decoder
        .u32()
        .map_err(|reason| corrupt_here(path, decoder, reason))? as usize;
    let encoded_length = payload_length.saturating_add(12);
    let _encoded_memory = memory.reserve_temporary(encoded_length)?;
    let mut encoded = ScratchBuffer::take(&READ_SCRATCH, encoded_length);
    encoded.extend_from_slice(
        &u32::try_from(payload_length)
            .map_err(|_| StoreError::FormatLimit("block payload exceeds u32::MAX".into()))?
            .to_le_bytes(),
    );
    decoder
        .read_appending(payload_length, &mut encoded)
        .map_err(|reason| corrupt_here(path, decoder, reason))?;
    encoded.extend_from_slice(
        &decoder
            .u64()
            .map_err(|reason| corrupt_here(path, decoder, reason))?
            .to_le_bytes(),
    );
    let mut block_decoder = Decoder::with_base_offset(&encoded, block_offset);
    read_block_if_bounded(
        path,
        &mut block_decoder,
        logical_type,
        format_version,
        memory,
        should_decode,
    )
}

/// Reads one string block from the segment file straight into a column
/// builder's arena (see [`Utf8Sink`]), bypassing per-cell decode.
fn read_file_block_utf8_into(
    path: &Path,
    decoder: &mut FileDecoder,
    memory: &ScanMemoryBudget<'_>,
    mut sink: Utf8Sink<'_>,
    block_rows: usize,
) -> Result<BlockRead, StoreError> {
    let format_version = decoder
        .format_version()
        .map_err(|reason| corrupt_here(path, decoder, reason))?;
    let block_offset = decoder.decode_position();
    let payload_length = decoder
        .u32()
        .map_err(|reason| corrupt_here(path, decoder, reason))? as usize;
    // A sparse selection of a framed block reads only the frames it needs.
    if format_version >= FRAMED_BLOCK_VERSION
        && !sink.ranges.covers_all(block_rows)
        && let Some(block) = read_file_framed_utf8_rows(
            path,
            decoder,
            block_offset,
            payload_length,
            memory,
            &mut sink,
        )?
    {
        return Ok(block);
    }
    let encoded_length = payload_length.saturating_add(12);
    let _encoded_memory = memory.reserve_temporary(encoded_length)?;
    let mut encoded = ScratchBuffer::take(&READ_SCRATCH, encoded_length);
    encoded.extend_from_slice(
        &u32::try_from(payload_length)
            .map_err(|_| StoreError::FormatLimit("block payload exceeds u32::MAX".into()))?
            .to_le_bytes(),
    );
    decoder
        .read_appending(payload_length, &mut encoded)
        .map_err(|reason| corrupt_here(path, decoder, reason))?;
    encoded.extend_from_slice(
        &decoder
            .u64()
            .map_err(|reason| corrupt_here(path, decoder, reason))?
            .to_le_bytes(),
    );
    let mut block_decoder = Decoder::with_base_offset(&encoded, block_offset);
    read_block_if_with_budget(
        path,
        &mut block_decoder,
        LogicalType::Utf8,
        format_version,
        Some(memory),
        |_, _| Ok(true),
        Some(sink),
        None,
    )
}

/// Set bits of a block's null bitmap among its first `row_count` rows.
///
/// Eight bytes at a time: the build targets baseline x86-64, which has no
/// population-count instruction, so each count is a dozen arithmetic steps
/// whether it covers one byte or eight. Counted a byte at a time, this
/// check cost about a twentieth of a filtered scan's CPU. Bits past
/// `row_count` in the trailing byte are masked off, so a corrupt file
/// cannot hide a set bit there that the per-row walk would refuse.
fn covered_null_count(null_bitmap: &[u8], row_count: usize) -> usize {
    let whole = (row_count / 8).min(null_bitmap.len());
    let (full, rest) = null_bitmap.split_at(whole);
    let mut count = 0_usize;
    let mut words = full.chunks_exact(8);
    for word in &mut words {
        let word = u64::from_le_bytes([
            word[0], word[1], word[2], word[3], word[4], word[5], word[6], word[7],
        ]);
        count += word.count_ones() as usize;
    }
    count += words
        .remainder()
        .iter()
        .map(|bits| bits.count_ones() as usize)
        .sum::<usize>();
    let covered = row_count - whole * 8;
    if covered > 0
        && let Some(bits) = rest.first()
    {
        let mask = if covered >= 8 {
            u8::MAX
        } else {
            (1_u8 << covered) - 1
        };
        count += (bits & mask).count_ones() as usize;
    }
    count
}

/// The bitmap of a block that has no NULL, for as many rows as a block may
/// have and still omit its own.
static NO_NULLS: [u8; 8192] = [0; 8192];

/// A block's null bitmap as its readers index it. From format version 7 a
/// block with no NULL stores an empty one, which stands for all rows
/// present; anything else is returned as stored, for the length check.
fn present_null_bitmap(stored: &[u8], row_count: usize, format_version: u8) -> &[u8] {
    let length = row_count.div_ceil(8);
    if stored.is_empty() && format_version >= NARROW_DICTIONARY_VERSION && length <= NO_NULLS.len()
    {
        &NO_NULLS[..length]
    } else {
        stored
    }
}

/// One stored block, parsed and checked against its checksum; its values
/// are still compressed.
struct ParsedBlock<'a> {
    row_count: usize,
    null_bitmap: &'a [u8],
    null_count: usize,
    encoding: Encoding,
    compression: Compression,
    uncompressed_length: usize,
    compressed: &'a [u8],
    /// File offset of `compressed`, for reporting damage.
    compressed_offset: usize,
    minimum: &'a [u8],
    maximum: &'a [u8],
}

#[allow(clippy::too_many_lines)]
fn parse_block<'a>(
    path: &Path,
    decoder: &mut Decoder<'a>,
    format_version: u8,
) -> Result<ParsedBlock<'a>, StoreError> {
    let block_offset = decoder.position();
    let payload = decoder
        .bytes()
        .map_err(|reason| corrupt_here(path, decoder, reason))?;
    let expected_checksum = decoder
        .u64()
        .map_err(|reason| corrupt_here(path, decoder, reason))?;
    if xxh3_64(payload) != expected_checksum {
        return Err(corrupt(path, block_offset, "block checksum mismatch"));
    }
    let mut block = Decoder::new(payload);
    let row_count = block
        .u32()
        .map_err(|reason| corrupt(path, block_offset + block.position(), reason))?
        as usize;
    let null_bitmap = block
        .bytes()
        .map_err(|reason| corrupt(path, block_offset + block.position(), reason))?;
    let omitted_nulls = null_bitmap.is_empty();
    let null_bitmap = present_null_bitmap(null_bitmap, row_count, format_version);
    if null_bitmap.len() != row_count.div_ceil(8) {
        return Err(corrupt(
            path,
            block_offset + block.position(),
            "invalid null bitmap length",
        ));
    }
    let encoding = Encoding::decode(
        block
            .u8()
            .map_err(|reason| corrupt(path, block_offset + block.position(), reason))?,
    )
    .map_err(|reason| corrupt(path, block_offset + block.position(), reason))?;
    let compression = Compression::decode(
        block
            .u8()
            .map_err(|reason| corrupt(path, block_offset + block.position(), reason))?,
        format_version,
    )
    .map_err(|reason| corrupt(path, block_offset + block.position(), reason))?;
    let uncompressed_length = block
        .u32()
        .map_err(|reason| corrupt(path, block_offset + block.position(), reason))?
        as usize;
    let compressed_offset = block_offset + block.position();
    let compressed = block
        .bytes()
        .map_err(|reason| corrupt(path, block_offset + block.position(), reason))?;
    if compression == Compression::None && compressed.len() != uncompressed_length {
        return Err(corrupt(
            path,
            compressed_offset,
            format!(
                "raw block length is {}, expected {uncompressed_length}",
                compressed.len()
            ),
        ));
    }

    let declared_nulls = block
        .u32()
        .map_err(|reason| corrupt(path, block_offset + block.position(), reason))?
        as usize;
    let minimum = block
        .bytes()
        .map_err(|reason| corrupt(path, block_offset + block.position(), reason))?;
    let maximum = block
        .bytes()
        .map_err(|reason| corrupt(path, block_offset + block.position(), reason))?;
    let hll = block
        .bytes()
        .map_err(|reason| corrupt(path, block_offset + block.position(), reason))?;
    if hll.len() != 64 {
        return Err(corrupt(
            path,
            block_offset + block.position(),
            "invalid HLL register count",
        ));
    }
    block
        .finish()
        .map_err(|reason| corrupt(path, block_offset, reason))?;

    // Popcount per byte rather than a test per row. This runs for every
    // block of every column of every scan, including blocks the predicate
    // is about to skip, so a bit-at-a-time walk here costs more than the
    // decoding it guards. The trailing byte is masked to the bits the row
    // count actually covers: without that, a corrupt file could hide a set
    // bit past the end that the per-row walk would have refused to count.
    let actual_nulls = if omitted_nulls {
        #[cfg(test)]
        OMITTED_NULL_BLOCKS.with(|count| count.set(count.get() + 1));
        0
    } else {
        covered_null_count(null_bitmap, row_count)
    };
    if actual_nulls != declared_nulls {
        return Err(corrupt(path, block_offset, "null count mismatch"));
    }
    Ok(ParsedBlock {
        row_count,
        null_bitmap,
        null_count: actual_nulls,
        encoding,
        compression,
        uncompressed_length,
        compressed,
        compressed_offset,
        minimum,
        maximum,
    })
}

/// A block's values as they are decoded from: decompressed, still encoded.
struct PayloadView<'a> {
    row_count: usize,
    null_bitmap: &'a [u8],
    null_count: usize,
    encoding: Encoding,
    bytes: &'a [u8],
}

#[allow(clippy::too_many_arguments)]
fn read_block_if_with_budget<F>(
    path: &Path,
    decoder: &mut Decoder<'_>,
    logical_type: LogicalType,
    format_version: u8,
    memory: Option<&ScanMemoryBudget<'_>>,
    should_decode: F,
    utf8_sink: Option<Utf8Sink<'_>>,
    int_sink: Option<IntSink<'_>>,
) -> Result<BlockRead, StoreError>
where
    F: FnOnce(&[u8], &[u8]) -> Result<bool, StoreError>,
{
    let parsed = parse_block(path, decoder, format_version)?;
    if !should_decode(parsed.minimum, parsed.maximum)? {
        return Ok(BlockRead {
            row_count: parsed.row_count,
            cells: None,
            reserved_bytes: 0,
            decompressed_bytes: 0,
        });
    }
    decode_parsed_block(
        path,
        &parsed,
        logical_type,
        memory,
        utf8_sink,
        int_sink,
        None,
    )
}

/// Decompresses a parsed block and decodes it. `keep`, when given, receives
/// the decompressed payload of a compressed block for the block cache; a
/// raw block is never kept.
fn decode_parsed_block(
    path: &Path,
    parsed: &ParsedBlock<'_>,
    logical_type: LogicalType,
    memory: Option<&ScanMemoryBudget<'_>>,
    utf8_sink: Option<Utf8Sink<'_>>,
    int_sink: Option<IntSink<'_>>,
    keep: Option<&mut Option<block_cache::CachedPayload>>,
) -> Result<BlockRead, StoreError> {
    let ParsedBlock {
        compression,
        compressed,
        compressed_offset,
        uncompressed_length,
        ..
    } = *parsed;
    let _uncompressed_memory = memory
        .map(|memory| memory.reserve_temporary(uncompressed_length))
        .transpose()?;
    // A raw payload decodes in place: its length was checked against the
    // declared one above. A compressed one decompresses into this thread's
    // reused buffer; a fresh zeroed allocation per block had the allocator
    // returning and refaulting pages on every block of a scan.
    // A payload the cache is to keep decompresses into a buffer of its own,
    // which the cache then takes: nothing is copied to hold it.
    if let Some(keep) = keep
        && compression != Compression::None
    {
        let mut owned = Vec::new();
        decompress_block_into(compression, compressed, uncompressed_length, &mut owned)
            .map_err(|reason| corrupt(path, compressed_offset, reason))?;
        let read = decode_block_payload(
            path,
            compressed_offset,
            &PayloadView {
                row_count: parsed.row_count,
                null_bitmap: parsed.null_bitmap,
                null_count: parsed.null_count,
                encoding: parsed.encoding,
                bytes: &owned,
            },
            logical_type,
            memory,
            utf8_sink,
            int_sink,
        )?;
        *keep = Some(block_cache::CachedPayload {
            row_count: parsed.row_count,
            null_bitmap: parsed.null_bitmap.to_vec(),
            null_count: parsed.null_count,
            encoding: parsed.encoding,
            bytes: owned,
        });
        return Ok(read);
    }
    let mut scratch = None;
    let uncompressed: &[u8] = if compression == Compression::None {
        compressed
    } else {
        let buffer = scratch.insert(ScratchBuffer::take(
            &DECOMPRESS_SCRATCH,
            uncompressed_length,
        ));
        decompress_block_into(compression, compressed, uncompressed_length, buffer)
            .map_err(|reason| corrupt(path, compressed_offset, reason))?;
        buffer
    };
    decode_block_payload(
        path,
        compressed_offset,
        &PayloadView {
            row_count: parsed.row_count,
            null_bitmap: parsed.null_bitmap,
            null_count: parsed.null_count,
            encoding: parsed.encoding,
            bytes: uncompressed,
        },
        logical_type,
        memory,
        utf8_sink,
        int_sink,
    )
}

/// Decodes a block's decompressed payload into the sink given, or into
/// cells. `compressed_offset` places a report of damage in the file.
#[allow(clippy::too_many_lines)]
fn decode_block_payload(
    path: &Path,
    compressed_offset: usize,
    payload: &PayloadView<'_>,
    logical_type: LogicalType,
    memory: Option<&ScanMemoryBudget<'_>>,
    utf8_sink: Option<Utf8Sink<'_>>,
    int_sink: Option<IntSink<'_>>,
) -> Result<BlockRead, StoreError> {
    let PayloadView {
        row_count,
        null_bitmap,
        null_count: actual_nulls,
        encoding,
        bytes: uncompressed,
    } = *payload;
    let uncompressed_length = uncompressed.len();
    let non_null_count = row_count - actual_nulls;
    if let Some(sink) = utf8_sink {
        decode_utf8_payload_into(
            uncompressed,
            encoding,
            row_count,
            non_null_count,
            null_bitmap,
            sink,
        )
        .map_err(|reason| corrupt(path, compressed_offset, reason))?;
        return Ok(BlockRead {
            row_count,
            cells: None,
            reserved_bytes: 0,
            decompressed_bytes: uncompressed_length,
        });
    }
    if let Some(sink) = int_sink
        && decode_int_payload_into(
            uncompressed,
            logical_type,
            encoding,
            row_count,
            non_null_count,
            null_bitmap,
            sink,
        )
        .map_err(|reason| corrupt(path, compressed_offset, reason))?
    {
        return Ok(BlockRead {
            row_count,
            cells: None,
            reserved_bytes: 0,
            decompressed_bytes: uncompressed_length,
        });
    }
    let decoded_heap =
        decoded_heap_upper_bound(uncompressed, logical_type, encoding, non_null_count)
            .map_err(|reason| corrupt(path, compressed_offset, reason))?;
    let _decode_memory = memory
        .map(|memory| {
            memory.reserve_temporary(
                uncompressed_length
                    .saturating_add(non_null_count.saturating_mul(
                        std::mem::size_of::<Cell>().saturating_add(std::mem::size_of::<u64>()),
                    ))
                    .saturating_add(row_count.saturating_mul(std::mem::size_of::<Cell>()))
                    .saturating_add(decoded_heap),
            )
        })
        .transpose()?;
    let reserved_bytes =
        decoded_heap.saturating_add(row_count.saturating_mul(std::mem::size_of::<Cell>()));
    if let Some(memory) = memory {
        memory.reserve(reserved_bytes)?;
    }
    let decoded_values = decode_payload(uncompressed, logical_type, encoding, non_null_count)
        .map_err(|reason| corrupt(path, compressed_offset, reason))?;
    // A block with no nulls decodes straight into its final shape. The
    // splice below exists to interleave `Cell::Null`, and doing it anyway
    // costs a second `Vec<Cell>` allocation plus a full move of every value
    // — per block, per column, on every scan. Non-nullable columns are the
    // common case, so this is the difference between one allocation and two
    // for most of the data an engine reads.
    if actual_nulls == 0 {
        if decoded_values.len() != row_count {
            return Err(corrupt(
                path,
                compressed_offset,
                "encoding produced the wrong value count",
            ));
        }
        return Ok(BlockRead {
            row_count,
            cells: Some(decoded_values),
            reserved_bytes: memory.map_or(0, |_| reserved_bytes),
            decompressed_bytes: uncompressed_length,
        });
    }
    let mut decoded_values = decoded_values.into_iter();
    let mut cells = Vec::with_capacity(row_count);
    for index in 0..row_count {
        if null_bitmap[index / 8] & (1 << (index % 8)) != 0 {
            cells.push(Cell::Null);
        } else {
            cells.push(decoded_values.next().ok_or_else(|| {
                corrupt(path, compressed_offset, "encoding produced too few values")
            })?);
        }
    }
    if decoded_values.next().is_some() {
        return Err(corrupt(
            path,
            compressed_offset,
            "encoding produced too many values",
        ));
    }
    Ok(BlockRead {
        row_count,
        cells: Some(cells),
        reserved_bytes: memory.map_or(0, |_| reserved_bytes),
        decompressed_bytes: uncompressed_length,
    })
}

/// Reads the selected rows of a framed plain text block straight from the
/// file: the block head, the frame directory and the frames holding a
/// selected value, each checked against its own digest, and nothing else.
/// Rows are walked once in order; a frame stays loaded while consecutive
/// selected values fall in it, and the value cursor inside it only moves
/// forward. Returns `None`, with the decoder just past the block's length,
/// for any other block.
#[allow(clippy::too_many_lines)]
fn read_file_framed_utf8_rows(
    path: &Path,
    decoder: &mut FileDecoder,
    block_offset: usize,
    payload_length: usize,
    memory: &ScanMemoryBudget<'_>,
    sink: &mut Utf8Sink<'_>,
) -> Result<Option<BlockRead>, StoreError> {
    let mut head = Vec::new();
    let row_count = decoder
        .u32()
        .map_err(|reason| corrupt_here(path, decoder, reason))?;
    head.extend_from_slice(&row_count.to_le_bytes());
    let row_count = row_count as usize;
    let bitmap_length = decoder
        .u32()
        .map_err(|reason| corrupt_here(path, decoder, reason))?;
    let omitted = bitmap_length == 0
        && row_count.div_ceil(8) <= NO_NULLS.len()
        && decoder
            .format_version()
            .is_ok_and(|version| version >= NARROW_DICTIONARY_VERSION);
    if !omitted && bitmap_length as usize != row_count.div_ceil(8) {
        return Err(corrupt_here(path, decoder, "invalid null bitmap length"));
    }
    head.extend_from_slice(&bitmap_length.to_le_bytes());
    let bitmap_start = head.len();
    head.resize(bitmap_start + bitmap_length as usize, 0);
    decoder
        .read_exact(&mut head[bitmap_start..])
        .map_err(|reason| corrupt_here(path, decoder, reason))?;
    let mut tags = [0_u8; 6];
    decoder
        .read_exact(&mut tags)
        .map_err(|reason| corrupt_here(path, decoder, reason))?;
    head.extend_from_slice(&tags);
    if tags[0] != Encoding::Plain as u8 || tags[1] != Compression::Framed as u8 {
        decoder
            .seek_to(block_offset + 4)
            .map_err(|reason| corrupt_here(path, decoder, reason))?;
        return Ok(None);
    }
    let uncompressed_length = u32::from_le_bytes([tags[2], tags[3], tags[4], tags[5]]) as usize;
    let stored_total = decoder
        .u32()
        .map_err(|reason| corrupt_here(path, decoder, reason))? as usize;
    let frame_count = decoder
        .u32()
        .map_err(|reason| corrupt_here(path, decoder, reason))?;
    let directory_length = (frame_count as usize)
        .checked_mul(FRAME_ENTRY_BYTES)
        .and_then(|length| length.checked_add(4))
        .filter(|length| length.saturating_add(8) <= stored_total)
        .ok_or_else(|| corrupt_here(path, decoder, "frame directory exceeds its block"))?;
    let mut directory = Vec::with_capacity(directory_length);
    directory.extend_from_slice(&frame_count.to_le_bytes());
    directory.resize(directory_length, 0);
    decoder
        .read_exact(&mut directory[4..])
        .map_err(|reason| corrupt_here(path, decoder, reason))?;
    let digest = decoder
        .u64()
        .map_err(|reason| corrupt_here(path, decoder, reason))?;
    if framed_head_digest(&head, &directory) != digest {
        return Err(corrupt(
            path,
            block_offset,
            "framed block head checksum mismatch",
        ));
    }
    let entries = parse_frame_directory(&directory, uncompressed_length)
        .map_err(|reason| corrupt(path, block_offset, reason))?;
    let data_start = decoder.decode_position();
    let stored = entries
        .last()
        .map_or(0, |entry| entry.stored_offset + entry.stored_length);
    if stored + directory_length + 8 != stored_total {
        return Err(corrupt(
            path,
            block_offset,
            "frames do not fill their block",
        ));
    }
    let null_bitmap = if omitted {
        &NO_NULLS[..row_count.div_ceil(8)]
    } else {
        &head[bitmap_start..bitmap_start + bitmap_length as usize]
    };
    let is_null = |row: usize| null_bitmap[row / 8] & (1 << (row % 8)) != 0;
    let non_null_count = (0..row_count).filter(|row| !is_null(*row)).count();
    if entries.last().map_or(0, encoding::FrameEntry::end_value) != non_null_count {
        return Err(corrupt(
            path,
            block_offset,
            "frames hold a value count other than the block's",
        ));
    }
    let widest = entries
        .iter()
        .map(|entry| entry.uncompressed_length + entry.stored_length)
        .max()
        .unwrap_or(0);
    let _frame_memory = memory.reserve_temporary(widest)?;
    sink.builder.degrade_dictionary();
    let row_end = sink
        .ranges
        .ranges
        .last()
        .map_or(0, |range| range.1)
        .min(row_count);
    // The loaded frame's index and bytes, the byte offset of its next
    // unread value and that value's ordinal.
    let mut loaded: Option<(usize, Vec<u8>)> = None;
    let mut decompressed = 0_usize;
    let mut cursor = 0_usize;
    let mut cursor_value = 0_usize;
    let mut ordinal = 0_usize;
    for row in 0..row_end {
        let row_is_null = is_null(row);
        if sink.ranges.contains(row) {
            if row_is_null {
                sink.builder
                    .push(Cell::Null)
                    .map_err(|reason| corrupt(path, block_offset, reason))?;
            } else {
                let frame_index = entries.partition_point(|entry| entry.end_value() <= ordinal);
                let entry = &entries[frame_index];
                if loaded
                    .as_ref()
                    .is_none_or(|(index, _)| *index != frame_index)
                {
                    decoder
                        .seek_to(data_start + entry.stored_offset)
                        .map_err(|reason| corrupt_here(path, decoder, reason))?;
                    let stored = decoder
                        .raw(entry.stored_length)
                        .map_err(|reason| corrupt_here(path, decoder, reason))?;
                    if xxh3_64(&stored) != entry.checksum {
                        return Err(corrupt(
                            path,
                            data_start + entry.stored_offset,
                            "frame checksum mismatch",
                        ));
                    }
                    let bytes = decompress_frame(entry, &stored).map_err(|reason| {
                        corrupt(path, data_start + entry.stored_offset, reason)
                    })?;
                    decompressed = decompressed.saturating_add(bytes.len());
                    loaded = Some((frame_index, bytes));
                    cursor = 0;
                    cursor_value = entry.first_value;
                }
                let (_, bytes) = loaded.as_ref().expect("a frame was just loaded");
                let mut values = Decoder::new(bytes.get(cursor..).unwrap_or_default());
                let value = (|| {
                    for _ in cursor_value..ordinal {
                        values.bytes()?;
                    }
                    let value = values.bytes()?;
                    std::str::from_utf8(value)
                        .map_err(|_| "invalid UTF-8 block value".to_owned())?;
                    Ok::<_, String>(value)
                })()
                .map_err(|reason| corrupt(path, data_start + entry.stored_offset, reason))?;
                cursor += values.position();
                cursor_value = ordinal + 1;
                sink.builder
                    .push_utf8(value)
                    .map_err(|reason| corrupt(path, block_offset, reason))?;
            }
        }
        if !row_is_null {
            ordinal += 1;
        }
    }
    decoder
        .seek_to(block_offset + 4 + payload_length + 8)
        .map_err(|reason| corrupt_here(path, decoder, reason))?;
    Ok(Some(BlockRead {
        row_count,
        cells: None,
        reserved_bytes: 0,
        decompressed_bytes: decompressed,
    }))
}

/// Decodes one string block payload straight into a column builder's arena.
/// Values are UTF-8-validated once per distinct payload (per cell for Plain,
/// per entry for `Dictionary`, per run for `RunLength`) — never cloned per row.
#[allow(clippy::too_many_lines)]
fn decode_utf8_payload_into(
    bytes: &[u8],
    encoding: Encoding,
    row_count: usize,
    non_null_count: usize,
    null_bitmap: &[u8],
    sink: Utf8Sink<'_>,
) -> Result<(), String> {
    let Utf8Sink {
        builder,
        mut ranges,
    } = sink;
    let mut decoder = Decoder::new(bytes);
    let is_null = |row: usize| null_bitmap[row / 8] & (1 << (row % 8)) != 0;
    let validate = |value: &[u8]| {
        std::str::from_utf8(value)
            .map(|_| ())
            .map_err(|_| "invalid UTF-8 block value".to_owned())
    };
    let mut produced = 0_usize;
    match encoding {
        Encoding::Plain => {
            builder.degrade_dictionary();
            for row in 0..row_count {
                let in_range = ranges.contains(row);
                if is_null(row) {
                    if in_range {
                        builder.push(Cell::Null)?;
                    }
                    continue;
                }
                let value = decoder.bytes()?;
                produced += 1;
                if in_range {
                    validate(value)?;
                    builder.push_utf8(value)?;
                }
            }
        }
        Encoding::Dictionary | Encoding::NarrowDictionary => {
            let dictionary_count = decoder.u32()? as usize;
            let mut entries = Vec::with_capacity(dictionary_count);
            for _ in 0..dictionary_count {
                let entry = decoder.bytes()?;
                validate(entry)?;
                entries.push(entry);
            }
            let width = if encoding == Encoding::NarrowDictionary {
                encoding::dictionary_index_width(&mut decoder)?
            } else {
                4
            };
            // Code fast path: rows land as u32 codes into the chunk
            // dictionary; a 5-value column never materializes its strings.
            let translation = builder.begin_dictionary_block(&entries);
            // Bulk fast path (the Q2 profile's per-row Decoder::u32 +
            // push_code overhead): no nulls and a full-range cursor —
            // block codes translate to chunk codes during the copy
            // (bounds-checked by the translation lookup itself).
            if non_null_count == row_count
                && ranges.covers_all(row_count)
                && let Some(translation) = translation.as_deref()
            {
                let raw = decoder.take(row_count * width)?;
                builder.push_codes_bulk(raw, width, translation)?;
                produced = row_count;
            } else {
                for row in 0..row_count {
                    let in_range = ranges.contains(row);
                    if is_null(row) {
                        if in_range {
                            match &translation {
                                Some(_) => builder.push_null_code()?,
                                None => builder.push(Cell::Null)?,
                            }
                        }
                        continue;
                    }
                    let index = encoding::dictionary_index(&mut decoder, width)?;
                    if index >= entries.len() {
                        return Err(format!("dictionary index {index} is out of bounds"));
                    }
                    produced += 1;
                    if in_range {
                        match &translation {
                            Some(translation) => builder.push_code(translation[index])?,
                            None => builder.push_utf8(entries[index])?,
                        }
                    }
                }
            }
        }
        Encoding::RunLength => {
            // A run is one value repeated: a column still in codes takes it
            // as one more dictionary entry, where turning the whole chunk
            // back into a string per row cost every block before it too.
            let coded = builder.begin_dictionary_block(&[]).is_some();
            if !coded {
                builder.degrade_dictionary();
            }
            let run_count = decoder.u32()? as usize;
            let mut runs_read = 0_usize;
            let mut run_remaining = 0_usize;
            let mut run_value: &[u8] = &[];
            let mut run_code = 0_u32;
            for row in 0..row_count {
                let in_range = ranges.contains(row);
                if is_null(row) {
                    if in_range {
                        if coded {
                            builder.push_null_code()?;
                        } else {
                            builder.push(Cell::Null)?;
                        }
                    }
                    continue;
                }
                if run_remaining == 0 {
                    if runs_read == run_count {
                        return Err("run lengths produce too few values".to_owned());
                    }
                    run_remaining = decoder.u32()? as usize;
                    if run_remaining == 0 {
                        return Err("run length must be non-zero".to_owned());
                    }
                    run_value = decoder.bytes()?;
                    validate(run_value)?;
                    runs_read += 1;
                    if coded {
                        run_code = builder
                            .begin_dictionary_block(&[run_value])
                            .and_then(|translation| translation.first().copied())
                            .ok_or("run value in a non-dictionary column")?;
                    }
                }
                run_remaining -= 1;
                produced += 1;
                if in_range {
                    if coded {
                        builder.push_code(run_code)?;
                    } else {
                        builder.push_utf8(run_value)?;
                    }
                }
            }
            if run_remaining != 0 || runs_read != run_count {
                return Err("run lengths exceed block value count".to_owned());
            }
        }
        Encoding::BitPacked | Encoding::DeltaBitPacked => {
            return Err("string block uses an integer encoding".to_owned());
        }
    }
    if produced != non_null_count {
        return Err(format!(
            "encoding produced {produced} values, expected {non_null_count}"
        ));
    }
    decoder.finish()?;
    Ok(())
}

#[derive(Clone, Eq, Hash, PartialEq)]
enum Cell {
    Null,
    Boolean(bool),
    Int64(i64),
    UInt64(u64),
    Float64(u64),
    Utf8(String),
    Binary(Vec<u8>),
    Key(PrimaryKey),
}

impl Cell {
    fn heap_bytes(&self) -> usize {
        match self {
            Self::Utf8(value) => value.len(),
            Self::Binary(value) => value.len(),
            Self::Key(value) => value
                .parts()
                .len()
                .saturating_mul(std::mem::size_of::<pintail_types::KeyPart>())
                .saturating_add(value.heap_bytes()),
            Self::Null | Self::Boolean(_) | Self::Int64(_) | Self::UInt64(_) | Self::Float64(_) => {
                0
            }
        }
    }

    fn to_value(&self) -> Value {
        match self {
            Self::Null => Value::Null,
            Self::Boolean(value) => Value::Boolean(*value),
            Self::Int64(value) => Value::Int64(*value),
            Self::UInt64(value) => Value::UInt64(*value),
            Self::Float64(bits) => {
                Value::Float64(pintail_types::Float64::new(f64::from_bits(*bits)))
            }
            Self::Utf8(value) => Value::Utf8(value.clone()),
            Self::Binary(value) => Value::Binary(value.clone()),
            Self::Key(_) => unreachable!("primary keys are not user values"),
        }
    }

    fn into_value(self) -> Value {
        match self {
            Self::Null => Value::Null,
            Self::Boolean(value) => Value::Boolean(value),
            Self::Int64(value) => Value::Int64(value),
            Self::UInt64(value) => Value::UInt64(value),
            Self::Float64(bits) => {
                Value::Float64(pintail_types::Float64::new(f64::from_bits(bits)))
            }
            Self::Utf8(value) => Value::Utf8(value),
            Self::Binary(value) => Value::Binary(value),
            Self::Key(_) => unreachable!("primary keys are not user values"),
        }
    }

    fn stat_bytes(&self) -> Result<Vec<u8>, StoreError> {
        let mut encoder = Encoder::new();
        encode_cell(&mut encoder, self)?;
        Ok(encoder.finish())
    }
}

/// The cell every row of a segment written before `column` existed reads
/// for it: the column's fill when it was added with a default, NULL
/// otherwise. Text stays text; a row read this way is a value, not storage.
fn absent_cell(column: &pintail_types::Column) -> Cell {
    match column.absent_fill() {
        None | Some(Value::Null) => Cell::Null,
        Some(Value::Boolean(value)) => Cell::Boolean(*value),
        Some(Value::Int64(value)) => Cell::Int64(*value),
        Some(Value::UInt64(value)) => Cell::UInt64(*value),
        Some(Value::Float64(value)) => Cell::Float64(value.to_bits()),
        Some(Value::Utf8(value) | Value::Enum { label: value, .. }) => Cell::Utf8(value.clone()),
        Some(Value::DecimalAverage(average)) => Cell::Utf8(average.label.clone()),
        Some(Value::Binary(value)) => Cell::Binary(value.clone()),
    }
}

/// `rows` rows of `column` read from a segment written before it existed,
/// packed the way a block of the column written today decodes, and the
/// bytes they hold. A text fill is a one-entry dictionary, so a scan of a
/// million old rows carries one string and a million codes; a calendar or
/// decimal fill is the units a segment stores it in.
fn absent_column(column: &pintail_types::Column, rows: usize) -> (DecodedColumn, usize) {
    let all_valid = || crate::ColumnValidity::AllValid(rows);
    let word = rows.saturating_mul(8);
    match column.absent_fill() {
        None | Some(Value::Null) => (
            DecodedColumn::Values(vec![Value::Null; rows]),
            rows.saturating_mul(std::mem::size_of::<Value>()),
        ),
        Some(Value::Int64(value)) => (
            DecodedColumn::Int64 {
                values: vec![*value; rows],
                validity: all_valid(),
            },
            word,
        ),
        Some(Value::UInt64(value)) => (
            DecodedColumn::UInt64 {
                values: vec![*value; rows],
                validity: all_valid(),
            },
            word,
        ),
        Some(Value::Float64(value)) => (
            DecodedColumn::Float64 {
                bits: vec![value.to_bits(); rows],
                validity: all_valid(),
            },
            word,
        ),
        Some(Value::Utf8(text) | Value::Enum { label: text, .. }) => {
            if let Some(units) = NativeUnits::for_data_type(column.data_type())
                && let Some(unit) = stored_units(units, text)
            {
                return (
                    DecodedColumn::NativeUnits {
                        units,
                        values: vec![unit; rows],
                        validity: all_valid(),
                    },
                    word,
                );
            }
            (
                DecodedColumn::DictionaryUtf8 {
                    dict_heap: text.as_bytes().to_vec(),
                    dict_offsets: vec![0, text.len()],
                    codes: vec![0; rows],
                    validity: all_valid(),
                },
                rows.saturating_mul(4).saturating_add(text.len()),
            )
        }
        Some(fill) => (
            DecodedColumn::Values(vec![fill.clone(); rows]),
            rows.saturating_mul(std::mem::size_of::<Value>().saturating_add(fill.heap_bytes())),
        ),
    }
}

/// One text-carried value as the cell its column stores: fixed-width units
/// where the column was probed as native, the text itself otherwise.
///
/// The probe parses every value of the column with these same units
/// immediately before the column is written, so a failure here means the
/// two disagree about a row neither of them changed. A writer that cannot
/// honour the header it just chose refuses the segment rather than aborting
/// the thread that asked for it; the message names the column and its units
/// so a recurrence says which one, and never the value, which is row data.
fn native_cell(spec: &ColumnSpec, text: &str) -> Result<Cell, StoreError> {
    let Some(units) = spec.native else {
        return Ok(Cell::Utf8(text.to_owned()));
    };
    stored_units(units, text).map(Cell::Int64).ok_or_else(|| {
        StoreError::FormatLimit(format!(
            "column {} was probed as {units:?} units, but one of its values \
             does not round-trip through them",
            spec.id
        ))
    })
}

fn cell_for(spec: &ColumnSpec, row: &StoredRow) -> Result<Cell, StoreError> {
    Ok(match spec.source {
        ColumnSource::Key => Cell::Key(row.key().clone()),
        ColumnSource::Version => Cell::UInt64(row.version()),
        ColumnSource::Tombstone => Cell::Boolean(row.is_deleted()),
        ColumnSource::Value(index) => match &row.values()[index] {
            Value::Null => Cell::Null,
            // Stored as its label, for the reason given in codec.rs: the
            // index belongs to the declaration, so it is reattached on read
            // rather than duplicated into every row.
            Value::Utf8(value) | Value::Enum { label: value, .. } => native_cell(spec, value)?,
            Value::DecimalAverage(average) => native_cell(spec, &average.label)?,
            Value::Boolean(value) => Cell::Boolean(*value),
            Value::Int64(value) => Cell::Int64(*value),
            Value::UInt64(value) => Cell::UInt64(*value),
            Value::Float64(value) => Cell::Float64(value.to_bits()),
            Value::Binary(value) => Cell::Binary(value.clone()),
        },
    })
}

fn encode_cell(encoder: &mut Encoder, cell: &Cell) -> Result<(), StoreError> {
    match cell {
        Cell::Null => {}
        Cell::Boolean(value) => encoder.u8(u8::from(*value)),
        Cell::Int64(value) => encoder.i64(*value),
        Cell::UInt64(value) | Cell::Float64(value) => encoder.u64(*value),
        Cell::Utf8(value) => encoder.bytes(value.as_bytes(), "UTF-8 block value")?,
        Cell::Binary(value) => encoder.bytes(value, "binary block value")?,
        Cell::Key(value) => encode_key(encoder, value)?,
    }
    Ok(())
}

fn decode_cell(decoder: &mut Decoder<'_>, logical_type: LogicalType) -> Result<Cell, String> {
    match logical_type {
        LogicalType::Boolean => match decoder.u8()? {
            0 => Ok(Cell::Boolean(false)),
            1 => Ok(Cell::Boolean(true)),
            value => Err(format!("invalid boolean value {value}")),
        },
        LogicalType::Int64 => Ok(Cell::Int64(decoder.i64()?)),
        LogicalType::UInt64 => Ok(Cell::UInt64(decoder.u64()?)),
        LogicalType::Float64 => Ok(Cell::Float64(decoder.u64()?)),
        LogicalType::Utf8 => std::str::from_utf8(decoder.bytes()?)
            .map(|value| Cell::Utf8(value.to_owned()))
            .map_err(|error| format!("invalid UTF-8 block value: {error}")),
        LogicalType::Binary => Ok(Cell::Binary(decoder.bytes()?.to_vec())),
        LogicalType::PrimaryKey => Ok(Cell::Key(decode_key(decoder)?)),
    }
}

/// What the footer says about where things are: the file offset of each
/// column's directory entry, in file order, and the sparse primary-key
/// index (one `(first row ordinal, first key)` entry per block).
pub(crate) struct FooterLayout {
    pub(crate) column_offsets: Vec<u64>,
    pub(crate) sparse: Vec<(u64, PrimaryKey)>,
    /// The header and column-descriptor digest, from format version 4.
    pub(crate) descriptor_digest: Option<u64>,
    /// Side-index postings sections, from format version 6.
    pub(crate) postings: Vec<PostingsEntry>,
}

/// Where one column's side-index postings sit in a segment file, and the
/// checksum that guards them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PostingsEntry {
    pub(crate) column_id: u32,
    pub(crate) offset: u64,
    pub(crate) length: u64,
    pub(crate) checksum: u64,
}

fn parse_footer_body(
    path: &Path,
    bytes: &[u8],
    footer_offset: usize,
    meta: &SegmentMeta,
    format_version: u8,
) -> Result<FooterLayout, StoreError> {
    let mut decoder = Decoder::new(bytes);
    expect_raw(&mut decoder, FOOTER_MAGIC)
        .map_err(|reason| corrupt(path, footer_offset, reason))?;
    let row_count = decoder
        .u64()
        .map_err(|reason| corrupt(path, footer_offset + decoder.position(), reason))?;
    let min_version = decoder
        .u64()
        .map_err(|reason| corrupt(path, footer_offset + decoder.position(), reason))?;
    let max_version = decoder
        .u64()
        .map_err(|reason| corrupt(path, footer_offset + decoder.position(), reason))?;
    let fingerprint = decoder
        .u64()
        .map_err(|reason| corrupt(path, footer_offset + decoder.position(), reason))?;
    let unique_keys = decoder
        .u64()
        .map_err(|reason| corrupt(path, footer_offset + decoder.position(), reason))?;
    if (row_count, min_version, max_version, fingerprint)
        != (
            meta.row_count,
            meta.min_version,
            meta.max_version,
            meta.schema_fingerprint,
        )
        || unique_keys > row_count
    {
        return Err(corrupt(
            path,
            footer_offset,
            "footer metadata does not match the manifest",
        ));
    }
    let first_key = decode_key(&mut decoder)
        .map_err(|reason| corrupt(path, footer_offset + decoder.position(), reason))?;
    let last_key = decode_key(&mut decoder)
        .map_err(|reason| corrupt(path, footer_offset + decoder.position(), reason))?;
    let column_count = decoder
        .u32()
        .map_err(|reason| corrupt(path, footer_offset + decoder.position(), reason))?;
    let mut column_offsets = Vec::with_capacity(column_count as usize);
    for _ in 0..column_count {
        column_offsets.push(
            decoder
                .u64()
                .map_err(|reason| corrupt(path, footer_offset + decoder.position(), reason))?,
        );
    }
    let sparse_count = decoder
        .u32()
        .map_err(|reason| corrupt(path, footer_offset + decoder.position(), reason))?;
    let mut sparse = Vec::with_capacity(sparse_count as usize);
    for _ in 0..sparse_count {
        let ordinal = decoder
            .u64()
            .map_err(|reason| corrupt(path, footer_offset + decoder.position(), reason))?;
        let key = decode_key(&mut decoder)
            .map_err(|reason| corrupt(path, footer_offset + decoder.position(), reason))?;
        sparse.push((ordinal, key));
    }
    let bloom = decoder
        .bytes()
        .map_err(|reason| corrupt(path, footer_offset + decoder.position(), reason))?;
    if bloom.len() != BLOOM_BYTES {
        return Err(corrupt(
            path,
            footer_offset + decoder.position(),
            "invalid primary-key bloom filter length",
        ));
    }
    if first_key != meta.min_key || last_key != meta.max_key || bloom != meta.bloom {
        return Err(corrupt(
            path,
            footer_offset,
            "footer key index does not match the manifest",
        ));
    }
    let descriptor_digest = if format_version >= DESCRIPTOR_DIGEST_VERSION {
        Some(
            decoder
                .u64()
                .map_err(|reason| corrupt(path, footer_offset + decoder.position(), reason))?,
        )
    } else {
        None
    };
    let postings = if format_version >= POSTINGS_VERSION {
        parse_postings_directory(path, &mut decoder, footer_offset)?
    } else {
        Vec::new()
    };
    decoder
        .finish()
        .map_err(|reason| corrupt(path, footer_offset, reason))?;
    Ok(FooterLayout {
        column_offsets,
        sparse,
        descriptor_digest,
        postings,
    })
}

/// Reads the side-index postings directory a version 6 footer ends with,
/// holding every section inside the segment body.
fn parse_postings_directory(
    path: &Path,
    decoder: &mut Decoder<'_>,
    footer_offset: usize,
) -> Result<Vec<PostingsEntry>, StoreError> {
    let at = |decoder: &Decoder<'_>| footer_offset + decoder.position();
    let count = decoder
        .u32()
        .map_err(|reason| corrupt(path, at(decoder), reason))?;
    let mut postings = Vec::new();
    for _ in 0..count {
        let column_id = decoder
            .u32()
            .map_err(|reason| corrupt(path, at(decoder), reason))?;
        let offset = decoder
            .u64()
            .map_err(|reason| corrupt(path, at(decoder), reason))?;
        let length = decoder
            .u64()
            .map_err(|reason| corrupt(path, at(decoder), reason))?;
        let checksum = decoder
            .u64()
            .map_err(|reason| corrupt(path, at(decoder), reason))?;
        if offset.saturating_add(length) > footer_offset as u64 {
            return Err(corrupt(
                path,
                at(decoder),
                "side-index postings section is outside the segment body",
            ));
        }
        postings.push(PostingsEntry {
            column_id,
            offset,
            length,
            checksum,
        });
    }
    Ok(postings)
}

fn build_bloom(rows: &[StoredRow]) -> Result<Vec<u8>, StoreError> {
    let mut bloom = vec![0_u8; BLOOM_BYTES];
    for row in rows {
        let mut encoder = Encoder::new();
        encode_key(&mut encoder, row.key())?;
        let hash = xxh3_64(&encoder.finish());
        set_bloom_bits(&mut bloom, hash)?;
    }
    Ok(bloom)
}

fn set_bloom_bits(bloom: &mut [u8], hash: u64) -> Result<(), StoreError> {
    for shift in [0, 21, 42] {
        let bit = usize::try_from((hash >> shift) % (bloom.len() * 8) as u64)
            .map_err(|_| StoreError::FormatLimit("bloom position does not fit usize".into()))?;
        bloom[bit / 8] |= 1 << (bit % 8);
    }
    Ok(())
}

fn bloom_might_contain(bloom: &[u8], hash: u64) -> bool {
    [0, 21, 42].into_iter().all(|shift| {
        let bit = usize::try_from((hash >> shift) % (bloom.len() * 8) as u64)
            .expect("bloom bit index is bounded by the fixed bloom length");
        bloom[bit / 8] & (1 << (bit % 8)) != 0
    })
}

/// Makes a directory's entries durable, so a removal or rename survives a
/// power loss rather than only a process crash.
///
/// # Errors
///
/// Returns an error when the directory cannot be opened or synchronized.
pub fn sync_directory(directory: &Path) -> Result<(), StoreError> {
    File::open(directory)
        .and_then(|file| file.sync_all())
        .map_err(|error| StoreError::io(format!("sync directory {}", directory.display()), error))
}

fn expect_raw(decoder: &mut Decoder<'_>, expected: &[u8]) -> Result<(), String> {
    if decoder.take(expected.len())? == expected {
        Ok(())
    } else {
        Err("invalid magic".to_owned())
    }
}

fn corrupt(path: &Path, offset: usize, reason: impl Into<String>) -> StoreError {
    StoreError::CorruptSegment {
        path: PathBuf::from(path),
        offset: offset as u64,
        reason: reason.into(),
    }
}

fn corrupt_here(
    path: &Path,
    decoder: &impl DecodePosition,
    reason: impl Into<String>,
) -> StoreError {
    corrupt(path, decoder.decode_position(), reason)
}

#[cfg(test)]
mod compression_tests {
    use std::path::Path;

    use pintail_types::{Column, DataType, KeyPart, PrimaryKey, StoredRow, TableSchema, Value};

    use crate::{StoreOptions, TableStore};

    use super::encoding::materially_smaller;
    use super::{
        Compression, Decoder, Encoder, Encoding, LogicalType, compress_block_for_storage,
        decompress_block, read, read_block_if, write, xxh3_64,
    };

    #[test]
    fn five_percent_threshold_is_inclusive_and_overflow_safe() {
        assert!(materially_smaller(100, 95));
        assert!(!materially_smaller(100, 96));
        assert!(materially_smaller(usize::MAX, 0));
        assert!(!materially_smaller(0, 0));
    }

    #[test]
    fn adaptive_lz4_keeps_only_material_savings() {
        let compressible = vec![7_u8; 64 * 1024];
        let (compression, stored) =
            compress_block_for_storage(Compression::AdaptiveLz4, &compressible)
                .expect("compress repetitive payload");
        assert_eq!(compression, Compression::Lz4);
        assert!(stored.len() * 100 <= compressible.len() * 95);
        assert_eq!(
            decompress_block(compression, &stored, compressible.len()).expect("decode LZ4"),
            compressible
        );

        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let incompressible = (0..64 * 1024)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state.to_le_bytes()[0]
            })
            .collect::<Vec<_>>();
        let (compression, stored) =
            compress_block_for_storage(Compression::AdaptiveLz4, &incompressible)
                .expect("try incompressible payload");
        assert_eq!(compression, Compression::None);
        assert_eq!(stored, incompressible);
    }

    #[test]
    fn raw_blocks_reject_declared_length_mismatches() {
        let error = decompress_block(Compression::None, b"raw", 4).expect_err("bad length");
        assert!(error.contains("raw block length"), "{error}");
    }

    #[test]
    fn raw_block_tags_require_v3() {
        for version in [1, 2] {
            let error = Compression::decode(Compression::None as u8, version)
                .expect_err("legacy format must reject raw blocks");
            assert!(error.contains("requires format version 3"), "{error}");
        }
        assert_eq!(
            Compression::decode(Compression::None as u8, 3).expect("v3 raw block"),
            Compression::None
        );
    }

    #[test]
    fn pruned_checksum_valid_raw_block_rejects_length_mismatch() {
        let mut block = Encoder::new();
        block.u32(1);
        block.bytes(&[0], "null bitmap").expect("null bitmap");
        block.u8(Encoding::Plain as u8);
        block.u8(Compression::None as u8);
        block.u32(4);
        block.bytes(b"raw", "raw payload").expect("raw payload");
        block.u32(0);
        block.bytes(&[], "minimum").expect("minimum");
        block.bytes(&[], "maximum").expect("maximum");
        block.bytes(&[0; 64], "HLL sketch").expect("HLL sketch");
        let payload = block.finish();

        let mut encoded = Encoder::new();
        encoded.bytes(&payload, "block").expect("block");
        encoded.u64(xxh3_64(&payload));
        let encoded = encoded.finish();
        let mut decoder = Decoder::new(&encoded);
        let result = read_block_if(
            Path::new("pruned.ptseg"),
            &mut decoder,
            LogicalType::UInt64,
            3,
            |_, _| Ok(false),
        );
        let Err(error) = result else {
            panic!("invalid raw length must be checked before pruning");
        };
        let reason = match error {
            crate::StoreError::CorruptSegment { reason, .. } => reason,
            other => panic!("expected corrupt segment, got {other}"),
        };
        assert!(
            reason.contains("raw block length is 3, expected 4"),
            "{reason}"
        );
    }

    #[test]
    fn legacy_lz4_and_zstd_blocks_still_decode() {
        let bytes = vec![42_u8; 32 * 1024];
        for compression in [Compression::Lz4, Compression::Zstd] {
            let (stored_compression, stored) =
                compress_block_for_storage(compression, &bytes).expect("compress legacy block");
            assert_eq!(stored_compression, compression);
            assert_eq!(
                decompress_block(stored_compression, &stored, bytes.len())
                    .expect("decode legacy block"),
                bytes
            );
        }
    }

    #[test]
    fn genuine_v1_lz4_segment_remains_readable() {
        // Forged from a version 3 write: version 1 and 3 share the footer.
        super::WRITTEN_FORMAT_VERSION.with(|version| version.set(3));
        let directory = tempfile::tempdir().expect("temporary directory");
        let schema = TableSchema::new(
            1,
            vec![
                Column::new(1, "id", DataType::UInt64, false),
                Column::new(2, "label", DataType::Utf8, false),
            ],
        )
        .expect("schema");
        let rows = ["alpha", "beta"]
            .into_iter()
            .enumerate()
            .map(|(index, label)| {
                let id = index as u64 + 1;
                StoredRow::new(
                    PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key"),
                    vec![Value::UInt64(id), Value::Utf8(label.to_owned())],
                    id,
                    false,
                )
            })
            .collect::<Vec<_>>();
        let meta = write(
            directory.path(),
            1,
            &schema,
            &rows,
            16,
            Compression::Lz4,
            true,
        )
        .expect("write LZ4-only segment");
        let path = directory.path().join(&meta.file_name);
        let mut bytes = std::fs::read(&path).expect("segment bytes");
        assert_eq!(bytes[5], 3);
        bytes[5] = 1;
        std::fs::write(&path, bytes).expect("rewrite version byte");

        assert_eq!(
            read(directory.path(), &meta, &schema).expect("read genuine v1 segment"),
            rows
        );
    }

    #[test]
    fn compaction_rewrites_genuine_v1_lz4_segments_as_v3() {
        super::WRITTEN_FORMAT_VERSION.with(|version| version.set(3));
        let directory = tempfile::tempdir().expect("temporary directory");
        let schema = TableSchema::new(
            1,
            vec![
                Column::new(1, "id", DataType::UInt64, false),
                Column::new(2, "label", DataType::Utf8, false),
            ],
        )
        .expect("schema");
        let make_rows = |range: std::ops::Range<u64>, version: u64| {
            range
                .map(|id| {
                    StoredRow::new(
                        PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key"),
                        vec![Value::UInt64(id), Value::Utf8(format!("v{version}-{id}"))],
                        version,
                        false,
                    )
                })
                .collect::<Vec<_>>()
        };
        let first_rows = make_rows(0..64, 1);
        let second_rows = make_rows(32..96, 2);
        let options = StoreOptions {
            compaction_fan_in: 2,
            ..StoreOptions::default()
        };
        let mut table =
            TableStore::open(directory.path(), schema.clone(), options).expect("open table");
        table.ingest(first_rows.clone()).expect("first ingest");
        let first_path = table
            .flush()
            .expect("first flush")
            .segment_path()
            .expect("first segment")
            .to_path_buf();
        table.ingest(second_rows.clone()).expect("second ingest");
        let second_path = table
            .flush()
            .expect("second flush")
            .segment_path()
            .expect("second segment")
            .to_path_buf();
        drop(table);

        for (path, rows) in [(&first_path, &first_rows), (&second_path, &second_rows)] {
            let id = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .and_then(|stem| stem.strip_prefix("segment-"))
                .and_then(|id| id.parse::<u64>().ok())
                .expect("segment id");
            let replacement = write(
                directory.path(),
                id,
                &schema,
                rows,
                16,
                Compression::Lz4,
                true,
            )
            .expect("replace with LZ4-only segment");
            assert_eq!(
                Some(replacement.file_name.as_str()),
                path.file_name().and_then(|name| name.to_str())
            );
            let mut bytes = std::fs::read(path).expect("segment bytes");
            assert_eq!(bytes[5], 3);
            bytes[5] = 1;
            std::fs::write(path, bytes).expect("rewrite version byte");
        }
        super::WRITTEN_FORMAT_VERSION.with(|version| version.set(super::FORMAT_VERSION));

        let mut table =
            TableStore::open(directory.path(), schema, options).expect("reopen v1 segments");
        let outcome = table.compact().expect("compact v1 segments");
        assert_eq!(outcome.input_segments(), 2);
        let output = outcome.output_path().expect("compacted output");
        let output_bytes = std::fs::read(output).expect("compacted segment bytes");
        assert_eq!(
            output_bytes[5],
            super::FORMAT_VERSION,
            "compaction must publish the current PTSEG version"
        );

        let mut expected = first_rows[..32].to_vec();
        expected.extend(second_rows);
        assert_eq!(
            table.snapshot().scan().expect("scan compacted rows"),
            expected
        );
    }
}

#[cfg(test)]
mod range_read_tests {
    use pintail_types::{Column, DataType, KeyPart, PrimaryKey, StoredRow, TableSchema, Value};

    use super::{Compression, ScanMemoryBudget, read_projected_column_ranges, write};

    /// The sparse-index cache holds at most 16 MiB. An index of long text
    /// keys owns more than its slots show, and that text counts: an index
    /// whose keys alone pass the bound is read for its caller and not kept.
    #[test]
    fn a_sparse_index_counts_the_text_its_keys_own() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let schema = TableSchema::new(1, vec![Column::new(1, "code", DataType::Utf8, false)])
            .expect("schema");
        let rows = (0..6_000_u32)
            .map(|ordinal| {
                let code = format!("{ordinal:08}{}", "-".repeat(2_992));
                StoredRow::new(
                    PrimaryKey::new(vec![KeyPart::Utf8(code.clone())]).expect("key"),
                    vec![Value::Utf8(code)],
                    1,
                    false,
                )
            })
            .collect::<Vec<_>>();
        // A block per row, so the index holds every key.
        let meta = write(
            directory.path(),
            1,
            &schema,
            &rows,
            1,
            Compression::Lz4,
            true,
        )
        .expect("write segment");
        let sparse =
            super::sparse_index_shared(directory.path(), &meta, &schema).expect("sparse index");
        let key_text = sparse
            .iter()
            .map(|(_, key)| key.heap_bytes())
            .sum::<usize>();
        assert!(key_text > 16 * 1024 * 1024, "{key_text} bytes of key text");
        assert_eq!(
            std::sync::Arc::strong_count(&sparse),
            1,
            "kept by the cache"
        );
        let again =
            super::sparse_index_shared(directory.path(), &meta, &schema).expect("sparse index");
        assert!(!std::sync::Arc::ptr_eq(&sparse, &again));
    }

    /// Columns encoded across the ingest threads land in schema order, so
    /// the file does not depend on how many threads encoded it.
    #[test]
    fn a_segment_written_across_threads_is_the_same_file() {
        let schema = TableSchema::new(
            1,
            vec![
                Column::new(1, "id", DataType::UInt64, false),
                Column::new(2, "label", DataType::Utf8, true),
                Column::new(
                    3,
                    "amount",
                    DataType::Decimal {
                        precision: 12,
                        scale: 2,
                    },
                    true,
                ),
                Column::new(4, "count", DataType::Int64, false),
            ],
        )
        .expect("schema");
        let rows = (0..20_000_u64)
            .map(|id| {
                StoredRow::new(
                    PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key"),
                    vec![
                        Value::UInt64(id),
                        if id % 7 == 0 {
                            Value::Null
                        } else {
                            Value::Utf8(format!("label-{}", id % 311))
                        },
                        Value::Utf8(format!("{id}.25")),
                        Value::Int64(i64::try_from(id % 97).expect("small") - 40),
                    ],
                    1,
                    false,
                )
            })
            .collect::<Vec<_>>();
        let narrow = tempfile::tempdir().expect("temporary directory");
        let wide = tempfile::tempdir().expect("temporary directory");
        let arguments = (1, &schema, rows.as_slice(), 1_024, Compression::AdaptiveLz4);
        let (id, schema, rows, block_rows, compression) = arguments;
        let one = write(
            narrow.path(),
            id,
            schema,
            rows,
            block_rows,
            compression,
            true,
        )
        .expect("write on one thread");
        let spread_before = crate::ingest_batches_spread();
        let many =
            super::write_spread(wide.path(), id, schema, rows, block_rows, compression, true)
                .expect("write across threads");
        if crate::ingest_threads() > 1 {
            assert!(
                crate::ingest_batches_spread() > spread_before,
                "the columns were handed to the ingest threads"
            );
        }
        assert_eq!(one.file_name, many.file_name);
        assert_eq!(
            std::fs::read(narrow.path().join(&one.file_name)).expect("one-thread file"),
            std::fs::read(wide.path().join(&many.file_name)).expect("spread file"),
        );
        assert_eq!(one.bloom, many.bloom);
        assert_eq!(one.row_count, many.row_count);
        // The statistics are computed a column to a thread as well.
        assert!(one.smas.is_some());
        assert_eq!(one.smas, many.smas);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn multi_range_reads_match_concatenated_single_ranges() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let schema = TableSchema::new(
            1,
            vec![
                Column::new(1, "id", DataType::UInt64, false),
                Column::new(2, "label", DataType::Utf8, true),
                Column::new(
                    3,
                    "amount",
                    DataType::Decimal {
                        precision: 12,
                        scale: 2,
                    },
                    true,
                ),
            ],
        )
        .expect("schema");
        let rows = (0..100_u64)
            .map(|id| {
                StoredRow::new(
                    PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key"),
                    vec![
                        Value::UInt64(id),
                        if id % 7 == 0 {
                            Value::Null
                        } else {
                            Value::Utf8(format!("label-{id}"))
                        },
                        Value::Utf8(format!("{id}.25")),
                    ],
                    1,
                    false,
                )
            })
            .collect::<Vec<_>>();
        // Small blocks so ranges straddle block boundaries.
        let meta = write(
            directory.path(),
            1,
            &schema,
            &rows,
            16,
            Compression::Lz4,
            true,
        )
        .expect("write segment");

        let budget_cell = std::sync::atomic::AtomicUsize::new(0);
        let budget = ScanMemoryBudget::new(&budget_cell, usize::MAX);
        let projection = [0_usize, 1, 2];
        let ranges = [3..9_usize, 15..17, 16 + 16..80, 99..100];
        let multi = read_projected_column_ranges(
            directory.path(),
            &meta,
            &schema,
            &projection,
            &ranges,
            &budget,
        )
        .expect("multi-range read");
        let mut expected: Vec<Vec<Value>> = vec![Vec::new(); projection.len()];
        for range in &ranges {
            let single = read_projected_column_ranges(
                directory.path(),
                &meta,
                &schema,
                &projection,
                std::slice::from_ref(range),
                &budget,
            )
            .expect("single-range read");
            for (column, values) in expected.iter_mut().zip(single.columns) {
                column.extend(values.into_values());
            }
        }
        let actual = multi
            .columns
            .into_iter()
            .map(super::super::store::DecodedColumn::into_values)
            .collect::<Vec<_>>();
        assert_eq!(actual, expected, "multi-range equals concatenated singles");
        assert_eq!(
            actual[0].len(),
            ranges
                .iter()
                .map(std::iter::ExactSizeIterator::len)
                .sum::<usize>()
        );

        // The same rows named by a mask read the same values, whatever
        // their shape: scattered single rows, short runs, whole blocks.
        let patterns: [&dyn Fn(usize) -> bool; 5] = [
            &|row| row % 3 == 0,
            &|row| row % 7 < 2,
            &|_| true,
            &|row| row == 99,
            &|row| (16..64).contains(&row) || row % 13 == 5,
        ];
        for keep in patterns {
            let mut words = vec![0_u64; 100_usize.div_ceil(64)];
            for row in (0..100).filter(|row| keep(*row)) {
                words[row / 64] |= 1 << (row % 64);
            }
            let runs = super::word_runs(&words, 100);
            let by_ranges = read_projected_column_ranges(
                directory.path(),
                &meta,
                &schema,
                &projection,
                &runs,
                &budget,
            )
            .expect("range read");
            let by_mask = super::read_projected_column_mask(
                directory.path(),
                &meta,
                &schema,
                &projection,
                &words,
                &budget,
            )
            .expect("mask read");
            let values = |fetch: super::ProjectedColumnFetch| {
                fetch
                    .columns
                    .into_iter()
                    .map(super::super::store::DecodedColumn::into_values)
                    .collect::<Vec<_>>()
            };
            assert_eq!(values(by_mask), values(by_ranges));
        }
        let mut stray = vec![0_u64; 2];
        stray[1] = 1 << 40;
        assert!(
            super::read_projected_column_mask(
                directory.path(),
                &meta,
                &schema,
                &projection,
                &stray,
                &budget,
            )
            .is_err(),
            "a mask bit past the last row is refused"
        );

        let backwards = [10..20_usize, 5..8];
        assert!(
            read_projected_column_ranges(
                directory.path(),
                &meta,
                &schema,
                &projection,
                &backwards,
                &budget,
            )
            .is_err(),
            "unsorted ranges are rejected"
        );
    }

    fn numbered_segment(
        directory: &std::path::Path,
        rows: std::ops::Range<u64>,
        salt: u64,
    ) -> (TableSchema, super::SegmentMeta) {
        let schema = TableSchema::new(
            1,
            vec![
                Column::new(1, "id", DataType::UInt64, false),
                Column::new(2, "label", DataType::Utf8, true),
                Column::new(3, "amount", DataType::Int64, false),
            ],
        )
        .expect("schema");
        let rows = rows
            .map(|id| {
                StoredRow::new(
                    PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key"),
                    vec![
                        Value::UInt64(id),
                        if id % 9 == 0 {
                            Value::Null
                        } else {
                            Value::Utf8(format!("label-{}", (id + salt) % 5))
                        },
                        Value::Int64(i64::try_from(id * 17 + salt).expect("fits")),
                    ],
                    1,
                    false,
                )
            })
            .collect::<Vec<_>>();
        let meta =
            write(directory, 1, &schema, &rows, 16, Compression::Lz4, true).expect("write segment");
        (schema, meta)
    }

    /// A merge has many segments open at once: each takes one descriptor,
    /// not one for every column.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_open_row_stream_holds_one_descriptor() {
        let directory = tempfile::tempdir().expect("directory");
        // Each column is longer than the reader's buffer.
        let (schema, meta) = numbered_segment(directory.path(), 0..40_000, 0);
        let path = directory
            .path()
            .canonicalize()
            .expect("directory")
            .join(&meta.file_name);
        let mut stream =
            super::SegmentRowStream::open(directory.path(), &meta, &schema).expect("open");
        let descriptors = || {
            std::fs::read_dir("/proc/self/fd")
                .expect("descriptors")
                .filter_map(|entry| std::fs::read_link(entry.ok()?.path()).ok())
                .filter(|target| *target == path)
                .count()
        };
        assert_eq!(descriptors(), 1);
        let mut rows = 0;
        while let Some(row) = stream.next_row().expect("row") {
            assert_eq!(row.values()[0], Value::UInt64(rows));
            assert_eq!(
                row.values()[2],
                Value::Int64(i64::try_from(rows * 17).expect("fits"))
            );
            rows += 1;
        }
        assert_eq!(rows, 40_000);
        assert_eq!(descriptors(), 1);
        drop(stream);
        assert_eq!(descriptors(), 0);
    }

    #[test]
    fn neighbouring_selected_blocks_arrive_in_one_read() {
        let directory = tempfile::tempdir().expect("directory");
        let (schema, meta) = numbered_segment(directory.path(), 0..160, 0);
        let path = directory.path().join(&meta.file_name);
        let bytes = std::fs::read(&path).expect("file");
        let mut decoder = super::FileDecoder::open(&path).expect("open");
        let header = super::read_segment_columns_header(&path, &mut decoder, &meta, &schema)
            .expect("header");
        let layout =
            super::projected_layout(&path, &meta, &schema, &mut decoder, &header).expect("layout");
        let file = std::fs::File::open(&path).expect("handle");
        let cell = std::sync::atomic::AtomicUsize::new(0);
        let budget = ScanMemoryBudget::new(&cell, usize::MAX);
        for column in layout.iter() {
            let blocks = column.blocks.as_slice();
            assert_eq!(blocks.len(), 10);
            // Blocks 1-3 and 6-7 are wanted; 4, 5, 8 and 9 are not.
            let selected = [
                false, true, true, true, false, false, true, true, false, false,
            ];
            let mut runs = super::StoredRuns::new(&file, &budget);
            for index in (0..blocks.len()).filter(|index| selected[*index]) {
                let stored = runs
                    .block(&path, blocks, &selected, index, &|_| false)
                    .expect("stored block")
                    .to_vec();
                let block = &blocks[index];
                assert_eq!(stored, bytes[block.offset..block.offset + block.length]);
                // One read covers a run of wanted neighbours and stops at
                // the first block nobody asked for.
                let (first, last) = if index <= 3 { (1, 3) } else { (6, 7) };
                assert_eq!(runs.start, blocks[first].offset);
                assert_eq!(runs.end, blocks[last].offset + blocks[last].length);
            }
            drop(runs);
            // A block that must be read alone takes nothing with it.
            let mut runs = super::StoredRuns::new(&file, &budget);
            runs.block(&path, blocks, &selected, 1, &|_| true)
                .expect("alone");
            assert_eq!(runs.end - runs.start, blocks[1].length);
            // The run's bytes are reserved while it is held, and returned.
            assert_eq!(
                cell.load(std::sync::atomic::Ordering::Relaxed),
                blocks[1].length
            );
            drop(runs);
            assert_eq!(cell.load(std::sync::atomic::Ordering::Relaxed), 0);
        }
        for (start, end) in [(0, 1), (0, 64), (63, 65), (64, 128), (130, 131), (10, 10)] {
            let mut words = vec![0_u64; 3];
            for row in [5_usize, 64, 129] {
                words[row / 64] |= 1 << (row % 64);
            }
            assert_eq!(
                super::mask_selects_any(&words, start, end),
                super::window_words(&words, start, end)
                    .iter()
                    .any(|word| *word != 0),
                "rows {start}..{end}"
            );
        }
    }

    #[test]
    fn a_rewritten_file_is_not_answered_from_the_blocks_of_the_one_it_replaced() {
        let directory = tempfile::tempdir().expect("directory");
        let cell = std::sync::atomic::AtomicUsize::new(0);
        let budget = ScanMemoryBudget::new(&cell, usize::MAX);
        let read = |schema: &TableSchema, meta: &super::SegmentMeta, rows: usize| {
            read_projected_column_ranges(
                directory.path(),
                meta,
                schema,
                &[0, 1, 2],
                std::slice::from_ref(&(0..rows)),
                &budget,
            )
            .expect("read")
            .columns
            .into_iter()
            .map(super::super::store::DecodedColumn::into_values)
            .collect::<Vec<_>>()
        };
        let (schema, first) = numbered_segment(directory.path(), 0..160, 0);
        let before = read(&schema, &first, 160);
        // Asked for again, the blocks are held; asked a third time, they
        // are what answers.
        let hits = super::block_cache_stats().hits;
        assert_eq!(read(&schema, &first, 160), before);
        assert_eq!(read(&schema, &first, 160), before);
        assert!(super::block_cache_stats().hits > hits, "blocks were held");

        // The same name, other rows: a different file as far as a reader
        // can tell, and nothing held for the first one may answer for it.
        let (schema, second) = numbered_segment(directory.path(), 0..176, 3);
        assert_eq!(first.file_name, second.file_name);
        let after = read(&schema, &second, 176);
        assert_ne!(after[1][..160], before[1][..]);
        assert_eq!(after[2][0], Value::Int64(3));
        assert_eq!(read(&schema, &second, 176), after);
        assert_eq!(read(&schema, &second, 176), after);

        // A deleted file's blocks are dropped by name.
        super::forget_cached_blocks(&directory.path().join(&second.file_name));
        assert_eq!(read(&schema, &second, 176), after);
    }

    #[test]
    fn a_scan_names_a_segments_file_once_and_the_next_scan_asks_again() {
        let directory = tempfile::tempdir().expect("directory");
        let cell = std::sync::atomic::AtomicUsize::new(0);
        let budget = ScanMemoryBudget::new(&cell, usize::MAX);
        let read = |schema: &TableSchema, meta: &super::SegmentMeta, rows: usize| {
            read_projected_column_ranges(
                directory.path(),
                meta,
                schema,
                &[0, 1, 2],
                std::slice::from_ref(&(0..rows)),
                &budget,
            )
            .expect("read")
            .columns
            .into_iter()
            .map(super::super::store::DecodedColumn::into_values)
            .collect::<Vec<_>>()
        };
        let (schema, written) = numbered_segment(directory.path(), 0..160, 0);
        let path = directory.path().join(&written.file_name);
        let scan = std::sync::Arc::new(super::ScanFiles::for_segments(1));
        let first = written.reading_in(&scan, 0);
        // The first read of a segment reads its header through a handle
        // of its own; from the second the scan keeps one.
        let before = read(&schema, &first, 160);
        assert_eq!(before[2][0], Value::Int64(0));
        assert_eq!(read(&schema, &first, 160), before);
        assert_eq!(scan.held_files(), usize::from(cfg!(unix)));
        let named = first.file_identity(&path);
        assert_eq!(named, super::file_identity(&path));

        // The same name, other rows, while the scan is under way: the scan
        // goes on naming the file it began with, and so does every copy of
        // the entry read in it.
        let (_, rewritten) = numbered_segment(directory.path(), 0..176, 3);
        assert_eq!(written.file_name, rewritten.file_name);
        assert_ne!(super::file_identity(&path), named);
        assert_eq!(first.file_identity(&path), named);
        assert_eq!(first.clone().file_identity(&path), named);
        // And goes on reading it, through the handle it holds.
        if cfg!(unix) {
            assert_eq!(read(&schema, &first, 160), before);
        }

        // Outside a scan the file system is asked every time and nothing
        // is held, and a scan that starts afterwards names the file that
        // is there now.
        assert_eq!(written.file_identity(&path), super::file_identity(&path));
        let later =
            rewritten.reading_in(&std::sync::Arc::new(super::ScanFiles::for_segments(1)), 0);
        assert_eq!(later.file_identity(&path), super::file_identity(&path));
        assert_eq!(read(&schema, &later, 176)[2][0], Value::Int64(3));
    }

    /// The encoding tag of every block of the user column `column_id`.
    fn column_encodings(path: &std::path::Path, column_id: u32) -> Vec<u8> {
        let bytes = std::fs::read(path).expect("segment");
        let columns = u32::from_le_bytes(bytes[26..30].try_into().expect("count"));
        let mut decoder = crate::codec::Decoder::new(&bytes[super::HEADER_LENGTH..]);
        let mut tags = Vec::new();
        for _ in 0..columns {
            let id = decoder.u32().expect("id");
            decoder.u8().expect("type");
            for _ in 0..decoder.u32().expect("blocks") {
                let payload = decoder.bytes().expect("payload");
                decoder.u64().expect("checksum");
                let mut block = crate::codec::Decoder::new(payload);
                block.u32().expect("rows");
                block.bytes().expect("bitmap");
                if id == column_id {
                    tags.push(block.u8().expect("encoding"));
                }
            }
        }
        tags
    }

    #[test]
    fn narrow_dictionary_bulk_translation_preserves_values_and_rejects_bad_codes() {
        use super::{ColumnBuilder, LogicalType, NARROW_CODE_BLOCKS};
        for width in [1_usize, 2, 4] {
            for entries in [[b"a".as_slice(), b"b"], [b"b".as_slice(), b"a"]] {
                let mut builder = ColumnBuilder::new(LogicalType::Utf8, 8);
                let first = builder
                    .begin_dictionary_block(&[b"a", b"b"])
                    .expect("dictionary");
                builder
                    .push_codes_bulk(&[0, 0, 0, 0], 4, &first)
                    .expect("prefix");
                let translation = builder
                    .begin_dictionary_block(&entries)
                    .expect("dictionary");
                let bytes = [1_u32, 0, 1]
                    .into_iter()
                    .flat_map(|code| code.to_le_bytes()[..width].to_vec())
                    .collect::<Vec<_>>();
                NARROW_CODE_BLOCKS.with(|count| count.set(0));
                builder
                    .push_codes_bulk(&bytes, width, &translation)
                    .expect("codes");
                assert_eq!(
                    NARROW_CODE_BLOCKS.with(std::cell::Cell::get),
                    usize::from(width < 4)
                );
                let bad = [0_u32, 2]
                    .into_iter()
                    .flat_map(|code| code.to_le_bytes()[..width].to_vec())
                    .collect::<Vec<_>>();
                assert_eq!(
                    builder.push_codes_bulk(&bad, width, &translation),
                    Err("dictionary index is out of bounds".to_owned())
                );
                let text = |entry: &[u8]| {
                    Value::Utf8(std::str::from_utf8(entry).expect("text").to_owned())
                };
                assert_eq!(
                    builder.finish().into_values(),
                    vec![
                        text(b"a"),
                        text(entries[1]),
                        text(entries[0]),
                        text(entries[1])
                    ]
                );
            }
        }
        // A two-byte code can name entries beyond the byte table, and the
        // greatest code of each narrow width is checked before indexing.
        let translation = (0_u32..300).rev().collect::<Vec<_>>();
        let mut codes = vec![17];
        super::append_narrow_codes(&mut codes, &[43, 1, 0, 0], 2, &translation).expect("wide code");
        assert_eq!(codes, vec![17, 0, 299]);
        for (width, raw) in [(1, vec![255]), (2, vec![255, 255])] {
            assert!(super::append_narrow_codes(&mut codes, &raw, width, &[0, 1]).is_err());
            assert_eq!(codes, vec![17, 0, 299]);
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn dictionary_indexes_are_as_narrow_as_the_entries_allow_and_old_files_still_read() {
        let schema = TableSchema::new(
            1,
            vec![
                Column::new(1, "id", DataType::UInt64, false),
                Column::new(2, "label", DataType::Utf8, true),
            ],
        )
        .expect("schema");
        let cell = std::sync::atomic::AtomicUsize::new(0);
        let budget = ScanMemoryBudget::new(&cell, usize::MAX);
        // More entries than two bytes can name keep their four-byte indexes.
        let mut wide = crate::codec::Encoder::new();
        wide.u32(65_537);
        for _ in 0..65_537 {
            wide.bytes(b"v", "entry").expect("entry");
        }
        wide.u32(65_536);
        assert!(super::encoding::narrow_dictionary_payload(&wide.finish(), 1).is_none());
        // 5 values need one byte an index, 300 need two.
        for (distinct, rows, block_rows, tag) in
            [(5_u64, 4_000_u64, 512_usize, 5_u8), (300, 8_000, 4_000, 5)]
        {
            let stored = (0..rows)
                .map(|id| {
                    StoredRow::new(
                        PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key"),
                        vec![
                            Value::UInt64(id),
                            if id % 13 == 0 {
                                Value::Null
                            } else {
                                Value::Utf8(format!("value-{}", (id * 11) % distinct))
                            },
                        ],
                        1,
                        false,
                    )
                })
                .collect::<Vec<_>>();
            let expected = stored
                .iter()
                .map(|row| row.values()[1].clone())
                .collect::<Vec<_>>();
            let rows = usize::try_from(rows).expect("rows");
            for version in [super::FORMAT_VERSION, 6] {
                let directory = tempfile::tempdir().expect("directory");
                super::WRITTEN_FORMAT_VERSION.with(|written| written.set(version));
                let meta = write(
                    directory.path(),
                    1,
                    &schema,
                    &stored,
                    block_rows,
                    Compression::AdaptiveLz4,
                    true,
                );
                super::WRITTEN_FORMAT_VERSION.with(|written| written.set(super::FORMAT_VERSION));
                let meta = meta.expect("write segment");
                let path = directory.path().join(&meta.file_name);
                let tags = column_encodings(&path, 2);
                let wanted = if version == 6 { 1 } else { tag };
                assert!(
                    tags.iter().all(|found| *found == wanted),
                    "{distinct} values at version {version}: {tags:?}"
                );
                // Whole, and a sparse pick that takes the per-row path.
                let whole = read_projected_column_ranges(
                    directory.path(),
                    &meta,
                    &schema,
                    &[1],
                    std::slice::from_ref(&(0..rows)),
                    &budget,
                )
                .expect("whole read");
                assert_eq!(
                    whole
                        .columns
                        .into_iter()
                        .next()
                        .expect("column")
                        .into_values(),
                    expected
                );
                let picks = [3..40_usize, 700..701, rows - 9..rows];
                let sparse = read_projected_column_ranges(
                    directory.path(),
                    &meta,
                    &schema,
                    &[1],
                    &picks,
                    &budget,
                )
                .expect("sparse read");
                assert_eq!(
                    sparse
                        .columns
                        .into_iter()
                        .next()
                        .expect("column")
                        .into_values(),
                    picks
                        .iter()
                        .flat_map(|pick| expected[pick.clone()].iter().cloned())
                        .collect::<Vec<_>>()
                );
                // The row-at-a-time reader decodes cells.
                let read_rows = super::read(directory.path(), &meta, &schema).expect("row read");
                assert_eq!(
                    read_rows
                        .iter()
                        .map(|row| row.values()[1].clone())
                        .collect::<Vec<_>>(),
                    expected
                );
            }
        }
    }

    /// The stored null bitmap length of every block of `column_id`.
    fn bitmap_lengths(path: &std::path::Path, column_id: u32) -> Vec<usize> {
        let bytes = std::fs::read(path).expect("segment");
        let columns = u32::from_le_bytes(bytes[26..30].try_into().expect("count"));
        let mut decoder = crate::codec::Decoder::new(&bytes[super::HEADER_LENGTH..]);
        let mut lengths = Vec::new();
        for _ in 0..columns {
            let id = decoder.u32().expect("id");
            decoder.u8().expect("type");
            for _ in 0..decoder.u32().expect("blocks") {
                let payload = decoder.bytes().expect("payload");
                decoder.u64().expect("checksum");
                let mut block = crate::codec::Decoder::new(payload);
                block.u32().expect("rows");
                let bitmap = block.bytes().expect("bitmap");
                if id == column_id {
                    lengths.push(bitmap.len());
                }
            }
        }
        lengths
    }

    #[test]
    fn omitted_null_bitmap_skips_counting_but_checks_declared_nulls() {
        use super::{Decoder, Encoder, OMITTED_NULL_BLOCKS};
        for (bitmap, declared, version, expected) in [
            (vec![], 0, 7, Ok(0)),
            (vec![], 1, 7, Err("null count mismatch")),
            (vec![1], 1, 7, Ok(1)),
            (vec![1], 0, 7, Err("null count mismatch")),
            (vec![], 0, 6, Err("invalid null bitmap length")),
        ] {
            let mut payload = Encoder::new();
            payload.u32(8);
            payload.bytes(&bitmap, "bitmap").expect("bitmap");
            payload.u8(super::Encoding::Plain as u8);
            payload.u8(super::Compression::None as u8);
            payload.u32(0);
            payload.bytes(&[], "values").expect("values");
            payload.u32(declared);
            payload.bytes(&[], "minimum").expect("minimum");
            payload.bytes(&[], "maximum").expect("maximum");
            payload.bytes(&[0; 64], "HLL").expect("HLL");
            let payload = payload.finish();
            let mut outer = Encoder::new();
            outer.bytes(&payload, "block").expect("block");
            outer.u64(super::xxh3_64(&payload));
            let bytes = outer.finish();
            OMITTED_NULL_BLOCKS.with(|count| count.set(0));
            let actual = super::parse_block(
                std::path::Path::new("fixture"),
                &mut Decoder::new(&bytes),
                version,
            );
            match expected {
                Ok(nulls) => assert_eq!(actual.expect("valid block").null_count, nulls),
                Err(reason) => assert!(
                    actual
                        .err()
                        .expect("corrupt block")
                        .to_string()
                        .contains(reason)
                ),
            }
            assert_eq!(
                OMITTED_NULL_BLOCKS.with(std::cell::Cell::get),
                usize::from(bitmap.is_empty() && version == 7)
            );
        }
    }

    #[test]
    fn a_block_with_no_null_stores_no_bitmap_and_reads_the_same() {
        let cell = std::sync::atomic::AtomicUsize::new(0);
        let budget = ScanMemoryBudget::new(&cell, usize::MAX);
        let mut sizes = Vec::new();
        let mut answers = Vec::new();
        for version in [6, super::FORMAT_VERSION] {
            let directory = tempfile::tempdir().expect("directory");
            super::WRITTEN_FORMAT_VERSION.with(|written| written.set(version));
            let written =
                std::panic::catch_unwind(|| numbered_segment(directory.path(), 0..160, 0));
            super::WRITTEN_FORMAT_VERSION.with(|written| written.set(super::FORMAT_VERSION));
            let (schema, meta) = written.expect("write segment");
            let path = directory.path().join(&meta.file_name);
            // `id` and `amount` have no NULL; `label` has one in every block
            // of sixteen rows but the last.
            let whole = 16_usize.div_ceil(8);
            let (none, some) = if version == 6 {
                (whole, whole)
            } else {
                (0, whole)
            };
            assert_eq!(
                bitmap_lengths(&path, 1),
                vec![none; 10],
                "version {version}"
            );
            assert_eq!(
                bitmap_lengths(&path, 3),
                vec![none; 10],
                "version {version}"
            );
            assert!(
                bitmap_lengths(&path, 2)
                    .iter()
                    .filter(|length| **length == some)
                    .count()
                    >= 9,
                "version {version}"
            );
            sizes.push(std::fs::metadata(&path).expect("metadata").len());
            let columns = read_projected_column_ranges(
                directory.path(),
                &meta,
                &schema,
                &[0, 1, 2],
                &[3..40, 77..78, 150..160],
                &budget,
            )
            .expect("read")
            .columns
            .into_iter()
            .map(super::super::store::DecodedColumn::into_values)
            .collect::<Vec<_>>();
            let rows = super::read(directory.path(), &meta, &schema).expect("row read");
            assert_eq!(rows.len(), 160);
            answers.push((columns, rows));
        }
        assert!(sizes[1] < sizes[0], "version 7 is smaller: {sizes:?}");
        assert_eq!(answers[0], answers[1]);
    }

    #[test]
    fn projected_directory_reuses_offsets_and_invalidates_changed_files() {
        let directory = tempfile::tempdir().expect("directory");
        let (schema, meta) = write_wide_segment(directory.path(), 16);
        let path = directory.path().join(&meta.file_name);
        let load = || {
            let mut decoder = super::FileDecoder::open(&path).expect("open");
            let header = super::read_segment_columns_header(&path, &mut decoder, &meta, &schema)
                .expect("header");
            super::projected_layout(&path, &meta, &schema, &mut decoder, &header).expect("layout")
        };
        let first = load();
        let second = load();
        assert!(std::sync::Arc::ptr_eq(&first, &second));
        // A changed file identity cannot retain offsets from its predecessor.
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .expect("open writable");
        file.set_len(file.metadata().expect("metadata").len() + 1)
            .expect("change length");
        let third = load();
        assert!(!std::sync::Arc::ptr_eq(&first, &third));
    }

    /// Three columns, the last one wide (`body_bytes` of incompressible text
    /// per row), 256 rows in 32-row blocks: the fixture for the tests that
    /// prove a column the scan does not need is passed over rather than read.
    fn write_wide_segment(
        directory: &std::path::Path,
        body_bytes: u64,
    ) -> (TableSchema, super::SegmentMeta) {
        let schema = TableSchema::new(
            1,
            vec![
                Column::new(1, "id", DataType::UInt64, false),
                Column::new(2, "code", DataType::Utf8, true),
                Column::new(3, "body", DataType::Utf8, true),
            ],
        )
        .expect("schema");
        let rows = (0..256_u64)
            .map(|id| {
                let body: String = (0..body_bytes)
                    .map(|i| {
                        let mixed = (id + 1).wrapping_mul(0x9E37_79B9).wrapping_add(i * 7919);
                        char::from(b'a' + u8::try_from(mixed % 26).expect("letter"))
                    })
                    .collect();
                StoredRow::new(
                    PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key"),
                    vec![
                        Value::UInt64(id),
                        Value::Utf8(format!("c{id}")),
                        Value::Utf8(body),
                    ],
                    1,
                    false,
                )
            })
            .collect::<Vec<_>>();
        let meta = write(directory, 1, &schema, &rows, 32, Compression::None, true)
            .expect("write segment");
        (schema, meta)
    }

    /// A column the scan does not project is passed over, not read: its
    /// blocks are neither loaded nor checksummed. A wide column (large
    /// text) therefore costs a key lookup or a narrow projection nothing
    /// beyond a few bytes per block, and only a scan that decodes it sees
    /// its checksum.
    #[test]
    fn unprojected_columns_are_skipped_not_read() {
        let directory = tempfile::tempdir().expect("tempdir");
        let (schema, meta) = write_wide_segment(directory.path(), 2048);

        // Flip bytes in the middle of the file: the wide column holds well
        // over 90% of it, so the damage lands in one of its payloads.
        let path = directory.path().join(&meta.file_name);
        let mut bytes = std::fs::read(&path).expect("read segment");
        let middle = bytes.len() / 2;
        for byte in &mut bytes[middle..middle + 64] {
            *byte ^= 0xFF;
        }
        std::fs::write(&path, &bytes).expect("rewrite segment");

        let budget_cell = std::sync::atomic::AtomicUsize::new(0);
        let budget = ScanMemoryBudget::new(&budget_cell, usize::MAX);
        let start = PrimaryKey::new(vec![KeyPart::UInt64(40)]).expect("key");
        let end = PrimaryKey::new(vec![KeyPart::UInt64(45)]).expect("key");
        let headers =
            super::read_row_headers_range(directory.path(), &meta, &schema, &start, &end, &budget)
                .expect("row headers never touch user columns");
        assert_eq!(headers.rows.len(), 6);
        assert_eq!(headers.stats.read, 1, "one key block holds 40..=45");

        let narrow = read_projected_column_ranges(
            directory.path(),
            &meta,
            &schema,
            &[0, 1],
            std::slice::from_ref(&(40..46_usize)),
            &budget,
        )
        .expect("a narrow projection skips the damaged column");
        assert_eq!(narrow.columns[0].len(), 6);
        assert_eq!(
            narrow.blocks_pruned,
            7 * 2,
            "the other blocks of both columns"
        );

        let wide = read_projected_column_ranges(
            directory.path(),
            &meta,
            &schema,
            &[2],
            std::slice::from_ref(&(0..256_usize)),
            &budget,
        );
        let Err(error) = wide else {
            panic!("decoding the damaged column must fail its checksum");
        };
        assert!(
            error.to_string().contains("block checksum mismatch"),
            "{error}"
        );
    }

    /// A key range touches a run of blocks; the row-header pass reads that
    /// run and nothing else. The budget it needs is sized by the run, not by
    /// the segment, so a lookup on a large segment fits a small budget.
    #[test]
    fn a_key_lookup_reads_and_reserves_for_the_blocks_it_touches() {
        let directory = tempfile::tempdir().expect("tempdir");
        let schema = TableSchema::new(
            1,
            vec![
                Column::new(1, "id", DataType::UInt64, false),
                Column::new(2, "amount", DataType::Int64, true),
            ],
        )
        .expect("schema");
        let rows = (0..200_000_u64)
            .map(|id| {
                StoredRow::new(
                    PrimaryKey::new(vec![KeyPart::UInt64(id * 2)]).expect("key"),
                    vec![
                        Value::UInt64(id * 2),
                        Value::Int64(i64::try_from(id % 7).expect("small")),
                    ],
                    1,
                    false,
                )
            })
            .collect::<Vec<_>>();
        let meta = write(
            directory.path(),
            1,
            &schema,
            &rows,
            4096,
            Compression::Lz4,
            true,
        )
        .expect("write segment");
        let blocks = 200_000_usize.div_ceil(4096);
        let key = |value: u64| PrimaryKey::new(vec![KeyPart::UInt64(value)]).expect("key");
        // Reserving headers for the whole segment would need tens of
        // megabytes; two blocks fit in a few.
        let limit = 4 * 1024 * 1024;
        let lookup = |start: u64, end: u64| {
            let cell = std::sync::atomic::AtomicUsize::new(0);
            let budget = ScanMemoryBudget::new(&cell, limit);
            super::read_row_headers_range(
                directory.path(),
                &meta,
                &schema,
                &key(start),
                &key(end),
                &budget,
            )
        };

        // Inside one block, in the middle of the segment.
        let middle = lookup(100_000, 100_020).expect("middle lookup");
        assert_eq!(middle.rows.len(), 11);
        assert_eq!(middle.rows[0].physical_index, 50_000);
        assert_eq!(middle.stats.read, 1);
        assert_eq!(middle.stats.pruned, blocks - 1);
        assert!(middle.reserved_bytes < limit);

        // Straddling a block boundary: rows 4095 and 4096 are keys 8190, 8192.
        let straddle = lookup(8_190, 8_192).expect("straddling lookup");
        assert_eq!(straddle.rows.len(), 2);
        assert_eq!(straddle.stats.read, 2);

        // The last, short block, and a key past the end of it.
        let tail = lookup(399_990, 500_000).expect("tail lookup");
        assert_eq!(tail.rows.len(), 5);
        assert_eq!(tail.rows[4].physical_index, 199_999);
        assert_eq!(tail.stats.read, 1);

        // Odd keys are absent: the block is read, nothing qualifies.
        assert!(lookup(101, 101).expect("absent key").rows.is_empty());

        // Beyond either end nothing is read at all.
        let beyond = lookup(400_001, 400_002).expect("beyond the end");
        assert!(beyond.rows.is_empty());
        assert_eq!(beyond.stats.read, 0);
        assert_eq!(beyond.stats.pruned, blocks);
        assert_eq!(beyond.reserved_bytes, 0);
    }

    /// A header stream seeks to the block a lower bound falls in; the rows
    /// before it are never read yet keep their physical indices.
    #[test]
    fn a_header_stream_seeks_to_its_lower_bound() {
        let directory = tempfile::tempdir().expect("tempdir");
        let (schema, meta) = write_wide_segment(directory.path(), 64);
        let key = |value: u64| PrimaryKey::new(vec![KeyPart::UInt64(value)]).expect("key");

        let mut stream =
            super::SegmentRowStream::open_headers(directory.path(), &meta, &schema).expect("open");
        stream.skip_to_key(&meta, &key(100)).expect("seek");
        let head = stream.next_header().expect("read").expect("a row");
        assert_eq!(head.key, key(96), "the block holding 100 starts at 96");
        assert_eq!(head.physical_index, 96);
        let mut count = 1;
        while stream.next_header().expect("read").is_some() {
            count += 1;
        }
        assert_eq!(count, 256 - 96, "the rest of the segment follows");

        let mut past =
            super::SegmentRowStream::open_headers(directory.path(), &meta, &schema).expect("open");
        past.skip_to_key(&meta, &key(1_000))
            .expect("seek past the end");
        assert!(past.next_header().expect("read").is_none());

        let mut before =
            super::SegmentRowStream::open_headers(directory.path(), &meta, &schema).expect("open");
        before
            .skip_to_key(&meta, &key(0))
            .expect("seek to the start");
        assert_eq!(
            before
                .next_header()
                .expect("read")
                .expect("a row")
                .physical_index,
            0
        );

        let mut late =
            super::SegmentRowStream::open_headers(directory.path(), &meta, &schema).expect("open");
        late.next_header().expect("read");
        assert!(
            late.skip_to_key(&meta, &key(100)).is_err(),
            "seeking after reading is refused"
        );
    }

    /// The memory budget sees only what is read. With a budget smaller than
    /// a single block of the wide column, the key lookup, the narrow ranged
    /// projection and late materialization of narrow columns all succeed,
    /// while decoding one wide block is refused: a skipped block reserves
    /// nothing.
    #[test]
    fn skipped_blocks_reserve_no_scan_memory() {
        let directory = tempfile::tempdir().expect("tempdir");
        // 32 rows of 8 KiB per block: one wide block is 256 KiB of payload.
        let (schema, meta) = write_wide_segment(directory.path(), 8192);
        let limit = 160 * 1024;

        let budget_cell = std::sync::atomic::AtomicUsize::new(0);
        let budget = ScanMemoryBudget::new(&budget_cell, limit);
        let start = PrimaryKey::new(vec![KeyPart::UInt64(100)]).expect("key");
        let end = PrimaryKey::new(vec![KeyPart::UInt64(103)]).expect("key");
        let headers =
            super::read_row_headers_range(directory.path(), &meta, &schema, &start, &end, &budget)
                .expect("a key lookup fits a budget smaller than one wide block");
        assert_eq!(headers.rows.len(), 4);
        assert!(headers.reserved_bytes <= limit);

        let budget_cell = std::sync::atomic::AtomicUsize::new(0);
        let budget = ScanMemoryBudget::new(&budget_cell, limit);
        let narrow = read_projected_column_ranges(
            directory.path(),
            &meta,
            &schema,
            &[0, 1],
            std::slice::from_ref(&(100..104_usize)),
            &budget,
        )
        .expect("a narrow ranged projection fits");
        assert_eq!(narrow.columns[1].len(), 4);

        let budget_cell = std::sync::atomic::AtomicUsize::new(0);
        let budget = ScanMemoryBudget::new(&budget_cell, limit);
        let late = super::read_projected_rows(
            directory.path(),
            &meta,
            &schema,
            &[1, 0],
            &[101, 102, 250],
            &budget,
        )
        .expect("late materialization of narrow columns fits");
        assert_eq!(
            late.columns[0],
            vec![
                Value::Utf8("c101".to_owned()),
                Value::Utf8("c102".to_owned()),
                Value::Utf8("c250".to_owned()),
            ]
        );
        assert_eq!(late.columns[1][2], Value::UInt64(250));
        assert_eq!(late.blocks_decoded, 4, "two blocks for each of two columns");

        let budget_cell = std::sync::atomic::AtomicUsize::new(0);
        let budget = ScanMemoryBudget::new(&budget_cell, limit);
        let wide =
            super::read_projected_rows(directory.path(), &meta, &schema, &[2], &[101], &budget);
        assert!(
            matches!(wide, Err(crate::StoreError::MemoryLimitExceeded { .. })),
            "one wide block exceeds the budget"
        );
    }
}

#[cfg(test)]
mod native_units_tests {
    use pintail_types::{DataType, Value};

    use super::{
        ColumnSource, ColumnSpec, LogicalType, NativeUnits, StoreError, cell_for,
        probe_native_column,
    };

    fn rows_of(values: Vec<Value>) -> Vec<pintail_types::StoredRow> {
        values
            .into_iter()
            .enumerate()
            .map(|(index, value)| {
                let key = pintail_types::PrimaryKey::new(vec![pintail_types::KeyPart::Int64(
                    i64::try_from(index).expect("small index"),
                )])
                .expect("test key");
                pintail_types::StoredRow::new(key, vec![value], 1, false)
            })
            .collect()
    }

    #[test]
    fn eligible_types_map_to_native_units() {
        assert_eq!(
            NativeUnits::for_data_type(DataType::Date32),
            Some(NativeUnits::Date)
        );
        assert_eq!(
            NativeUnits::for_data_type(DataType::DateTime64 { fsp: 3 }),
            Some(NativeUnits::DateTime { fsp: 3 })
        );
        assert_eq!(
            NativeUnits::for_data_type(DataType::Decimal {
                precision: 18,
                scale: 2
            }),
            Some(NativeUnits::Decimal { scale: 2 })
        );
        // i64 cannot carry every precision-19 value: stays on text.
        assert_eq!(
            NativeUnits::for_data_type(DataType::Decimal {
                precision: 19,
                scale: 2
            }),
            None
        );
        assert_eq!(NativeUnits::for_data_type(DataType::Utf8), None);
    }

    #[test]
    fn the_zero_date_has_units_that_spell_it_back() {
        let date = NativeUnits::Date;
        assert_eq!(date.parse_exact("0000-00-00"), None);
        assert_eq!(
            date.parse_units("0000-00-00"),
            Some(pintail_types::ZERO_DATE_DAYS)
        );
        assert_eq!(
            date.format(pintail_types::ZERO_DATE_DAYS).as_deref(),
            Some("0000-00-00")
        );
        assert_eq!(
            date.parse_units("2024-02-29"),
            date.parse_exact("2024-02-29")
        );
        for partial in ["2024-00-15", "2024-01-00", "2023-02-29"] {
            assert_eq!(date.parse_units(partial), None, "{partial}");
        }
        let datetime = NativeUnits::DateTime { fsp: 3 };
        assert_eq!(
            datetime.parse_units("0000-00-00 00:00:00.000"),
            Some(pintail_types::ZERO_DATETIME_MICROS)
        );
        // Only at the column's own precision, as every other value.
        for other in [
            "0000-00-00 00:00:00",
            "0000-00-00 00:00:00.0",
            "0000-00-00 00:00:01.000",
        ] {
            assert_eq!(datetime.parse_units(other), None, "{other}");
        }
        assert_eq!(
            datetime
                .format(pintail_types::ZERO_DATETIME_MICROS)
                .as_deref(),
            Some("0000-00-00 00:00:00.000")
        );
        assert_eq!(
            NativeUnits::Decimal { scale: 2 }.parse_units("0000-00-00"),
            None
        );
    }

    #[test]
    fn parse_exact_requires_identical_round_trips() {
        let date = NativeUnits::Date;
        assert_eq!(date.parse_exact("2024-02-29"), Some(19_782));
        assert_eq!(date.format(19_782).as_deref(), Some("2024-02-29"));
        assert_eq!(date.parse_exact("2023-02-29"), None);

        let datetime = NativeUnits::DateTime { fsp: 3 };
        let micros = datetime
            .parse_exact("2023-06-15 12:34:56.123")
            .expect("canonical datetime");
        assert_eq!(
            datetime.format(micros).as_deref(),
            Some("2023-06-15 12:34:56.123")
        );
        // fsp-0 column cannot regenerate a fractional payload: rejected.
        assert_eq!(
            NativeUnits::DateTime { fsp: 0 }.parse_exact("2023-06-15 12:34:56.123"),
            None
        );

        let decimal = NativeUnits::Decimal { scale: 2 };
        assert_eq!(decimal.parse_exact("123.45"), Some(12_345));
        assert_eq!(decimal.parse_exact("-0.05"), Some(-5));
        // "123.4" parses but formats back as "123.40": not canonical input.
        assert_eq!(decimal.parse_exact("123.4"), None);
    }

    /// The exact parse decides from the text's shape what its definition
    /// decides by formatting the units back; the two must agree on every
    /// text, canonical or not.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn parse_exact_agrees_with_the_round_trip_it_stands_for() {
        // Every calendar day the canonical text can carry, and the same
        // days as datetimes at each precision.
        let first = pintail_types::parse_date_days("0000-01-01").expect("first day");
        let last = pintail_types::parse_date_days("9999-12-31").expect("last day");
        for days in first..=last {
            let text = pintail_types::format_date_days(days).expect("in range");
            assert_eq!(NativeUnits::Date.parse_exact(&text), Some(days), "{text}");
            if days % 97 == 0 {
                for fsp in 0..=6_u8 {
                    let units = NativeUnits::DateTime { fsp };
                    for fraction in ["", ".0", ".5", ".123", ".000000", ".123456", ".1234567"] {
                        let text = format!("{text} 23:59:07{fraction}");
                        assert_eq!(
                            units.parse_exact(&text),
                            units.parse_round_trip(&text),
                            "{text} at fsp {fsp}"
                        );
                    }
                }
            }
        }
        let texts = [
            "",
            "-",
            "+",
            ".",
            "0",
            "-0",
            "+0",
            "00",
            "007",
            "7",
            "-7",
            "+7",
            "7.",
            ".7",
            "0.0",
            "-0.0",
            "0.00",
            "-0.00",
            "0.000",
            "1.5",
            "1.50",
            "1.500",
            "-1.50",
            "+1.50",
            "01.50",
            "1.5a",
            "1..50",
            "1.5.0",
            " 1.50",
            "1.50 ",
            "12345678901234567.89",
            "92233720368547758.07",
            "92233720368547758.08",
            "-92233720368547758.08",
            "-92233720368547758.09",
            "9223372036854775807",
            "9223372036854775808",
            "-9223372036854775808",
            "-9223372036854775809",
            "0.05",
            "-0.05",
            "100",
            "-100",
            "1e5",
            "0x10",
            "1,50",
            "2024-02-29",
            "2023-02-29",
            "2024-2-29",
            "2024-02-29 ",
            "0000-00-00",
            "2024-13-01",
            "2024-00-10",
            "2024-02-30",
            "1969-12-31",
            "2024-02-29 00:00:00",
            "2024-02-29 24:00:00",
            "2024-02-29 23:60:00",
            "2024-02-29 23:59:60",
            "2024-02-29T23:59:59",
            "2024-02-29 23:59:59.",
            "2024-02-29 23:59:59.1",
            "2024-02-29 23:59:59.12",
            "2024-02-29 23:59:59.120",
            "2024-02-29 23:59:59.1200000",
            "1969-12-31 23:59:59.999999",
            "0000-01-01 00:00:00",
            "9999-12-31 23:59:59.999999",
        ];
        let mut kinds = vec![NativeUnits::Date];
        kinds.extend((0..=7_u8).map(|fsp| NativeUnits::DateTime { fsp }));
        kinds.extend([0_u8, 1, 2, 3, 6, 18].map(|scale| NativeUnits::Decimal { scale }));
        for units in kinds {
            for text in texts {
                assert_eq!(
                    units.parse_exact(text),
                    units.parse_round_trip(text),
                    "{text:?} as {units:?}"
                );
            }
        }
    }

    #[test]
    fn probe_accepts_nulls_and_rejects_mixed_columns() {
        let decimal = NativeUnits::Decimal { scale: 2 };
        let rows = rows_of(vec![
            Value::Utf8("1.50".to_owned()),
            Value::Null,
            Value::Utf8("-2.25".to_owned()),
        ]);
        assert_eq!(
            probe_native_column(decimal, &rows, 0),
            Some(vec![Some(150), None, Some(-225)])
        );
        let rows = rows_of(vec![
            Value::Utf8("1.50".to_owned()),
            Value::Utf8("not-a-decimal".to_owned()),
        ]);
        assert_eq!(probe_native_column(decimal, &rows, 0), None);
    }

    #[test]
    fn a_native_column_refuses_a_value_its_units_cannot_carry() {
        // The probe never admits such a value, so reaching the writer with
        // one means the two disagree. The segment is refused with the column
        // named, rather than the writing thread dying on an assertion.
        let spec = ColumnSpec {
            id: 7,
            logical_type: LogicalType::Int64,
            source: ColumnSource::Value(0),
            native: Some(NativeUnits::Decimal { scale: 2 }),
        };
        let rows = rows_of(vec![Value::Utf8("123.4".to_owned())]);
        let Err(error) = cell_for(&spec, &rows[0]) else {
            panic!("a value outside the units is refused");
        };
        let StoreError::FormatLimit(message) = error else {
            panic!("a value the format cannot carry is a format limit");
        };
        assert!(message.contains("column 7"), "{message}");
        assert!(message.contains("Decimal"), "{message}");
    }
}

#[cfg(test)]
mod delta_direct_tests {
    use super::*;

    fn check(logical_type: LogicalType, nullable: bool, ranges: Vec<(usize, usize)>) {
        let count = 4096_usize;
        let mut bitmap = vec![0_u8; count.div_ceil(8)];
        let cells: Vec<Cell> = (0..count)
            .filter_map(|row| {
                if nullable && (row % 11 == 0 || row + 1 == count) {
                    bitmap[row / 8] |= 1 << (row % 8);
                    return None;
                }
                Some(match logical_type {
                    LogicalType::Int64 => {
                        Cell::Int64(i64::try_from(row / 2).expect("small") - 1200)
                    }
                    LogicalType::UInt64 => {
                        Cell::UInt64((1_u64 << 63) + u64::try_from(row / 2).expect("small"))
                    }
                    _ => unreachable!(),
                })
            })
            .collect();
        let payload =
            encode_payload(logical_type, Encoding::DeltaBitPacked, &cells).expect("encode");
        let decoded = decode_payload(
            &payload,
            logical_type,
            Encoding::DeltaBitPacked,
            cells.len(),
        )
        .expect("general decode");
        let mut expected = ColumnBuilder::new_for_column(logical_type, None, count);
        let mut values = decoded.into_iter();
        for row in 0..count {
            let cell = if bitmap[row / 8] & (1 << (row % 8)) != 0 {
                Cell::Null
            } else {
                values.next().expect("value")
            };
            if ranges.iter().any(|&(lo, hi)| (lo..hi).contains(&row)) {
                expected.push(cell).expect("push");
            }
        }
        let mut actual = ColumnBuilder::new_for_column(logical_type, None, count);
        assert!(
            decode_int_payload_into(
                &payload,
                logical_type,
                Encoding::DeltaBitPacked,
                count,
                cells.len(),
                &bitmap,
                IntSink {
                    builder: &mut actual,
                    ranges: RangeCursor::new(ranges)
                }
            )
            .expect("direct decode")
        );
        assert_eq!(
            actual.finish().into_values(),
            expected.finish().into_values()
        );
    }

    #[test]
    fn a_delta_block_near_the_type_limit_takes_the_checked_path() {
        // Width one over 4,096 values could climb past i64::MAX from this
        // start, so the native prefix sum is not provable; the values
        // themselves stop ten short of the limit and must decode exactly.
        let count = 4_096_usize;
        let cells = (0..count)
            .map(|row| Cell::Int64(i64::MAX - 10 + i64::try_from(row.min(10)).expect("small")))
            .collect::<Vec<_>>();
        let payload =
            encode_payload(LogicalType::Int64, Encoding::DeltaBitPacked, &cells).expect("encode");
        let mut actual = ColumnBuilder::new_for_column(LogicalType::Int64, None, count);
        assert!(
            decode_int_payload_into(
                &payload,
                LogicalType::Int64,
                Encoding::DeltaBitPacked,
                count,
                count,
                &vec![0_u8; count.div_ceil(8)],
                IntSink {
                    builder: &mut actual,
                    ranges: RangeCursor::new(vec![(0, count)]),
                },
            )
            .expect("direct decode")
        );
        let mut expected = ColumnBuilder::new_for_column(LogicalType::Int64, None, count);
        for cell in cells {
            expected.push(cell).expect("push");
        }
        assert_eq!(
            actual.finish().into_values(),
            expected.finish().into_values()
        );
    }

    #[test]
    fn delta_signed_bulk_and_nullable_ranges_match_general_decode() {
        check(LogicalType::Int64, false, vec![(0, 4096)]);
        check(
            LogicalType::Int64,
            true,
            vec![(0, 13), (511, 1041), (3900, 4096)],
        );
    }

    #[test]
    fn delta_unsigned_bulk_and_nullable_ranges_match_general_decode() {
        check(LogicalType::UInt64, false, vec![(0, 4096)]);
        check(
            LogicalType::UInt64,
            true,
            vec![(0, 13), (511, 1041), (3900, 4096)],
        );
    }

    #[test]
    fn delta_overflow_in_an_unselected_suffix_is_rejected() {
        // A valid delta header whose increment overflows the first value.
        let mut payload = Encoder::new();
        payload.u64(u64::MAX);
        payload.u8(1);
        payload.bytes(&[1], "deltas").expect("payload");
        let payload = payload.finish();
        let mut builder = ColumnBuilder::new_for_column(LogicalType::UInt64, None, 1);
        assert!(
            decode_int_payload_into(
                &payload,
                LogicalType::UInt64,
                Encoding::DeltaBitPacked,
                2,
                2,
                &[0],
                IntSink {
                    builder: &mut builder,
                    ranges: RangeCursor::new(vec![(0, 1)])
                }
            )
            .is_err()
        );
    }
}

#[cfg(test)]
mod framed_block_tests {
    use std::{fmt::Write as _, time::Instant};

    use pintail_types::{Column, DataType, KeyPart, PrimaryKey, StoredRow, TableSchema, Value};

    use super::{Compression, ScanMemoryBudget, SegmentMeta, read_projected_column_ranges, write};

    fn schema() -> TableSchema {
        TableSchema::new(
            1,
            vec![
                Column::new(1, "id", DataType::UInt64, false),
                Column::new(2, "owner", DataType::UInt64, false),
                Column::new(3, "doc", DataType::Utf8, true),
            ],
        )
        .expect("schema")
    }

    /// A document of roughly `width` bytes that compresses the way stored
    /// JSON does: repeated keys, varying numbers and short strings.
    fn document(id: u64, width: usize) -> String {
        let mut text = String::from("[");
        let mut item = 0_u64;
        while text.len() < width {
            let mixed = id.wrapping_mul(0x9E37_79B9).wrapping_add(item * 7919);
            write!(
                text,
                "{{\"slot\":{item},\"score\":{},\"label\":\"k{}\",\"ok\":{}}},",
                mixed % 1000,
                mixed % 97,
                mixed.is_multiple_of(2)
            )
            .expect("write to a string");
            item += 1;
        }
        text.push(']');
        text
    }

    fn rows(count: u64, width: usize) -> Vec<StoredRow> {
        (0..count)
            .map(|id| {
                let doc = if id % 13 == 5 {
                    Value::Null
                } else {
                    Value::Utf8(document(id, width))
                };
                StoredRow::new(
                    PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key"),
                    vec![Value::UInt64(id), Value::UInt64(id % 997), doc],
                    1,
                    false,
                )
            })
            .collect()
    }

    fn fetch(
        directory: &std::path::Path,
        meta: &SegmentMeta,
        ranges: &[std::ops::Range<usize>],
    ) -> Vec<Value> {
        let budget_cell = std::sync::atomic::AtomicUsize::new(0);
        let budget = ScanMemoryBudget::new(&budget_cell, usize::MAX);
        let mut fetch =
            read_projected_column_ranges(directory, meta, &schema(), &[2], ranges, &budget)
                .expect("ranged read");
        fetch.columns.remove(0).into_values()
    }

    /// Every row pattern a sparse read can ask a framed block for: single
    /// rows, rows either side of a frame edge, nulls, runs spanning frames,
    /// and whole blocks. Each answer must equal the rows as written, under
    /// both stored codecs a frame can carry.
    #[test]
    fn sparse_and_full_reads_of_framed_blocks_return_the_written_rows() {
        let rows = rows(3000, 900);
        let expected = rows
            .iter()
            .map(|row| row.values()[2].clone())
            .collect::<Vec<_>>();
        for compression in [
            Compression::AdaptiveLz4,
            Compression::Zstd,
            Compression::Lz4,
        ] {
            let directory = tempfile::tempdir().expect("tempdir");
            let meta = write(
                directory.path(),
                1,
                &schema(),
                &rows,
                1024,
                compression,
                true,
            )
            .expect("write segment");
            let bytes = std::fs::read(directory.path().join(&meta.file_name)).expect("bytes");
            assert_eq!(bytes[5], super::FORMAT_VERSION);
            let range_sets: Vec<Vec<std::ops::Range<usize>>> = vec![
                vec![0..1],
                vec![5..6],
                vec![34..38, 1023..1026, 2999..3000],
                (0..3000).step_by(97).map(|row| row..row + 1).collect(),
                vec![100..2100],
                vec![0..3000],
            ];
            for ranges in range_sets {
                let want = ranges
                    .iter()
                    .flat_map(|range| expected[range.clone()].iter().cloned())
                    .collect::<Vec<_>>();
                assert_eq!(fetch(directory.path(), &meta, &ranges), want, "{ranges:?}");
            }
        }
    }

    /// A sparse read of a framed block loads frames without the block
    /// checksum, so each frame carries its own: damage inside a frame a read
    /// selects must fail that read rather than return altered text.
    #[test]
    fn a_sparse_read_checks_each_frame_it_loads() {
        let rows = rows(3000, 900);
        let directory = tempfile::tempdir().expect("tempdir");
        let meta = write(
            directory.path(),
            1,
            &schema(),
            &rows,
            1024,
            Compression::AdaptiveLz4,
            true,
        )
        .expect("write segment");
        let path = directory.path().join(&meta.file_name);
        let mut bytes = std::fs::read(&path).expect("read segment");
        let middle = bytes.len() / 2;
        for byte in &mut bytes[middle..middle + 16] {
            *byte ^= 0x5A;
        }
        std::fs::write(&path, &bytes).expect("rewrite segment");
        let every_other = (0..3000_usize)
            .step_by(2)
            .map(|row| row..row + 1)
            .collect::<Vec<_>>();
        let budget_cell = std::sync::atomic::AtomicUsize::new(0);
        let budget = ScanMemoryBudget::new(&budget_cell, usize::MAX);
        let read = read_projected_column_ranges(
            directory.path(),
            &meta,
            &schema(),
            &[2],
            &every_other,
            &budget,
        );
        let Err(error) = read else {
            panic!("a damaged frame must fail the read");
        };
        assert!(error.to_string().contains("checksum mismatch"), "{error}");
    }

    /// Before/after measurement for a wide text column: a sparse fetch of
    /// about one row in 700 spread over every block, and a full-column read,
    /// against the same rows written as unframed (v4) and framed (v5)
    /// segments. `cargo test -p pintail-store --release framed_block_tests
    /// -- --ignored --nocapture`.
    #[test]
    #[ignore = "measurement"]
    fn measure_sparse_and_full_reads_of_a_wide_text_column() {
        let rows = rows(98_304, 1100);
        let sparse = (0..98_304_usize)
            .step_by(1031)
            .map(|row| row..row + 1)
            .collect::<Vec<_>>();
        for compression in [Compression::AdaptiveLz4, Compression::Zstd] {
            for version in [4_u8, 5] {
                super::WRITTEN_FORMAT_VERSION.with(|written| written.set(version));
                let directory = tempfile::tempdir().expect("tempdir");
                let meta = write(
                    directory.path(),
                    1,
                    &schema(),
                    &rows,
                    16_384,
                    compression,
                    true,
                )
                .expect("write segment");
                super::WRITTEN_FORMAT_VERSION.with(|written| written.set(super::FORMAT_VERSION));
                let size = std::fs::metadata(directory.path().join(&meta.file_name))
                    .expect("metadata")
                    .len();
                let time = |ranges: &[std::ops::Range<usize>]| {
                    let mut best = f64::MAX;
                    for _ in 0..7 {
                        let started = Instant::now();
                        let values = fetch(directory.path(), &meta, ranges);
                        best = best.min(started.elapsed().as_secs_f64() * 1e3);
                        assert_eq!(
                            values.len(),
                            ranges.iter().map(std::ops::Range::len).sum::<usize>()
                        );
                    }
                    best
                };
                let sparse_ms = time(&sparse);
                let full_ms = time(std::slice::from_ref(&(0..98_304)));
                println!(
                    "{compression:?} v{version}: {size} bytes, sparse {} rows {sparse_ms:.2} ms, full column {full_ms:.2} ms",
                    sparse.len()
                );
            }
        }
    }
}

#[cfg(test)]
mod packed_decode_tests {
    use super::*;

    fn bitmap_for(count: usize, nullable: bool) -> Vec<u8> {
        let mut bitmap = vec![0_u8; count.div_ceil(8)];
        if nullable {
            for row in (0..count).filter(|row| row % 7 == 3) {
                bitmap[row / 8] |= 1 << (row % 8);
            }
        }
        bitmap
    }

    fn selected(ranges: &[(usize, usize)], row: usize) -> bool {
        ranges.iter().any(|&(lo, hi)| (lo..hi).contains(&row))
    }

    #[test]
    fn partial_ranges_of_packed_integers_match_the_general_decode() {
        let count = 5_000_usize;
        let bitmap = bitmap_for(count, false);
        for logical_type in [LogicalType::Int64, LogicalType::UInt64] {
            let cells = (0..count)
                .map(|row| {
                    let spread = u64::try_from(row * 7_919 % 2_000_003).expect("small");
                    match logical_type {
                        LogicalType::Int64 => {
                            Cell::Int64(i64::try_from(spread).expect("small") - 900_000)
                        }
                        _ => Cell::UInt64(u64::MAX - 3_000_000 + spread),
                    }
                })
                .collect::<Vec<_>>();
            let payload =
                encode_payload(logical_type, Encoding::BitPacked, &cells).expect("encode");
            for ranges in [
                vec![(0, 1)],
                vec![(3, 64), (64, 65), (700, 4_999)],
                vec![(10, 20), (4_990, 6_000)],
            ] {
                let mut expected = ColumnBuilder::new_for_column(logical_type, None, count);
                for (row, cell) in cells.iter().enumerate() {
                    if selected(&ranges, row) {
                        expected.push(cell.clone()).expect("push");
                    }
                }
                let mut actual = ColumnBuilder::new_for_column(logical_type, None, count);
                assert!(
                    decode_int_payload_into(
                        &payload,
                        logical_type,
                        Encoding::BitPacked,
                        count,
                        count,
                        &bitmap,
                        IntSink {
                            builder: &mut actual,
                            ranges: RangeCursor::new(ranges.clone()),
                        },
                    )
                    .expect("direct decode")
                );
                assert_eq!(
                    actual.finish().into_values(),
                    expected.finish().into_values(),
                    "{ranges:?}"
                );
            }
        }
    }
}

#[cfg(test)]
mod bit_packed_selection_tests {
    use super::*;

    /// A partly selected bit-packed block decodes into the builder exactly
    /// as the general decode followed by the same selection does.
    fn check(logical_type: LogicalType, nullable: bool, value: fn(usize) -> Cell) {
        let count = 4_100_usize;
        let scattered: Vec<(usize, usize)> = (0..count)
            .filter(|row| (row * 7_919) % 5 == 0)
            .map(|row| (row, row + 1))
            .collect();
        let selections = [
            scattered,
            vec![(0, 1), (63, 65), (130, 900), (4_095, count)],
            vec![(1_000, 1_001)],
            vec![(64, 128), (4_096, 4_200)],
            Vec::new(),
        ];
        let mut bitmap = vec![0_u8; count.div_ceil(8)];
        let cells: Vec<Cell> = (0..count)
            .filter_map(|row| {
                if nullable && row % 13 == 0 {
                    bitmap[row / 8] |= 1 << (row % 8);
                    return None;
                }
                Some(value(row))
            })
            .collect();
        let payload = encode_payload(logical_type, Encoding::BitPacked, &cells).expect("encode");
        let decoded = decode_payload(&payload, logical_type, Encoding::BitPacked, cells.len())
            .expect("general decode");
        for ranges in selections {
            let mut expected = ColumnBuilder::new_for_column(logical_type, None, count);
            let mut values = decoded.clone().into_iter();
            for row in 0..count {
                let cell = if bitmap[row / 8] & (1 << (row % 8)) != 0 {
                    Cell::Null
                } else {
                    values.next().expect("value")
                };
                if ranges.iter().any(|&(lo, hi)| (lo..hi).contains(&row)) {
                    expected.push(cell).expect("push");
                }
            }
            let mut actual = ColumnBuilder::new_for_column(logical_type, None, count);
            assert!(
                decode_int_payload_into(
                    &payload,
                    logical_type,
                    Encoding::BitPacked,
                    count,
                    cells.len(),
                    &bitmap,
                    IntSink {
                        builder: &mut actual,
                        ranges: RangeCursor::new(ranges.clone())
                    }
                )
                .expect("direct decode")
            );
            assert_eq!(
                actual.finish().into_values(),
                expected.finish().into_values(),
                "nullable {nullable} ranges {}",
                ranges.len()
            );
        }
    }

    #[test]
    fn signed_blocks_select_rows_exactly() {
        let small = |row: usize| Cell::Int64(i64::try_from(row * 37 % 1_901).expect("small") - 900);
        check(LogicalType::Int64, false, small);
        check(LogicalType::Int64, true, small);
        // The widest value the payload could hold leaves i64: the checked
        // row walk places these instead.
        let near_top =
            |row: usize| Cell::Int64(i64::MAX - i64::try_from(row % 3_000).expect("small"));
        check(LogicalType::Int64, false, near_top);
    }

    #[test]
    fn unsigned_blocks_select_rows_exactly() {
        let wide = |row: usize| Cell::UInt64((1_u64 << 63) + (row as u64 * 7_919) % 100_003);
        check(LogicalType::UInt64, false, wide);
        check(LogicalType::UInt64, true, wide);
        let near_top = |row: usize| Cell::UInt64(u64::MAX - (row as u64 % 3_000));
        check(LogicalType::UInt64, false, near_top);
    }
}

#[cfg(test)]
mod null_count_tests {
    use super::covered_null_count;

    #[test]
    fn counts_only_the_covered_rows_eight_bytes_at_a_time() {
        for bytes in [0_usize, 1, 7, 8, 9, 17, 64] {
            let bitmap: Vec<u8> = (0..bytes)
                .map(|index| u8::try_from((index * 151 + 7) % 256).expect("byte"))
                .collect();
            for row_count in 0..=bytes * 8 {
                let expected: usize = (0..row_count)
                    .filter(|row| bitmap[row / 8] >> (row % 8) & 1 == 1)
                    .count();
                assert_eq!(
                    covered_null_count(&bitmap, row_count),
                    expected,
                    "bytes {bytes} rows {row_count}"
                );
            }
        }
    }
}

/// [`check_every_byte`] over segments as merges, flushes and earlier
/// releases leave them. A backup refuses what it refuses, so a healthy
/// segment of any shape has to pass.
#[cfg(test)]
mod whole_file_tests {
    use std::{collections::BTreeSet, path::Path};

    use pintail_types::{Column, DataType, KeyPart, PrimaryKey, StoredRow, TableSchema, Value};

    use super::{
        COLUMN_DESCRIPTOR_LENGTH, CURRENT_FORMAT_VERSION, Compression, Encoding, FooterLayout,
        POSTINGS_VERSION, SegmentMeta, check_every_byte, check_footer, write,
        write_format_version_for_test,
    };

    fn schema() -> TableSchema {
        TableSchema::new(
            1,
            vec![
                Column::new(1, "id", DataType::UInt64, false),
                Column::new(2, "owner", DataType::UInt64, false),
                Column::new(3, "kind", DataType::Utf8, false),
                Column::new(4, "constant", DataType::Int64, false),
                Column::new(5, "scattered", DataType::Int64, true),
                Column::new(6, "ratio", DataType::Float64, true),
                Column::new(7, "at", DataType::DateTime64 { fsp: 3 }, true),
                Column::new(
                    8,
                    "price",
                    DataType::Decimal {
                        precision: 12,
                        scale: 2,
                    },
                    false,
                ),
                Column::new(9, "document", DataType::Utf8, true),
                Column::new(10, "nothing", DataType::Utf8, true),
            ],
        )
        .expect("schema")
    }

    /// Rows whose columns are, in turn, sequential, few-valued, constant,
    /// scattered, long and empty, with NULLs and deletes among them.
    fn rows(count: u64) -> Vec<StoredRow> {
        (0..count)
            .map(|id| {
                let mixed = id.wrapping_mul(0x9E37_79B9_7F4A_7C15);
                let nullable = |value: Value| if id % 7 == 3 { Value::Null } else { value };
                StoredRow::new(
                    PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key"),
                    vec![
                        Value::UInt64(id),
                        Value::UInt64(id % 13),
                        Value::Utf8(format!("kind {}", id % 5)),
                        Value::Int64(4),
                        nullable(Value::Int64(i64::from_le_bytes(mixed.to_le_bytes()))),
                        nullable(Value::Float64(pintail_types::Float64::new(f64::from(
                            u32::try_from(mixed >> 40).expect("fits"),
                        )))),
                        nullable(Value::Utf8(format!(
                            "2026-03-{:02} 10:{:02}:00.125",
                            1 + id % 28,
                            id % 60
                        ))),
                        Value::Utf8(format!("{}.{:02}", mixed % 100_000, id % 100)),
                        nullable(Value::Utf8(
                            format!("{{\"score\":{mixed},\"slot\":{id}}}").repeat(40),
                        )),
                        Value::Null,
                    ],
                    1 + id % 3,
                    id % 31 == 30,
                )
            })
            .collect()
    }

    fn layout(path: &Path, meta: &SegmentMeta) -> FooterLayout {
        check_footer(path, meta).expect("footer").layout
    }

    /// The encoding and compression of every block, and the most blocks one
    /// column has.
    fn blocks(path: &Path, layout: &FooterLayout) -> (BTreeSet<(u8, u8)>, u32) {
        let bytes = std::fs::read(path).expect("segment");
        let (mut kinds, mut most) = (BTreeSet::new(), 0);
        for offset in &layout.column_offsets {
            let start = usize::try_from(*offset).expect("fits") + COLUMN_DESCRIPTOR_LENGTH;
            let mut column = crate::codec::Decoder::new(&bytes[start - 4..]);
            let count = column.u32().expect("blocks");
            most = most.max(count);
            for _ in 0..count {
                let mut block = crate::codec::Decoder::new(column.bytes().expect("payload"));
                column.u64().expect("checksum");
                block.u32().expect("rows");
                block.bytes().expect("null bitmap");
                kinds.insert((
                    block.u8().expect("encoding"),
                    block.u8().expect("compression"),
                ));
            }
        }
        (kinds, most)
    }

    #[test]
    fn a_healthy_segment_of_every_format_and_shape_passes() {
        crate::store::side_index::override_side_index(Some(true));
        let schema = schema();
        let rows = rows(1_000);
        let mut seen = BTreeSet::new();
        for version in 1..=CURRENT_FORMAT_VERSION {
            let scratch = tempfile::tempdir().expect("scratch");
            crate::store::side_index::note_useful(scratch.path(), 2);
            crate::store::side_index::note_useful(scratch.path(), 3);
            write_format_version_for_test(version);
            let mut id = 0;
            for compression in [
                Compression::Lz4,
                Compression::AdaptiveLz4,
                Compression::Zstd,
            ] {
                for block_rows in [1, 7, 128, 4_096] {
                    id += 1;
                    let meta = write(
                        scratch.path(),
                        id,
                        &schema,
                        &rows,
                        block_rows,
                        compression,
                        false,
                    )
                    .expect("write");
                    let path = scratch.path().join(&meta.file_name);
                    let layout = layout(&path, &meta);
                    assert_eq!(
                        layout.postings.len(),
                        if version >= POSTINGS_VERSION { 2 } else { 0 }
                    );
                    let (kinds, most) = blocks(&path, &layout);
                    assert_eq!(most as usize, rows.len().div_ceil(block_rows));
                    seen.extend(kinds);
                    if let Err(refused) = check_every_byte(&path, &meta) {
                        panic!("version {version}, {block_rows} rows a block: {refused}");
                    }
                }
            }
            write_format_version_for_test(CURRENT_FORMAT_VERSION);
        }
        crate::store::side_index::override_side_index(None);
        let encodings = seen.iter().map(|kind| kind.0).collect::<BTreeSet<_>>();
        for encoding in [
            Encoding::Plain,
            Encoding::Dictionary,
            Encoding::RunLength,
            Encoding::BitPacked,
            Encoding::DeltaBitPacked,
            Encoding::NarrowDictionary,
        ] {
            let tag = encoding as u8;
            assert!(encodings.contains(&tag), "encoding {tag}");
        }
        let compressions = seen.iter().map(|kind| kind.1).collect::<BTreeSet<_>>();
        for compression in [
            Compression::None,
            Compression::Lz4,
            Compression::Zstd,
            Compression::Framed,
        ] {
            assert!(compressions.contains(&(compression as u8)));
        }
    }

    /// A byte changed in any block of a column of several, in either
    /// postings section or in what lies between them.
    #[test]
    fn a_byte_changed_in_a_later_block_or_the_postings_is_found() {
        crate::store::side_index::override_side_index(Some(true));
        let scratch = tempfile::tempdir().expect("scratch");
        crate::store::side_index::note_useful(scratch.path(), 2);
        crate::store::side_index::note_useful(scratch.path(), 3);
        let meta = write(
            scratch.path(),
            1,
            &schema(),
            &rows(200),
            32,
            Compression::AdaptiveLz4,
            false,
        )
        .expect("write");
        crate::store::side_index::override_side_index(None);
        let path = scratch.path().join(&meta.file_name);
        let whole = std::fs::read(&path).expect("segment");
        let postings = layout(&path, &meta).postings;
        let mut places = (0..whole.len()).step_by(37).collect::<Vec<_>>();
        for entry in &postings {
            let start = usize::try_from(entry.offset).expect("fits");
            let end = start + usize::try_from(entry.length).expect("fits");
            places.extend([start, usize::midpoint(start, end), end - 1]);
        }
        assert_eq!(postings.len(), 2);
        for place in places {
            let mut bytes = whole.clone();
            bytes[place] ^= 0x10;
            std::fs::write(&path, &bytes).expect("damage");
            assert!(check_every_byte(&path, &meta).is_err(), "byte {place}");
        }
        std::fs::write(&path, &whole).expect("repair");
        check_every_byte(&path, &meta).expect("whole again");
    }
}
