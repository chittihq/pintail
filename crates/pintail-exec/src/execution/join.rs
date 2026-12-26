//! Hash join, grace-partitioned join with spill, join key
//! normalization, and the nested-loop fallback.

use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering as AtomicOrdering},
    },
};

use pintail_sql::{BoundColumn, BoundExpr, BoundJoinKind, BoundOrderKey};
use pintail_types::{DataType, Value};

use crate::collation::Collation;

use rayon::prelude::*;

use super::sparse_keys::SparseKeyTable;
use super::{
    ExecError, HASH_ENTRY_OVERHEAD, JoinKeyMode, KeyForm, MemoryTracker, PullOperator,
    ScanProvider, WorkerWarnings, batch_row, compare_sort_values, estimated_batch_row_bytes,
    estimated_record_batch_bytes, estimated_row_payload_bytes, reserve_hash_map_entries,
    reserve_vec_elements, resolve_dependent_expr_subqueries, rows_to_columns,
};
use crate::{
    ColumnVector, RecordBatch, SPILL_SERVE_BATCH_ROWS,
    expression::{CompiledExpr, mysql_f64, predicate_truth},
    spill,
};

/// Hash tables the build side is split across.
///
/// Sized so a partition's table stays inside L2 for a build side of a few
/// hundred thousand rows, which is where the cache cost was measured.
pub(super) const BUILD_PARTITIONS: usize = 64;

/// The build side, split into independently-sized hash tables.
///
/// One table holding every key is what the profile objected to: joining on a
/// unique key puts a quarter of a million entries in it, and each insert lands
/// on a random slot in a structure far larger than L2. Holding everything else
/// fixed and varying only the number of distinct keys, the build phase read
/// 44.4ms against 28.9ms - 35% of it is the table's size rather than the work
/// per row.
///
/// Partitioning alone does not fix that: rows arrive in source order, so they
/// scatter across the partitions and miss just as often. The locality comes
/// from filling the partitions first and building their tables one at a time,
/// each small enough to stay in cache while it is written.
///
/// A resident build keeps its input's batches and maps each key to
/// references to its rows there; a grace partition read back from disk
/// holds its rows as values.
pub(super) struct PartitionedBuild<R = BuildRow> {
    partitions: Vec<JoinKeyMap<Vec<R>>>,
    /// Set once, after every build row was inserted, when the keys are a
    /// plain integer set spanning fewer than [`MAX_DENSE_SPAN`] values - or,
    /// built straight from a packed integer key column, any integer set.
    /// `get` and the other read accessors consult this first, trading a
    /// probe row's hash-and-compare for one bounds-checked array index.
    /// `partitions` is left as an emptied skeleton rather than cleared away,
    /// since nothing reads it again once this is `Some` - only the build
    /// phase (`entry_or_default`, `reserve_for_key`, `slot`, `drain`,
    /// `clear`) touches it, and that phase is over by the time this is set.
    dense: Option<DenseTable<R>>,
    /// The batches a resident build's row references point into.
    batches: Vec<RecordBatch>,
    /// About what one kept row holds, once the probe first asks. Summing
    /// the kept batches' sizes walks every value of a materialized column,
    /// and the probe asked for every chunk of output it built.
    kept_row_bytes: std::sync::OnceLock<usize>,
}

/// A dense build's buckets, laid out flat: no allocation per key, and a
/// probe's lookup is an index into `slots` and a slice of `rows`.
struct DenseTable<R> {
    keys: FlatKeys,
    /// Bucket `b` holds `rows[starts[b]..starts[b + 1]]`.
    starts: Vec<usize>,
    rows: Vec<R>,
}

/// How a flat table finds a key's bucket.
enum FlatKeys {
    /// Keys in a narrow range, addressed by their offset from `minimum`:
    /// `slots` holds one more than the index of the bucket each offset
    /// names, or zero where no key falls.
    Direct { minimum: i128, slots: Vec<u32> },
    /// Keys spread too widely for that, hashed.
    Sparse(SparseKeyTable),
}

impl<R> DenseTable<R> {
    fn buckets(&self) -> usize {
        self.starts.len().saturating_sub(1)
    }

    fn bucket(&self, index: usize) -> &[R] {
        &self.rows[self.starts[index]..self.starts[index + 1]]
    }

    /// The index of the bucket `key` names, if any.
    fn index(&self, key: &JoinHashKey) -> Option<usize> {
        self.find(integer_key(key)?)
    }

    /// The index of the bucket the integer `key` names, if any.
    #[inline]
    fn find(&self, key: i128) -> Option<usize> {
        match &self.keys {
            FlatKeys::Direct { minimum, slots } => {
                let offset = usize::try_from(key.checked_sub(*minimum)?).ok()?;
                let slot = *slots.get(offset)?;
                (slot != 0).then(|| slot as usize - 1)
            }
            FlatKeys::Sparse(table) => table.find(key),
        }
    }
}

/// A plain integer key's value; `None` for every other key form.
fn integer_key(key: &JoinHashKey) -> Option<i128> {
    match key {
        JoinHashKey::NegativeInteger(value) => Some(i128::from(*value)),
        JoinHashKey::NonNegativeInteger(value) => Some(i128::from(*value)),
        _ => None,
    }
}

/// A resident build row: its batch among the build's kept batches, and its
/// row in that batch.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct BuildRow {
    batch: u32,
    row: u32,
}

impl PartitionedBuild<BuildRow> {
    /// Keeps `batch` for the rows about to reference it: its index.
    fn keep(&mut self, batch: RecordBatch) -> Result<u32, ExecError> {
        let index = u32::try_from(self.batches.len()).map_err(|_| {
            ExecError::InvalidBatch("a join build holds more batches than it can address")
        })?;
        self.batches.push(batch);
        Ok(index)
    }

    /// Column `column` of `row`.
    pub(super) fn value(&self, row: BuildRow, column: usize) -> Option<&Value> {
        self.batches
            .get(row.batch as usize)?
            .column(column)?
            .value(row.row as usize)
    }

    /// About what one row of the build holds.
    fn row_bytes(&self) -> usize {
        *self.kept_row_bytes.get_or_init(|| {
            let rows = self
                .batches
                .iter()
                .map(RecordBatch::row_count)
                .sum::<usize>();
            self.batches
                .iter()
                .map(RecordBatch::estimated_bytes)
                .sum::<usize>()
                / rows.max(1)
        })
    }

    /// Each build column across the kept batches, as gather sources.
    fn sources(&self, column: usize) -> Result<Vec<&ColumnVector>, ExecError> {
        self.batches
            .iter()
            .map(|batch| {
                batch.column(column).ok_or(ExecError::InvalidBatch(
                    "join output is outside a build column",
                ))
            })
            .collect()
    }
}

impl<R> PartitionedBuild<R> {
    fn with_partitions(count: usize) -> Self {
        Self {
            partitions: (0..count.max(1)).map(|_| JoinKeyMap::default()).collect(),
            dense: None,
            batches: Vec::new(),
            kept_row_bytes: std::sync::OnceLock::new(),
        }
    }

    pub(super) fn slot(&self, key: &JoinHashKey) -> usize {
        use std::hash::BuildHasher as _;
        if self.partitions.len() == 1 {
            return 0;
        }
        // Remixed: the partition's own table indexes by the low bits of the
        // same hash, and a partition chosen by those bits would leave every
        // key in it on one sixty-fourth of its slots.
        let hash = crate::batch::mix64(JoinKeyHashing::default().hash_one(key));
        #[allow(clippy::cast_possible_truncation)] // modulo the count keeps any width
        {
            (hash as usize) % self.partitions.len()
        }
    }

    pub(super) fn get(&self, key: &JoinHashKey) -> Option<&[R]> {
        if let Some(dense) = &self.dense {
            return dense.index(key).map(|index| dense.bucket(index));
        }
        self.partitions[self.slot(key)].get(key).map(Vec::as_slice)
    }

    /// Like [`Self::get`], but also returns the bucket's index in the order
    /// [`Self::values`] yields them, which a caller can use to keep its own
    /// array (one entry per distinct key, built once) aligned to this bucket:
    /// the fused join-aggregate's precomputed group indexes, in particular.
    /// `None` whenever `get` would return through the hashed path instead.
    pub(super) fn dense_get(&self, key: &JoinHashKey) -> Option<(usize, &[R])> {
        let dense = self.dense.as_ref()?;
        let index = dense.index(key)?;
        Some((index, dense.bucket(index)))
    }

    /// The dense table's smallest key and, per offset from it, one more than
    /// the index of the bucket that key names - zero where none does - once
    /// [`Self::is_dense`].
    pub(super) fn dense_layout(&self) -> Option<(i128, &[u32])> {
        match &self.dense.as_ref()?.keys {
            FlatKeys::Direct { minimum, slots } => Some((*minimum, slots.as_slice())),
            FlatKeys::Sparse(_) => None,
        }
    }

    /// The hashed key table of a flat build whose keys are too widely
    /// spread to address directly; its entries are bucket indexes.
    pub(super) fn sparse_layout(&self) -> Option<&SparseKeyTable> {
        match &self.dense.as_ref()?.keys {
            FlatKeys::Direct { .. } => None,
            FlatKeys::Sparse(table) => Some(table),
        }
    }

    /// The bucket the integer `key` names in a flat build, with its index
    /// as [`Self::dense_get`] gives it.
    #[inline]
    pub(super) fn flat_find(&self, key: i128) -> Option<(usize, &[R])> {
        let dense = self.dense.as_ref()?;
        let index = dense.find(key)?;
        Some((index, dense.bucket(index)))
    }

    pub(super) const fn is_dense(&self) -> bool {
        self.dense.is_some()
    }

    /// Moves every bucket into a flat, densely-addressable table when the
    /// build key is a plain integer whose span fits [`MAX_DENSE_SPAN`] -
    /// `MySQL` auto-increment keys make this the common case, not the
    /// exception. Idempotent; a no-op once already dense. Must run only
    /// after every insert for this build is done: nothing re-populates
    /// `partitions` afterward.
    pub(super) fn finalize_dense(&mut self) {
        if self.dense.is_some() || self.is_empty() {
            return;
        }
        let mut min = i128::MAX;
        let mut max = i128::MIN;
        for key in self.keys() {
            let Some(value) = integer_key(key) else {
                return;
            };
            min = min.min(value);
            max = max.max(value);
        }
        if max - min >= MAX_DENSE_SPAN {
            return;
        }
        let span = usize::try_from(max - min).expect("bounded span") + 1;
        let buckets = self.len();
        let mut slots = vec![0_u32; span];
        let mut table = DenseTable {
            keys: FlatKeys::Direct {
                minimum: min,
                slots: Vec::new(),
            },
            starts: Vec::with_capacity(buckets + 1),
            rows: Vec::with_capacity(self.values().map(<[R]>::len).sum()),
        };
        for partition in &mut self.partitions {
            for (key, bucket) in std::mem::take(partition) {
                let value = integer_key(&key).expect("verified integer keys above");
                let offset = usize::try_from(value - min).expect("within span");
                table.starts.push(table.rows.len());
                slots[offset] = u32::try_from(table.starts.len()).expect("a dense span fits u32");
                table.rows.extend(bucket);
            }
        }
        table.starts.push(table.rows.len());
        table.keys = FlatKeys::Direct {
            minimum: min,
            slots,
        };
        self.dense = Some(table);
    }

    pub(super) fn partitions(&self) -> usize {
        self.partitions.len()
    }

    fn entry_or_default(&mut self, key: JoinHashKey) -> &mut Vec<R> {
        let slot = self.slot(&key);
        self.partitions[slot].entry(key).or_default()
    }

    pub(super) fn is_empty(&self) -> bool {
        if let Some(dense) = &self.dense {
            return dense.buckets() == 0;
        }
        self.partitions.iter().all(JoinKeyMap::is_empty)
    }

    /// Distinct keys across every partition.
    pub(super) fn len(&self) -> usize {
        if let Some(dense) = &self.dense {
            return dense.buckets();
        }
        self.partitions.iter().map(JoinKeyMap::len).sum()
    }

    pub(super) fn values(&self) -> Box<dyn Iterator<Item = &[R]> + '_> {
        if let Some(dense) = &self.dense {
            Box::new((0..dense.buckets()).map(|index| dense.bucket(index)))
        } else {
            Box::new(
                self.partitions
                    .iter()
                    .flat_map(JoinKeyMap::values)
                    .map(Vec::as_slice),
            )
        }
    }

    fn keys(&self) -> impl Iterator<Item = &JoinHashKey> {
        self.partitions.iter().flat_map(JoinKeyMap::keys)
    }

    fn drain(&mut self) -> impl Iterator<Item = (JoinHashKey, Vec<R>)> + '_ {
        self.partitions.iter_mut().flat_map(JoinKeyMap::drain)
    }

    /// Reserves room for one more key in the partition it will land in.
    ///
    /// Splitting a batch's rows evenly across the partitions was wrong: keys
    /// are not evenly distributed, and a batch whose rows all hash to one
    /// partition reserved a sixty-fourth of what that partition then grew by.
    /// The excess came from the allocator without passing the tracker, so a
    /// skewed build could exhaust memory instead of spilling at its ceiling.
    fn reserve_for_key(
        &mut self,
        key: &JoinHashKey,
        entry_bytes: usize,
        transient_bytes: usize,
        memory: &MemoryTracker,
    ) -> Result<usize, ExecError> {
        let slot = self.slot(key);
        let partition = &mut self.partitions[slot];
        if partition.len() < partition.capacity() {
            return Ok(0);
        }
        reserve_hash_map_entries(
            partition,
            partition.capacity().max(64),
            entry_bytes,
            transient_bytes,
            memory,
        )
    }

    /// Drops the rows and gives back the room they had: a table that is
    /// only emptied keeps it, while what it held has been released.
    fn clear(&mut self) {
        // Emptied maps would keep their slots, which nothing is charged for
        // once the table is given back.
        for partition in &mut self.partitions {
            *partition = JoinKeyMap::default();
        }
        self.dense = None;
        self.batches = Vec::new();
        self.kept_row_bytes = std::sync::OnceLock::new();
    }
}

/// Hashes join keys for the build's partition tables.
///
/// Every build row hashed its key three to five times - partition choice,
/// existence check, reservation, insert - and every probe row twice more,
/// each through `SipHash`. These tables hold keys this query just read and
/// live for one query, so resistance to attacker-chosen keys buys nothing,
/// while the cost lands on the hottest loops of every hash join. Words fold
/// in with a multiply and the result is finished with a full avalanche, so
/// the table's index and tag bits both see every input bit.
#[derive(Default)]
pub(super) struct JoinKeyHasher(u64);

impl JoinKeyHasher {
    #[inline]
    fn fold(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(26) ^ word).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

impl std::hash::Hasher for JoinKeyHasher {
    #[inline]
    fn finish(&self) -> u64 {
        crate::batch::mix64(self.0)
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for chunk in chunks.by_ref() {
            self.fold(u64::from_le_bytes(chunk.try_into().expect("eight bytes")));
        }
        let rest = chunks.remainder();
        if !rest.is_empty() {
            let mut word = [0_u8; 8];
            word[..rest.len()].copy_from_slice(rest);
            // The length keeps "ab" and "ab\0" apart.
            self.fold(u64::from_le_bytes(word) ^ ((rest.len() as u64) << 59));
        }
    }

    #[inline]
    fn write_u8(&mut self, value: u8) {
        self.fold(u64::from(value));
    }

    #[inline]
    fn write_u16(&mut self, value: u16) {
        self.fold(u64::from(value));
    }

    #[inline]
    fn write_u32(&mut self, value: u32) {
        self.fold(u64::from(value));
    }

    #[inline]
    fn write_u64(&mut self, value: u64) {
        self.fold(value);
    }

    #[inline]
    fn write_u128(&mut self, value: u128) {
        #[allow(clippy::cast_possible_truncation)] // the two halves, on purpose
        {
            self.fold(value as u64);
            self.fold((value >> 64) as u64);
        }
    }

    #[inline]
    fn write_usize(&mut self, value: usize) {
        self.fold(value as u64);
    }

    #[inline]
    fn write_i8(&mut self, value: i8) {
        self.write_u8(value.cast_unsigned());
    }

    #[inline]
    fn write_i16(&mut self, value: i16) {
        self.write_u16(value.cast_unsigned());
    }

    #[inline]
    fn write_i32(&mut self, value: i32) {
        self.write_u32(value.cast_unsigned());
    }

    #[inline]
    fn write_i64(&mut self, value: i64) {
        self.write_u64(value.cast_unsigned());
    }

    #[inline]
    fn write_i128(&mut self, value: i128) {
        self.write_u128(value.cast_unsigned());
    }

    #[inline]
    fn write_isize(&mut self, value: isize) {
        self.write_usize(value.cast_unsigned());
    }
}

pub(super) type JoinKeyHashing = std::hash::BuildHasherDefault<JoinKeyHasher>;

/// One build partition's table: each key's bucket.
pub(super) type JoinKeyMap<V> = HashMap<JoinHashKey, V, JoinKeyHashing>;

/// Hashes the bucket addresses the probe loop looks up.
///
/// The fused probe asks "which groups does this bucket hold?" once per probe
/// row - two million times for this query - against a map keyed by the
/// bucket's address. `SipHash` earns its keep against attacker-chosen keys in
/// a persistent table; these are addresses this process just produced, living
/// for one query, so its cost is pure overhead on the hottest lookup in the
/// join.
#[derive(Default)]
pub(super) struct AddressHasher(u64);

impl std::hash::Hasher for AddressHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, _bytes: &[u8]) {
        unreachable!("bucket addresses hash through write_usize");
    }

    fn write_usize(&mut self, value: usize) {
        self.0 = crate::batch::mix64(value as u64);
    }
}

pub(super) type AddressMap<V> = HashMap<usize, V, std::hash::BuildHasherDefault<AddressHasher>>;

/// Group identity resolved ONCE from the build side. Group columns of a
/// fused join are build-side by construction, so the complete group set is
/// known before probing: workers then index groups directly instead of
/// hashing and comparing group values per probe row (the Q8 profile's
/// dominant cost, 2026-08-02).
pub(super) struct JoinGroupPlan {
    /// Group key values in index order.
    pub(super) values: Vec<Vec<Value>>,
    /// Every build row's group index, bucket after bucket in the order
    /// [`PartitionedBuild::values`] yields them.
    groups: Vec<usize>,
    /// Where each bucket's run starts in `groups`, in the same order, with
    /// the end as a last entry.
    starts: Vec<usize>,
    /// Per build bucket (keyed by its address), its position in that order.
    /// Only a build that did not finalize to a dense table needs it: a dense
    /// table's flat bucket index already is that position.
    positions: AddressMap<usize>,
}

impl JoinGroupPlan {
    /// The group index of each row of the `position`-th bucket.
    pub(super) fn ordered(&self, position: usize) -> &[usize] {
        &self.groups[self.starts[position]..self.starts[position + 1]]
    }

    /// The group index of each row of `bucket`, a bucket of the build this
    /// plan was resolved from.
    pub(super) fn bucket<R>(&self, bucket: &[R]) -> Option<&[usize]> {
        self.positions
            .get(&(bucket.as_ptr() as usize))
            .map(|position| self.ordered(*position))
    }

    /// How many buckets the plan resolved.
    pub(super) fn bucket_count(&self) -> usize {
        self.starts.len().saturating_sub(1)
    }
}

/// Group positions already resolved, by the raw text of a single text group
/// column.
///
/// The build side repeats a handful of group values across every row - eight
/// regions over a hundred thousand customers - and resolving each row through
/// its collation key hashed the text, looked its weights up, then hashed the
/// weights, all to find a group already found. Equal raw text is equal text,
/// so it is the same group under any collation: a row whose bytes were seen
/// reuses that answer, and only a new spelling takes the full path. A coded
/// column answers by its dictionary code, without touching the text at all.
#[derive(Default)]
struct RawGroupCache {
    text: ByteKeyMap<Vec<u8>, usize>,
    /// Per kept batch, the position of each dictionary code once resolved.
    codes: Vec<Vec<Option<usize>>>,
    null: Option<usize>,
}

/// What a build row's single text group cell is, without materializing it.
enum RawCell<'a> {
    Null,
    Code(u32, &'a [u8]),
    Text,
}

/// Appends a value's collation sort key, without the hex detour.
///
/// `normalized_collation_text` renders the key as hexadecimal so it can live
/// in a `Value::Utf8`. Nothing reads it - it is compared and hashed - so the
/// text form doubles the bytes and allocates a `String` per cell for no
/// purpose beyond fitting the row-shaped key. Writing the raw bytes into a
/// caller's buffer avoids both.
pub(crate) fn append_collation_key(text: &str, collation: Collation, out: &mut Vec<u8>) {
    match collation {
        Collation::Latin1SwedishCi | Collation::Latin1Bin => out.extend_from_slice(
            &crate::collation::latin1_sort_key(text, collation == Collation::Latin1Bin),
        ),
        Collation::Tis620ThaiCi | Collation::Tis620Bin => out.extend_from_slice(
            &crate::collation::tis620_sort_key(text, collation == Collation::Tis620Bin),
        ),
        Collation::Latin2GeneralCi | Collation::Latin2Bin => out.extend_from_slice(
            &crate::collation::latin2_sort_key(text, collation == Collation::Latin2Bin),
        ),
        Collation::Koi8RGeneralCi | Collation::Koi8RBin => out.extend_from_slice(
            &crate::collation::koi8r_sort_key(text, collation == Collation::Koi8RBin),
        ),
        Collation::Utf8mb4Bin => {
            out.extend_from_slice(&crate::collation::bin_sort_key(text));
        }
        Collation::Json => out.extend_from_slice(
            &crate::json_order::json_sort_key(text)
                .unwrap_or_else(|| crate::collation::bin_sort_key(text)),
        ),
        Collation::Utf8mb4GeneralCi => {
            out.extend_from_slice(&crate::collation::general_ci_sort_key(text));
        }
        Collation::Utf8mb4UnicodeCi => {
            out.extend_from_slice(&crate::collation::unicode_ci_sort_key(text));
        }
        Collation::Utf8mb40900AiCi => {
            crate::collation::ai_ci_ascii::append_key(text, out, &collator_ai_ci_key);
        }
        Collation::Utf8mb40900AsCs => MYSQL_AS_CS_COLLATOR.with(|collator| {
            collator
                .write_sort_key_to(text, out)
                .expect("Vec-backed collation keys cannot fail");
        }),
    }
}

/// The `utf8mb4_0900_ai_ci` key as the collator itself writes it, whatever
/// the text.
pub(crate) fn collator_ai_ci_key(text: &str, out: &mut Vec<u8>) {
    MYSQL_DEFAULT_COLLATOR.with(|collator| {
        collator
            .write_sort_key_to(text, out)
            .expect("Vec-backed collation keys cannot fail");
    });
}

/// FNV-1a over bytes, for the two byte-keyed maps plan resolution builds.
///
/// Both hold data this query just produced and neither outlives it, so
/// `SipHash`'s resistance to attacker-chosen keys buys nothing - while its
/// cost lands once per build row, on the group key and again on the collation
/// cache lookup. Together they were 3.7% of the profile in `SipHash` alone,
/// before the `memcmp` each collision costs.
#[derive(Default)]
struct ByteKeyHasher(u64);

impl std::hash::Hasher for ByteKeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        // Zero is the offset basis rather than a state, so a fresh hasher and
        // one that has consumed nothing agree.
        let mut hash = if self.0 == 0 {
            0xcbf2_9ce4_8422_2325
        } else {
            self.0
        };
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        self.0 = hash;
    }
}

type ByteKeyMap<K, V> = HashMap<K, V, std::hash::BuildHasherDefault<ByteKeyHasher>>;

/// Collation keys already computed for this plan, by their text.
///
/// A group column is usually low-cardinality - eight regions, a dozen order
/// statuses - while the build side it is read from is hundreds of thousands
/// of rows, so the same handful of strings get collated over and over.
/// Generating those sort keys was 26% of the fused join-aggregate profile,
/// almost all of it recomputing an answer already held.
///
/// Capped: a group column with a distinct value per row - a customer name, an
/// e-mail - would otherwise hold every string in the build side twice, and
/// caching cannot help there anyway. Past the cap this degrades to computing
/// each key as it did before.
#[derive(Default)]
struct CollationKeyCache {
    keys: ByteKeyMap<String, Vec<u8>>,
}

/// Entries the collation cache will hold before it stops growing.
const COLLATION_KEY_CACHE_LIMIT: usize = 1 << 16;

impl CollationKeyCache {
    fn append(&mut self, text: &str, collation: Collation, out: &mut Vec<u8>) {
        if let Some(key) = self.keys.get(text) {
            out.extend_from_slice(key);
            return;
        }
        let mut key = Vec::new();
        append_collation_key(text, collation, &mut key);
        out.extend_from_slice(&key);
        if self.keys.len() < COLLATION_KEY_CACHE_LIMIT {
            self.keys.insert(text.to_owned(), key);
        }
    }
}

/// Encodes one group value into `out`, injectively.
///
/// Injective is the whole requirement: two group values must produce the same
/// bytes exactly when they belong in the same group. A tag separates the
/// variants, and anything variable-length carries its length AFTER its bytes -
/// nothing decodes this, so a suffix distinguishes `("ab", "c")` from
/// `("a", "bc")` as well as a prefix would, without a second pass to measure
/// first.
fn encode_group_value(
    value: &Value,
    collation: Collation,
    keys: &mut CollationKeyCache,
    out: &mut Vec<u8>,
) {
    match value {
        Value::Null => out.push(0),
        Value::Boolean(flag) => {
            out.push(1);
            out.push(u8::from(*flag));
        }
        Value::Int64(number) => {
            out.push(2);
            out.extend_from_slice(&number.to_le_bytes());
        }
        Value::UInt64(number) => {
            out.push(3);
            out.extend_from_slice(&number.to_le_bytes());
        }
        Value::Float64(number) => {
            out.push(4);
            out.extend_from_slice(&number.key_bits().to_le_bytes());
        }
        // An ENUM groups and joins by its label, under the SAME tag as a
        // plain string: MySQL compares an ENUM to a text column by string,
        // and a distinct tag would keep equal labels from ever colliding.
        Value::Utf8(text) | Value::Enum { label: text, .. } => {
            out.push(5);
            let start = out.len();
            keys.append(text, collation, out);
            let length = u32::try_from(out.len() - start).unwrap_or(u32::MAX);
            out.extend_from_slice(&length.to_le_bytes());
        }
        Value::DecimalAverage(average) => {
            let text = &average.label;
            {
                out.push(5);
                let start = out.len();
                keys.append(text, collation, out);
                let length = u32::try_from(out.len() - start).unwrap_or(u32::MAX);
                out.extend_from_slice(&length.to_le_bytes());
            }
        }
        Value::Binary(bytes) => {
            out.push(6);
            out.extend_from_slice(bytes);
            let length = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
            out.extend_from_slice(&length.to_le_bytes());
        }
    }
}

#[allow(clippy::too_many_lines)]
pub(super) fn resolve_join_group_plan(
    build: &PartitionedBuild,
    right_group_columns: &[usize],
    collation: Collation,
) -> Result<JoinGroupPlan, ExecError> {
    let mut values = Vec::new();
    let mut index = ByteKeyMap::<Vec<u8>, usize>::default();
    let dense = build.is_dense();
    let mut positions = if dense {
        AddressMap::default()
    } else {
        AddressMap::with_capacity_and_hasher(build.len(), std::hash::BuildHasherDefault::default())
    };
    let mut groups = Vec::with_capacity(build.len());
    let mut starts = Vec::with_capacity(build.len().saturating_add(1));
    // One scratch buffer for the whole plan. The key used to be a
    // `Vec<Value>`: a heap vector per row, each cell a 32-byte tagged enum,
    // and every text cell an owned hexadecimal `String`. For a build side of
    // a hundred thousand rows that is a hundred thousand allocations to ask
    // a question - which group is this? - whose answer is almost always one
    // we already have. Packed bytes in a reused buffer allocate only when the
    // group is genuinely new.
    let mut key = Vec::<u8>::with_capacity(64);
    let mut keys = CollationKeyCache::default();
    let mut raw = RawGroupCache::default();
    let single_text = match right_group_columns {
        [column] => Some(*column),
        _ => None,
    };
    // The full path: the group's encoded key, found or added.
    let mut resolve = |row: BuildRow,
                       values: &mut Vec<Vec<Value>>,
                       key: &mut Vec<u8>|
     -> Result<usize, ExecError> {
        key.clear();
        let group_value = |column: usize| {
            build
                .value(row, column)
                .ok_or(ExecError::InvalidPhysicalPlan(
                    "join aggregate group is outside the build-side layout",
                ))
        };
        for column in right_group_columns {
            encode_group_value(group_value(*column)?, collation, &mut keys, key);
        }
        // Borrowed lookup: `Vec<u8>` keys probe by slice, so the hit path
        // - the common one - neither allocates nor copies.
        Ok(if let Some(position) = index.get(key.as_slice()) {
            *position
        } else {
            let group_values = right_group_columns
                .iter()
                .map(|column| group_value(*column).cloned())
                .collect::<Result<Vec<_>, _>>()?;
            values.push(group_values);
            index.insert(key.clone(), values.len() - 1);
            values.len() - 1
        })
    };
    for (position, bucket) in build.values().enumerate() {
        starts.push(groups.len());
        if !dense {
            positions.insert(bucket.as_ptr() as usize, position);
        }
        for row in bucket {
            let text = single_text.and_then(|column| {
                let vector = build.batches.get(row.batch as usize)?.column(column)?;
                if vector.data_type() != DataType::Utf8 {
                    return None;
                }
                match vector.typed()? {
                    (crate::batch::TypedValues::Utf8(text), validity) => Some((text, validity)),
                    _ => None,
                }
            });
            let Some((text, validity)) = text else {
                groups.push(resolve(*row, &mut values, &mut key)?);
                continue;
            };
            let cell = row.row as usize;
            let raw_cell = if !validity.is_valid(cell) {
                RawCell::Null
            } else if let Some((codes, dictionary)) = text.dictionary() {
                let code = codes[cell];
                RawCell::Code(code, dictionary[code as usize].as_bytes())
            } else {
                RawCell::Text
            };
            let known = match &raw_cell {
                RawCell::Null => raw.null,
                RawCell::Code(code, _) => raw
                    .codes
                    .get(row.batch as usize)
                    .and_then(|codes| codes.get(*code as usize).copied().flatten()),
                RawCell::Text => {
                    text.views()[cell].with_bytes(text.heap(), |bytes| raw.text.get(bytes).copied())
                }
            };
            if let Some(position) = known {
                groups.push(position);
                continue;
            }
            // A code new to this batch may still be text an earlier batch
            // resolved.
            let seen = match &raw_cell {
                RawCell::Code(_, bytes) => raw.text.get(*bytes).copied(),
                RawCell::Null | RawCell::Text => None,
            };
            let position = match seen {
                Some(position) => position,
                None => resolve(*row, &mut values, &mut key)?,
            };
            match raw_cell {
                RawCell::Null => raw.null = Some(position),
                RawCell::Code(code, bytes) => {
                    let batch = row.batch as usize;
                    if raw.codes.len() <= batch {
                        raw.codes.resize_with(batch + 1, Vec::new);
                    }
                    let codes = &mut raw.codes[batch];
                    if codes.len() <= code as usize {
                        codes.resize(code as usize + 1, None);
                    }
                    codes[code as usize] = Some(position);
                    if seen.is_none() && raw.text.len() < COLLATION_KEY_CACHE_LIMIT {
                        raw.text.insert(bytes.to_vec(), position);
                    }
                }
                RawCell::Text => {
                    if raw.text.len() < COLLATION_KEY_CACHE_LIMIT {
                        text.views()[cell].with_bytes(text.heap(), |bytes| {
                            raw.text.entry(bytes.to_vec()).or_insert(position);
                        });
                    }
                }
            }
            groups.push(position);
        }
    }
    starts.push(groups.len());
    Ok(JoinGroupPlan {
        values,
        groups,
        starts,
        positions,
    })
}

/// Bytes of fixed-size binned keys a build charges at once.
const BINNED_RESERVE_STEP: usize = 16 << 10;

/// Widest key span the dense join table will materialize (~4M slots).
pub(super) const MAX_DENSE_SPAN: i128 = 1 << 22;

pub(super) struct HashJoinState {
    pub(super) build: PartitionedBuild,
    /// Engaged when the build side overflowed: partitioned files replace
    /// the resident map and probing runs partition by partition.
    grace: Option<GraceJoin>,
    /// Min/max of non-null build keys, for probe-side scan restriction.
    pub(super) key_bounds: Option<(Value, Value)>,
    batch: Option<RecordBatch>,
    batch_reserved: Held,
    /// [`probe_row_bytes`] of `batch`, taken once as it loads.
    batch_row_bytes: usize,
    row: usize,
    match_index: usize,
    left_values: Option<Vec<Value>>,
    left_key: Option<JoinHashKey>,
    left_reserved: usize,
    /// Probe batches read ahead of the build, each with what it is charged;
    /// served before the probe input is pulled again.
    prefetched: VecDeque<(RecordBatch, Held)>,
    /// Output batches probed ahead on the pool, in probe order, each with
    /// the bytes it holds against the ceiling; served before anything else.
    ready: VecDeque<(RecordBatch, usize)>,
    /// Probe batches read so far, so a join stopped early by a LIMIT does
    /// not first probe a pool-wide round of batches it never needed.
    probe_batches: usize,
    /// Whether the probe side was read to its end. It is not asked again.
    input_done: bool,
    /// What the probe side failed with while a round was read ahead. It is
    /// the statement's error once the batches before it are probed, and none
    /// if the statement ends before that.
    input_failed: Option<ExecError>,
    /// Halvings of a round on the pool: one for each that made more output
    /// than there was room for.
    narrowed: u32,
    /// Bytes the build-side key filter's set holds, released once the
    /// probe is exhausted.
    filter_reserved: usize,
    /// Bytes the resident build holds. Charged while the build is read,
    /// and under a LIMIT it is the largest thing this operator holds: a
    /// probe that stops early leaves the whole map charged against a
    /// ceiling the operators above it still have to fit inside.
    build_reserved: usize,
}

/// What a probe batch is charged for as long as it is held. The statement's
/// own limit may give the bytes up to a step that needs the room, for the
/// batch would not be there if it were read one at a time; the server's
/// budget never does.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Held {
    bytes: usize,
    aside: bool,
}

impl Held {
    /// Bytes reserved like any other.
    const fn reserved(bytes: usize) -> Self {
        Self {
            bytes,
            aside: false,
        }
    }

    /// Counts a batch that is there and that nothing had room for.
    fn beside(batch: &RecordBatch, memory: &MemoryTracker) -> Self {
        let bytes = batch.estimated_bytes();
        memory.count_aside(bytes);
        Self { bytes, aside: true }
    }

    /// Gives the room up: whether there was any.
    fn set_aside(&mut self, memory: &MemoryTracker) -> bool {
        if self.aside || self.bytes == 0 {
            return false;
        }
        memory.set_aside(self.bytes);
        self.aside = true;
        true
    }

    /// Takes the room again, if there is any: whether the bytes are under
    /// the statement's limit.
    fn take_back(&mut self, memory: &MemoryTracker) -> bool {
        self.aside = self.aside && !memory.take_back(self.bytes);
        !self.aside
    }

    fn release(self, memory: &MemoryTracker) {
        if self.aside {
            memory.release_aside(self.bytes);
        } else {
            memory.release(self.bytes);
        }
    }
}

impl HashJoinState {
    /// The next probe batch: one read ahead first, whose charge is given
    /// back before the probe makes its own.
    fn next_input(
        &mut self,
        left: &mut PullOperator,
        memory: &MemoryTracker,
    ) -> Result<Option<RecordBatch>, ExecError> {
        if let Some((batch, held)) = self.prefetched.pop_front() {
            held.release(memory);
            return Ok(Some(batch));
        }
        if let Some(error) = self.input_failed.take() {
            return Err(error);
        }
        if self.input_done {
            return Ok(None);
        }
        let next = left.next_batch(memory)?;
        self.input_done = next.is_none();
        Ok(next)
    }

    /// Sets the batches read ahead aside, so that the serial probe has the
    /// room it would have without them: whether there was anything. A round
    /// reads no more than a part of what is left.
    fn set_ahead_aside(&mut self, memory: &MemoryTracker) -> bool {
        self.prefetched
            .iter_mut()
            .fold(false, |any, (_, held)| held.set_aside(memory) || any)
    }

    /// A finished resident build holding `held` bytes, about to be probed.
    fn resident(build: PartitionedBuild, key_bounds: (Value, Value), held: usize) -> Self {
        Self {
            build,
            grace: None,
            key_bounds: Some(key_bounds),
            batch: None,
            batch_reserved: Held::default(),
            batch_row_bytes: 0,
            row: 0,
            match_index: 0,
            left_values: None,
            left_key: None,
            left_reserved: 0,
            prefetched: VecDeque::new(),
            ready: VecDeque::new(),
            probe_batches: 0,
            input_done: false,
            input_failed: None,
            narrowed: 0,
            filter_reserved: 0,
            build_reserved: held,
        }
    }

    /// Whether the build side outgrew the ceiling and moved to grace
    /// partitions. `build` is drained when that happens, so anything reading
    /// it directly has to ask first.
    pub(super) const fn spilled(&self) -> bool {
        self.grace.is_some()
    }

    /// Takes over the probe batches read ahead of the build and the bytes
    /// the build-side key filter holds.
    pub(super) fn adopt_prefetch(&mut self, prefetch: ProbePrefetch) {
        self.prefetched = prefetch.batches;
        // Beside what a filter made from the build's own keys holds.
        self.filter_reserved = self.filter_reserved.saturating_add(prefetch.keys_reserved);
    }

    /// A complete primary-key membership set for a composite resident build.
    /// The final join still checks every component. This set only rejects
    /// rows that cannot possibly match, before an intermediate join copies them.
    pub(super) fn primary_membership(
        &mut self,
        memory: &MemoryTracker,
    ) -> Option<Arc<HashSet<JoinHashKey>>> {
        if self.spilled() || self.build.is_dense() {
            return None;
        }
        // Include hash capacity, the packed filter and its temporary integer
        // vector. Refuse the optimization as a whole when it cannot fit.
        let bytes = self.build.len().checked_mul(256)?.checked_add(2 << 20)?;
        if bytes > (64 << 20) || bytes > memory.remaining() / 4 {
            return None;
        }
        memory.reserve(bytes).ok()?;
        let mut keys = HashSet::with_capacity(self.build.len());
        for key in self.build.keys() {
            let JoinHashKey::Composite(parts) = key else {
                memory.release(bytes);
                return None;
            };
            let Some(key @ (JoinHashKey::NegativeInteger(_) | JoinHashKey::NonNegativeInteger(_))) =
                parts.first()
            else {
                memory.release(bytes);
                return None;
            };
            keys.insert(key.clone());
        }
        self.filter_reserved = self.filter_reserved.saturating_add(bytes);
        Some(Arc::new(keys))
    }

    /// The resident build's single integer keys as a test the probe scan
    /// applies to its key column before decoding the others, so probe rows
    /// whose key no build row carries never leave storage. `None` when the
    /// build spilled, holds a non-integer key, is too large to copy for
    /// this, or fills nearly all of its span: the scan already prunes by
    /// the span, and such a set would drop little more.
    ///
    /// Exact, never approximate: a key the test accepts is one the build
    /// holds, so the join still decides every match and the test only
    /// removes rows it would have rejected.
    pub(super) fn probe_membership(&mut self, memory: &MemoryTracker) -> Option<IntegerKeySet> {
        if self.spilled() {
            return None;
        }
        let set = if let Some((minimum, slots)) = self.build.dense_layout() {
            let set = IntegerKeySet::from_direct(minimum, slots);
            if set.fills_span() {
                return None;
            }
            set
        } else if self.build.len() > PROBE_MEMBERSHIP_KEYS {
            return None;
        } else {
            // The keys are gathered once to size the set; that list is
            // charged while it lives.
            let gathered = self.build.len().saturating_mul(size_of::<i128>());
            memory.reserve(gathered).ok()?;
            let values = if let Some(table) = self.build.sparse_layout() {
                Some(table.keys().collect::<Vec<i128>>())
            } else {
                self.build
                    .keys()
                    .map(integer_key)
                    .collect::<Option<Vec<i128>>>()
            };
            let set = values.and_then(IntegerKeySet::from_values);
            memory.release(gathered);
            let set = set?;
            if set.fills_span()
                || matches!(&set, IntegerKeySet::Sparse(values) if values.len() > PROBE_MEMBERSHIP_SPARSE_KEYS)
            {
                return None;
            }
            set
        };
        let bytes = set.heap_bytes();
        if bytes > memory.remaining() / 4 {
            return None;
        }
        memory.reserve(bytes).ok()?;
        self.filter_reserved = self.filter_reserved.saturating_add(bytes);
        Some(set)
    }

    /// The resident build's text keys (a composite key's first part) as
    /// collation weight bytes, when it holds at most `limit` of them: the
    /// only values a probe row's key can match.
    pub(super) fn text_key_weights(&self, limit: usize) -> Option<Vec<&[u8]>> {
        if self.spilled() || self.build.is_dense() || self.build.len() > limit {
            return None;
        }
        self.build
            .keys()
            .map(|key| match key {
                JoinHashKey::CollatedText(weights) => Some(weights.as_slice()),
                JoinHashKey::Composite(parts) => match parts.first() {
                    Some(JoinHashKey::CollatedText(weights)) => Some(weights.as_slice()),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    fn clear_left(&mut self, memory: &MemoryTracker) {
        self.left_values = None;
        self.left_key = None;
        self.match_index = 0;
        memory.release(self.left_reserved);
        self.left_reserved = 0;
    }

    /// Hands back everything this state still holds against the query's
    /// ceiling.
    ///
    /// Every other release site is on a path the probe reaches by running
    /// out of rows, and a parent that stops early - a `LIMIT` that has its
    /// rows, a query that failed beside this one - never takes it. This is
    /// what squares the account in that case. The state holds no tracker of
    /// its own to do it from `Drop`, so the plan calls it on the way down.
    ///
    /// What that is worth today is accounting, not headroom. The plan's
    /// walk runs from `Execution::drop` and nowhere else, so by the time
    /// this fires no operator above is still running to spend what it
    /// returns, and `MemoryTracker::drop` repays the shared budget whether
    /// or not this ran. The headroom only appears once an operator releases
    /// when it FINISHES rather than when the query is dropped; until then,
    /// read this as keeping the numbers honest - which is worth having,
    /// since it is what makes a leak visible at all.
    /// Frees what the join needed only while it was running, once it has
    /// served its last row.
    ///
    /// The build table is dead the moment the probe is exhausted - a left or
    /// anti join emits its unmatched build rows before that point, so nothing
    /// reads it afterwards - but it was kept, and kept charged, until the
    /// whole execution was dropped. An aggregate or a sort above the join
    /// runs after it finishes and had to fit under a ceiling holding a hash
    /// table nobody could read.
    ///
    /// Releasing the reservation alone would only correct the bookkeeping;
    /// the table is cleared too, so the memory genuinely comes back.
    pub(super) fn finish(&mut self, memory: &MemoryTracker) {
        self.release_all(memory);
        self.build.clear();
    }

    pub(super) fn release_all(&mut self, memory: &MemoryTracker) {
        self.clear_batch(memory);
        memory.release(self.filter_reserved);
        self.filter_reserved = 0;
        memory.release(self.build_reserved);
        self.build_reserved = 0;
        if let Some(grace) = &mut self.grace {
            grace.release(memory);
        }
        for (_, held) in self.prefetched.drain(..) {
            held.release(memory);
        }
        for (_, bytes) in self.ready.drain(..) {
            memory.release(bytes);
        }
    }

    fn clear_batch(&mut self, memory: &MemoryTracker) {
        self.clear_left(memory);
        self.batch = None;
        self.row = 0;
        self.match_index = 0;
        std::mem::take(&mut self.batch_reserved).release(memory);
    }
}

/// Reserves for and inserts one build row's reference into the resident
/// map; the row's batch is kept, and charged, once for all of its rows.
/// `expected` rows are known to come to the partition, for which it makes
/// room at first.
/// Every reservation happens here so a failure can be matched on by the
/// caller, which decides whether the map has anything to spill.
fn insert_resident_row(
    build: &mut PartitionedBuild,
    (slot, expected): (usize, usize),
    key: JoinHashKey,
    row: BuildRow,
    batch_bytes: usize,
    memory: &MemoryTracker,
) -> Result<(), ExecError> {
    // One hash, for the entry: the partition came with the key from its bin,
    // where the existence check, the reservation and the insert each hashed
    // the key again.
    let partition = &mut build.partitions[slot];
    if partition.len() >= partition.capacity() {
        reserve_hash_map_entries(
            partition,
            partition.capacity().max(expected.clamp(1, 64)),
            size_of::<JoinHashKey>()
                .saturating_add(size_of::<Vec<BuildRow>>())
                .saturating_add(INITIAL_BUCKET_BYTES)
                .saturating_add(HASH_ENTRY_OVERHEAD),
            batch_bytes,
            memory,
        )?;
    }
    let bucket = match partition.entry(key) {
        std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
        std::collections::hash_map::Entry::Vacant(entry) => {
            let key_bytes = entry.key().heap_bytes();
            if key_bytes > 0 {
                memory.reserve(key_bytes)?;
            }
            // Charged with the entry above: most keys name one row, and a
            // charge per new key was the build's largest cost after hashing.
            entry.insert(Vec::with_capacity(INITIAL_BUCKET_ROWS))
        }
    };
    // A bucket that outgrows its first slots grows from a few rather than
    // from a batch's worth.
    reserve_vec_elements(bucket, 1, 0, memory)?;
    bucket.push(row);
    Ok(())
}

/// Rows a new build bucket has room for before it first grows.
const INITIAL_BUCKET_ROWS: usize = 4;

/// What a new bucket's first slots hold, charged with its map entry.
const INITIAL_BUCKET_BYTES: usize = INITIAL_BUCKET_ROWS * size_of::<BuildRow>();

/// `batch` as a batch of only its selected rows, when its selection leaves
/// most of its rows out. A build keeps the batches its rows are in, so a
/// batch a filter thinned would otherwise hold the rows the filter dropped.
pub(super) fn compacted(batch: RecordBatch) -> Result<RecordBatch, ExecError> {
    if batch.visible_row_count().saturating_mul(2) >= batch.row_count() {
        return Ok(batch);
    }
    let picks = batch
        .selection()
        .selected_rows()
        .map(|row| probe_row_index(row).map(|row| (0, row)))
        .collect::<Result<Vec<_>, _>>()?;
    let columns = batch
        .columns()
        .iter()
        .map(|column| super::gather::gather(&[column], &picks, column.data_type()))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(RecordBatch::new(picks.len(), columns)?)
}

/// Moves a resident build to grace partitions: each row it references is
/// copied out of its kept batch into its key's partition file, and the
/// batches go with the map.
fn spill_resident(
    build: &mut PartitionedBuild,
    partitions: &mut GraceJoin,
    memory: &MemoryTracker,
) -> Result<(), ExecError> {
    let batches = std::mem::take(&mut build.batches);
    for (key, bucket) in build.drain() {
        let target = grace_partition(&key, 0);
        for row in bucket {
            let values = batch_row(&batches[row.batch as usize], row.row as usize)?;
            partitions.build_files[target].append(&key, &values, memory)?;
        }
    }
    // Drained maps keep their slots, which the caller gives the charge back
    // for.
    build.clear();
    Ok(())
}

/// What the direct dense build left: the finished state, or the batches it
/// read for the general build to take over from.
enum DenseBuild {
    Built(Box<HashJoinState>),
    Declined(Vec<RecordBatch>),
}

/// Builds a dense table straight from an integer key column.
///
/// A unique integer key over a dense range - an auto-increment primary key -
/// is the commonest build side, and the general build spent most of its
/// time on machinery such a key does not need: a hash table per partition,
/// an allocation per key for its bucket, the drain into the dense table at
/// the end. Here keys are read from the packed column into one flat list
/// with their rows, the span is watched as they arrive, and the table is
/// laid out once by counting: rows of one key stay in the order they were
/// read, as the general build keeps them.
///
/// Keys spread past [`MAX_DENSE_SPAN`] - ids with long gaps, ids minted
/// from a clock - take the same flat list into a hash table of integers
/// instead, with the same rows-by-bucket layout behind it.
///
/// Optimistic: anything this path does not handle - a key that is not a
/// plain integer column, a ceiling that refuses a reservation - declines, handing every batch it read to the
/// general build, which starts over from them and spills where it must.
#[allow(clippy::too_many_lines)]
fn build_dense_directly(
    right: &mut PullOperator,
    right_key: &CompiledExpr,
    key_mode: JoinKeyMode,
    extra_keys: &[(CompiledExpr, CompiledExpr, JoinKeyMode)],
    probe_floor: usize,
    memory: &MemoryTracker,
) -> Result<DenseBuild, ExecError> {
    let mut batches = Vec::new();
    let (KeyForm::Integer, false, true, Some(column)) = (
        key_mode.form,
        key_mode.null_safe,
        extra_keys.is_empty(),
        right_key.column_index(),
    ) else {
        return Ok(DenseBuild::Declined(batches));
    };
    // Bytes held against the ceiling: the kept batches, and the flat key
    // list while it lives.
    let mut batch_bytes = 0_usize;
    let mut flat_bytes = 0_usize;
    let declined = |batches: Vec<RecordBatch>, held: usize| -> Result<DenseBuild, ExecError> {
        memory.release(held);
        Ok(DenseBuild::Declined(batches))
    };
    let mut keys = Vec::<i128>::new();
    let mut rows = Vec::<BuildRow>::new();
    let mut signed: Option<bool> = None;
    let (mut minimum, mut maximum) = (i128::MAX, i128::MIN);
    loop {
        match memory.ensure_transient(right.scan_transient_floor()) {
            Ok(()) => {}
            Err(ExecError::MemoryLimitExceeded { .. }) => {
                return declined(batches, batch_bytes + flat_bytes);
            }
            Err(error) => return Err(error),
        }
        let Some(batch) = right.next_batch(memory)? else {
            break;
        };
        let batch = compacted(batch)?;
        let Some(index) = u32::try_from(batches.len()).ok() else {
            batches.push(batch);
            return declined(batches, batch_bytes + flat_bytes);
        };
        let typed = batch.column(column).and_then(ColumnVector::typed);
        let (values, validity, batch_signed) = match typed {
            Some((crate::batch::TypedValues::Int64(values), validity)) => {
                (Keys::Signed(values), validity, true)
            }
            Some((crate::batch::TypedValues::UInt64(values), validity)) => {
                (Keys::Unsigned(values), validity, false)
            }
            _ => {
                batches.push(batch);
                return declined(batches, batch_bytes + flat_bytes);
            }
        };
        if *signed.get_or_insert(batch_signed) != batch_signed {
            batches.push(batch);
            return declined(batches, batch_bytes + flat_bytes);
        }
        let held = batch.estimated_bytes();
        let listed = batch
            .visible_row_count()
            .saturating_mul(size_of::<i128>() + size_of::<BuildRow>());
        match memory.reserve(held.saturating_add(listed)) {
            Ok(()) => {
                batch_bytes = batch_bytes.saturating_add(held);
                flat_bytes = flat_bytes.saturating_add(listed);
            }
            Err(ExecError::MemoryLimitExceeded { .. }) => {
                batches.push(batch);
                return declined(batches, batch_bytes + flat_bytes);
            }
            Err(error) => return Err(error),
        }
        for row in batch.selection().selected_rows() {
            if !validity.is_valid(row) {
                continue;
            }
            let key = values.get(row);
            minimum = minimum.min(key);
            maximum = maximum.max(key);
            keys.push(key);
            rows.push(BuildRow {
                batch: index,
                row: u32::try_from(row).map_err(|_| {
                    ExecError::InvalidBatch("a build batch holds more rows than a join addresses")
                })?,
            });
        }
        batches.push(batch);
        // Past the share of the ceiling a resident build keeps before it
        // spills: the general build knows what to do with that.
        if batch_bytes.saturating_add(flat_bytes) > memory.limit() / 2 {
            return declined(batches, batch_bytes + flat_bytes);
        }
    }
    if keys.is_empty() {
        return declined(batches, batch_bytes + flat_bytes);
    }
    let bound = |value: i128| {
        if signed == Some(true) {
            Value::Int64(i64::try_from(value).expect("read from an i64 column"))
        } else {
            Value::UInt64(u64::try_from(value).expect("read from a u64 column"))
        }
    };
    if maximum - minimum >= MAX_DENSE_SPAN {
        // Keys too widely spread to address by offset are hashed into one
        // flat table instead, laid out a region per worker. What the
        // layout holds while it is built - the keys and rows gathered by
        // region, each row's entry - is charged with what it leaves.
        let working = keys
            .len()
            .saturating_mul(size_of::<u64>() + 2 * size_of::<BuildRow>() + 2 * size_of::<usize>());
        let table_bytes = SparseKeyTable::bytes_for(keys.len()).saturating_add(
            keys.len()
                .saturating_mul(size_of::<usize>() + size_of::<BuildRow>()),
        );
        match memory.reserve(table_bytes.saturating_add(working)) {
            Ok(()) => {}
            Err(ExecError::MemoryLimitExceeded { .. }) => {
                return declined(batches, batch_bytes + flat_bytes);
            }
            Err(error) => return Err(error),
        }
        let layout = SparseKeyTable::lay_out(&keys, &rows, signed == Some(true));
        drop(keys);
        drop(rows);
        memory.release(flat_bytes.saturating_add(working));
        let Some(layout) = layout else {
            return declined(batches, batch_bytes.saturating_add(table_bytes));
        };
        // The table was charged at its largest; it holds what it holds.
        let laid_out = layout
            .table
            .bytes()
            .saturating_add(layout.starts.len().saturating_mul(size_of::<usize>()))
            .saturating_add(layout.rows.len().saturating_mul(size_of::<BuildRow>()))
            .min(table_bytes);
        memory.release(table_bytes - laid_out);
        let held = batch_bytes.saturating_add(laid_out);
        match memory.ensure_transient(probe_floor.max(held)) {
            Ok(()) => {}
            Err(ExecError::MemoryLimitExceeded { .. }) => return declined(batches, held),
            Err(error) => return Err(error),
        }
        let mut build = PartitionedBuild::with_partitions(BUILD_PARTITIONS);
        build.batches = batches;
        build.dense = Some(DenseTable {
            keys: FlatKeys::Sparse(layout.table),
            starts: layout.starts,
            rows: layout.rows,
        });
        return Ok(DenseBuild::Built(Box::new(HashJoinState::resident(
            build,
            (bound(minimum), bound(maximum)),
            held,
        ))));
    }
    let span = usize::try_from(maximum - minimum).expect("bounded span") + 1;
    let mut slots = vec![0_u32; span];
    for key in &keys {
        let slot = &mut slots[usize::try_from(key - minimum).expect("within span")];
        *slot = slot.checked_add(1).ok_or(ExecError::InvalidBatch(
            "a join build key names more rows than a dense table addresses",
        ))?;
    }
    // Counts become bucket numbers, in key order, and each bucket's start.
    let mut starts = Vec::new();
    let mut next = 0_usize;
    for slot in &mut slots {
        if *slot != 0 {
            starts.push(next);
            next += *slot as usize;
            *slot = u32::try_from(starts.len()).expect("a dense span fits u32");
        }
    }
    starts.push(next);
    let table_bytes = span
        .saturating_mul(size_of::<u32>())
        .saturating_add(starts.len().saturating_mul(size_of::<usize>() * 2))
        .saturating_add(rows.len().saturating_mul(size_of::<BuildRow>()));
    match memory.reserve(table_bytes) {
        Ok(()) => {}
        Err(ExecError::MemoryLimitExceeded { .. }) => {
            return declined(batches, batch_bytes + flat_bytes);
        }
        Err(error) => return Err(error),
    }
    let mut cursors = starts.clone();
    let mut placed = vec![BuildRow { batch: 0, row: 0 }; rows.len()];
    for (key, row) in keys.iter().zip(&rows) {
        let bucket = slots[usize::try_from(key - minimum).expect("within span")] as usize - 1;
        placed[cursors[bucket]] = *row;
        cursors[bucket] += 1;
    }
    drop(cursors);
    drop(keys);
    drop(rows);
    memory.release(flat_bytes);
    let held = batch_bytes.saturating_add(table_bytes);
    // A build that fitted can still leave the probe no room to run, and a
    // resident probe refused by the ceilings fails rather than spills. The
    // general build keeps a resident side to half the query ceiling; this
    // one asks the same of both ceilings - room for as much again as it
    // holds, and for the probe's next batch - and otherwise hands over to
    // the general build, which spills under that pressure.
    match memory.ensure_transient(probe_floor.max(held)) {
        Ok(()) => {}
        Err(ExecError::MemoryLimitExceeded { .. }) => return declined(batches, held),
        Err(error) => return Err(error),
    }
    let mut build = PartitionedBuild::with_partitions(BUILD_PARTITIONS);
    build.batches = batches;
    build.dense = Some(DenseTable {
        keys: FlatKeys::Direct { minimum, slots },
        starts,
        rows: placed,
    });
    Ok(DenseBuild::Built(Box::new(HashJoinState::resident(
        build,
        (bound(minimum), bound(maximum)),
        held,
    ))))
}

/// A packed integer key column.
enum Keys<'a> {
    Signed(&'a [i64]),
    Unsigned(&'a [u64]),
}

impl Keys<'_> {
    fn get(&self, row: usize) -> i128 {
        match self {
            Self::Signed(values) => i128::from(values[row]),
            Self::Unsigned(values) => i128::from(values[row]),
        }
    }
}

#[allow(clippy::too_many_lines)] // one linear build walk with the spill valve
pub(super) fn build_hash_join_state(
    right: &mut PullOperator,
    right_key: &CompiledExpr,
    key_mode: JoinKeyMode,
    extra_keys: &[(CompiledExpr, CompiledExpr, JoinKeyMode)],
    probe_floor: usize,
    memory: &MemoryTracker,
    collation: Collation,
) -> Result<HashJoinState, ExecError> {
    let mut handed_over =
        match build_dense_directly(right, right_key, key_mode, extra_keys, probe_floor, memory)? {
            DenseBuild::Built(state) => return Ok(*state),
            DenseBuild::Declined(batches) => VecDeque::from(batches),
        };
    let mut build = PartitionedBuild::with_partitions(BUILD_PARTITIONS);
    let mut grace: Option<GraceJoin> = None;
    // Bytes reserved for the resident map, measured through used()
    // snapshots so entry, bucket, and payload reserves all count.
    let mut build_reserved = 0_usize;
    let mut key_bounds: Option<(Value, Value)> = None;
    let bound_order = BoundOrderKey {
        value_kind: pintail_sql::OrderValueKind::Ordinary,
        index: 0,
        ascending: true,
        nulls_first: true,
        collation: None,
    };
    // The resident build's batches are what leaves no room to pull the next
    // one, or to work through it: they go to partitions first, as they
    // would when an insert is refused.
    let make_room = |build: &mut PartitionedBuild,
                     grace: &mut Option<GraceJoin>,
                     build_reserved: &mut usize,
                     bytes: usize|
     -> Result<(), ExecError> {
        if grace.is_none() && !build.is_empty() {
            // Only a full budget sends the build to partitions. Anything
            // else `ensure_transient` answers - a cancellation, a deadline
            // - is the query ending, and is carried out rather than
            // swallowed for the next pull to rediscover.
            match memory.ensure_transient(bytes) {
                Ok(()) => {}
                Err(ExecError::MemoryLimitExceeded { .. }) => {
                    let mut partitions = GraceJoin::create();
                    spill_resident(build, &mut partitions, memory)?;
                    memory.release(*build_reserved);
                    *build_reserved = 0;
                    *grace = Some(partitions);
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    };
    loop {
        make_room(
            &mut build,
            &mut grace,
            &mut build_reserved,
            right.scan_transient_floor(),
        )?;
        // Batches the direct dense build read before declining come first.
        let next = match handed_over.pop_front() {
            Some(batch) => Some(batch),
            None => right.next_batch(memory)?,
        };
        let Some(batch) = next else {
            break;
        };
        let batch = compacted(batch)?;
        let batch_bytes = batch.estimated_bytes();
        make_room(
            &mut build,
            &mut grace,
            &mut build_reserved,
            batch_bytes.saturating_mul(2),
        )?;
        // A wide upstream join can return more than a scan-sized batch.
        // Bin it in bounded pieces when it occupies most of the headroom,
        // so resident insertion reaches its spill valve before keys alone
        // exhaust the ceiling. Ordinary batches retain their partition walk.
        let bin_rows = if batch_bytes > memory.remaining() / 2 {
            1024
        } else {
            batch.row_count().max(1)
        };
        let mut rows = batch.selection().selected_rows().peekable();
        // The batch's index among the build's kept batches, once a row of
        // it is inserted resident.
        let mut kept: Option<u32> = None;
        while rows.peek().is_some() {
            let buffers =
                |grace: &Option<GraceJoin>| grace.as_ref().map_or(0, GraceJoin::buffers_charged);
            // Without the partitions' buffers, here and wherever it is
            // compared: they are not the build's to give back.
            let mut used_before_batch = memory.used().saturating_sub(buffers(&grace));
            // Keys first, binned by the partition each will land in; the inserts
            // follow one partition at a time.
            let mut binned: Vec<Vec<(JoinHashKey, usize)>> = vec![Vec::new(); build.partitions()];
            // Keys are held for the whole batch before any of them are inserted, so
            // they are charged as they accumulate. Without this a batch of long
            // text keys allocates every normalized key at once and passes the
            // query's ceiling before a single per-row check runs.
            let mut binned_bytes = 0_usize;
            // Fixed-size keys are charged a step at a time rather than one
            // by one: each charge is several atomic updates shared with
            // every thread of the query, and per row they were the largest
            // single cost of building a hundred-thousand-row side. A key
            // that holds heap bytes still settles at once, with the step.
            let mut pending = 0_usize;
            let settle = |pending: &mut usize, binned_bytes: &mut usize| -> Result<(), ExecError> {
                if *pending > 0 {
                    memory.ensure_transient(batch_bytes.saturating_add(*pending))?;
                    memory.reserve(*pending)?;
                    *binned_bytes = binned_bytes.saturating_add(*pending);
                    *pending = 0;
                }
                Ok(())
            };
            for row in rows.by_ref().take(bin_rows) {
                let value = right_key.evaluate(&batch, row)?;
                if !matches!(value, Value::Null) {
                    match &mut key_bounds {
                        None => {
                            memory.reserve(value.heap_bytes().saturating_mul(2))?;
                            key_bounds = Some((value.clone(), value.clone()));
                        }
                        Some((minimum, maximum)) => {
                            if compare_sort_values(&value, minimum, bound_order, collation)
                                == Ordering::Less
                            {
                                *minimum = value.clone();
                            }
                            if compare_sort_values(&value, maximum, bound_order, collation)
                                == Ordering::Greater
                            {
                                *maximum = value.clone();
                            }
                        }
                    }
                }
                let Some(key) = normalized_join_key(value, key_mode)? else {
                    continue;
                };
                let Some(key) = composite_join_key(key, &batch, row, extra_keys, JoinSide::Build)?
                else {
                    continue;
                };
                let heap_bytes = key.heap_bytes();
                // Previously binned keys are already reserved. Only the pending
                // keys and the live batch are additional to the tracker here.
                pending = pending
                    .saturating_add(heap_bytes.saturating_add(size_of::<(JoinHashKey, usize)>()));
                if heap_bytes > 0 || pending >= BINNED_RESERVE_STEP {
                    settle(&mut pending, &mut binned_bytes)?;
                }
                binned[build.slot(&key)].push((key, row));
            }
            settle(&mut pending, &mut binned_bytes)?;
            let binned = binned.into_iter().enumerate().flat_map(|(slot, keys)| {
                let slot = (slot, keys.len());
                keys.into_iter().map(move |(key, row)| (slot, key, row))
            });
            for (slot, key, row) in binned {
                if let Some(grace) = grace.as_mut() {
                    let values = batch_row(&batch, row)?;
                    grace.build_files[grace_partition(&key, 0)].append(&key, &values, memory)?;
                    continue;
                }
                let inserted = match kept {
                    Some(index) => Ok(index),
                    None => memory
                        .reserve(batch_bytes)
                        .and_then(|()| build.keep(batch.clone())),
                }
                .and_then(|index| {
                    kept = Some(index);
                    let row = u32::try_from(row).map_err(|_| {
                        ExecError::InvalidBatch(
                            "a build batch holds more rows than a join addresses",
                        )
                    })?;
                    insert_resident_row(
                        &mut build,
                        slot,
                        key,
                        BuildRow { batch: index, row },
                        batch_bytes,
                        memory,
                    )
                });
                match inserted {
                    Ok(()) => {}
                    Err(ExecError::MemoryLimitExceeded { .. }) => {
                        // Out of memory with rows to spill: either the query's
                        // own ceiling landed inside one batch, past the
                        // proactive half-ceiling valve below, or the process
                        // budget refused what the query ceiling allowed. Both
                        // used to fail the query, and under load the second was
                        // the common one: every admitted query is entitled to
                        // its own ceiling, but their sum is not, so the budget
                        // is a spill signal here, not a verdict. Drain the map
                        // to partitions and route this row there; a batch the
                        // ceiling could not keep goes there whole.
                        let mut partitions = GraceJoin::create();
                        spill_resident(&mut build, &mut partitions, memory)?;
                        kept = None;
                        // Everything this batch reserved beyond its binned keys,
                        // plus the map from earlier batches; a partial insert's
                        // reservations are included because the map is empty now.
                        let this_batch = memory
                            .used()
                            .saturating_sub(partitions.buffers_charged())
                            .saturating_sub(used_before_batch)
                            .saturating_sub(binned_bytes);
                        memory.release(build_reserved.saturating_add(this_batch));
                        build_reserved = 0;
                        used_before_batch = memory
                            .used()
                            .saturating_sub(partitions.buffers_charged())
                            .saturating_sub(binned_bytes);
                        let value = right_key.evaluate(&batch, row)?;
                        let key = normalized_join_key(value, key_mode)?
                            .and_then(|key| {
                                composite_join_key(key, &batch, row, extra_keys, JoinSide::Build)
                                    .transpose()
                            })
                            .transpose()?
                            .expect("the key was binned, so it normalizes");
                        let values = batch_row(&batch, row)?;
                        partitions.build_files[grace_partition(&key, 0)]
                            .append(&key, &values, memory)?;
                        grace = Some(partitions);
                    }
                    Err(error) => return Err(error),
                }
            }
            memory.release(binned_bytes);
            build_reserved = build_reserved.saturating_add(
                memory
                    .used()
                    .saturating_sub(buffers(&grace))
                    .saturating_sub(used_before_batch),
            );
            // Proactive spill at half the ceiling, like sort and aggregation:
            // drain the resident map into partition files and route the rest
            // of the build (and later the probe) through them.
            if grace.is_none() && build_reserved > memory.limit() / 2 && !build.is_empty() {
                let mut partitions = GraceJoin::create();
                spill_resident(&mut build, &mut partitions, memory)?;
                kept = None;
                memory.release(build_reserved);
                build_reserved = 0;
                grace = Some(partitions);
            }
        }
    }
    // Under a shared budget a build that fitted can still leave no room for
    // the probe to pull its next batch; it goes to partitions now, while it
    // still can, rather than failing the probe.
    if grace.is_none() && !build.is_empty() {
        match memory.ensure_transient(probe_floor) {
            Ok(()) => {}
            Err(ExecError::MemoryLimitExceeded { .. }) => {
                let mut partitions = GraceJoin::create();
                spill_resident(&mut build, &mut partitions, memory)?;
                memory.release(build_reserved);
                build_reserved = 0;
                grace = Some(partitions);
            }
            Err(error) => return Err(error),
        }
    }
    // A build that stayed resident (no grace spill) is never mutated again:
    // every remaining reader only probes it. Dense direct-address probe
    // (experiments/RESULTS.md e04, 2.4-4.2x; e85 extends it to every reader
    // of `get`, not only the fused join-aggregate).
    if grace.is_none() {
        build.finalize_dense();
    }
    Ok(HashJoinState {
        build,
        grace,
        key_bounds,
        batch: None,
        batch_reserved: Held::default(),
        batch_row_bytes: 0,
        row: 0,
        match_index: 0,
        left_values: None,
        left_key: None,
        left_reserved: 0,
        prefetched: VecDeque::new(),
        ready: VecDeque::new(),
        probe_batches: 0,
        input_done: false,
        input_failed: None,
        narrowed: 0,
        filter_reserved: 0,
        build_reserved,
    })
}

/// Probe rows the join reads before building, and, when the probe side
/// ended within the caps, the set of keys it carries.
#[derive(Default)]
pub(super) struct ProbePrefetch {
    pub(super) batches: VecDeque<(RecordBatch, Held)>,
    pub(super) keys: Option<Arc<HashSet<JoinHashKey>>>,
    /// The complete key set of each additional key, in order, when the
    /// read-ahead collected them; empty otherwise.
    pub(super) extra_keys: Vec<Arc<HashSet<JoinHashKey>>>,
    pub(super) keys_reserved: usize,
}

impl ProbePrefetch {
    /// The batches with the bytes of each.
    fn held(&self) -> impl Iterator<Item = (&RecordBatch, usize)> {
        self.batches.iter().map(|(batch, held)| (batch, held.bytes))
    }
}

/// Probe rows read ahead of the build before the join gives up on
/// filtering the build side. A probe side that ends within this many rows
/// is small enough that reading it twice over would cost nothing worth
/// having; one that does not is served from the read-ahead first and
/// streamed after, and the build side is taken whole.
pub(crate) const PROBE_PREFETCH_ROWS: u64 = 65_536;

/// Distinct probe keys a build-side filter may hold to be taken beneath a
/// join or a DISTINCT on the build side, to the input the key column comes
/// from. A larger set stays above them.
pub(super) const BUILD_KEYS_BELOW_JOIN: usize = 4_096;

/// Distinct probe keys the build-side filter will hold.
const PROBE_FILTER_KEYS: usize = 65_536;

/// Distinct build keys copied into a membership test for the probe scan.
/// A narrow span is a bitmap whatever the count; this caps the keys
/// gathered from a hashed build before the span is known.
const PROBE_MEMBERSHIP_KEYS: usize = 1 << 20;

/// Keys a probe membership test may hold as a hashed set, when the build's
/// keys spread too widely for a bitmap: past this the lookup per probe row
/// costs about what the join's own probe does.
const PROBE_MEMBERSHIP_SPARSE_KEYS: usize = 65_536;

/// The build side must be estimated at least this many times the probe's
/// rows before the probe is read ahead to filter it. Reading ahead costs a
/// key per probe row and a test per build row; a probe near the build's
/// size can drop few build rows for that, and a probe the build's equal
/// drops none. The instruction gate's 4,096-row self-join measured the
/// read-ahead at a seventh of the whole query while filtering nothing.
pub(crate) const PROBE_PREFETCH_BUILD_RATIO: u64 = 4;

/// Whether the probe side is read ahead of the build.
///
/// A left or anti join keeps every probe row and never restricts the probe
/// scan, so reading ahead costs it nothing beyond the bounded read-ahead
/// itself. An inner or semi join restricts its probe scan to the build's
/// key span once the build exists, and a probe scan that has started
/// cannot be restricted, so those read ahead only when statistics say the
/// probe side is small enough to end within the read-ahead. When both
/// sides are estimated, every kind reads ahead only if the build is at
/// least [`PROBE_PREFETCH_BUILD_RATIO`] times the probe.
pub(super) const fn probe_prefetch_applies(
    kind: BoundJoinKind,
    probe_estimate: Option<u64>,
    build_estimate: Option<u64>,
) -> bool {
    if let (Some(probe), Some(build)) = (probe_estimate, build_estimate)
        && probe.saturating_mul(PROBE_PREFETCH_BUILD_RATIO) > build
    {
        return false;
    }
    match kind {
        BoundJoinKind::Left | BoundJoinKind::Anti => true,
        BoundJoinKind::Inner | BoundJoinKind::Semi => {
            matches!(probe_estimate, Some(rows) if rows <= PROBE_PREFETCH_ROWS)
        }
        BoundJoinKind::Scalar | BoundJoinKind::Cross => false,
    }
}

/// Reads the probe side ahead of the build, up to the row, key and memory
/// caps, collecting the normalized join key of every row. The batches are
/// kept for the probe in their original order; the key set exists only if
/// the probe side ended within the caps, since a partial set would drop
/// build rows that later probe rows need. A complete probe also gets a set
/// per additional key, as [`peek_small_probe`] collects them.
pub(super) fn prefetch_probe(
    left: &mut PullOperator,
    left_key: &CompiledExpr,
    key_mode: JoinKeyMode,
    extra_keys: &[(CompiledExpr, CompiledExpr, JoinKeyMode)],
    memory: &MemoryTracker,
) -> Result<ProbePrefetch, ExecError> {
    let mut prefetch = ProbePrefetch::default();
    let mut keys: HashSet<JoinHashKey> = HashSet::new();
    let mut keys_reserved = 0_usize;
    let mut rows = 0_u64;
    let mut held = 0_usize;
    let mut last_bytes = 0_usize;
    let complete = loop {
        // The read-ahead never takes more than a quarter of the ceiling,
        // nor more than half of what is free right now: the build side and
        // the probe's own working set still have to fit, and in a chain of
        // joins each level's read-ahead pulls the level below it, so the
        // nested holdings have to converge rather than each take a quarter.
        let ceiling = (memory.limit() / 4).min(memory.remaining() / 2);
        if rows >= PROBE_PREFETCH_ROWS
            || keys.len() >= PROBE_FILTER_KEYS
            || held.saturating_add(last_bytes) > ceiling
        {
            break false;
        }
        let Some(batch) = left.next_batch(memory)? else {
            break true;
        };
        let bytes = batch.estimated_bytes();
        memory.reserve(bytes)?;
        held = held.saturating_add(bytes);
        last_bytes = bytes;
        rows = rows.saturating_add(u64::try_from(batch.visible_row_count()).unwrap_or(u64::MAX));
        for row in batch.selection().selected_rows() {
            memory.ensure_transient(
                bytes.saturating_add(left_key.allocation_upper_bound(&batch, row)),
            )?;
            let Some(key) = normalized_join_key(left_key.evaluate(&batch, row)?, key_mode)? else {
                continue;
            };
            if keys.contains(&key) {
                continue;
            }
            let cost = key
                .heap_bytes()
                .saturating_add(size_of::<JoinHashKey>())
                .saturating_add(HASH_ENTRY_OVERHEAD);
            memory.reserve(cost)?;
            keys_reserved = keys_reserved.saturating_add(cost);
            keys.insert(key);
        }
        prefetch.batches.push_back((batch, Held::reserved(bytes)));
    };
    if complete {
        for (extra_left, _, extra_mode) in extra_keys {
            let extra = probe_key_set(
                prefetch.held(),
                extra_left,
                *extra_mode,
                &mut keys_reserved,
                memory,
            )?;
            prefetch.extra_keys.push(Arc::new(extra));
        }
        prefetch.keys = Some(Arc::new(keys));
        prefetch.keys_reserved = keys_reserved;
    } else {
        memory.release(keys_reserved);
    }
    Ok(prefetch)
}

/// Probe rows a join that did not read ahead by estimate still peeks at
/// before building, to find a probe side that turned out small.
const PROBE_PEEK_ROWS: u64 = 8_192;

/// Reads the probe side's first batches, up to [`PROBE_PEEK_ROWS`], ahead of
/// the build. The batches are kept for the probe in order. When the probe
/// ends within them and is at most a [`PROBE_PREFETCH_BUILD_RATIO`]th of the
/// build's estimate, their keys are collected to filter the build side, as a
/// read-ahead chosen by estimate would. Keys are taken only once the probe
/// is known to be complete, so a large probe costs the peek nothing but the
/// batches it holds a little early.
///
/// Every additional key gets its own set too. A build row that matches some
/// probe row has each of its keys among that key's probe values, so each set
/// filters the build on its own; for a composite key whose first part is
/// shared by many build rows, the second part is often the one that narrows.
pub(super) fn peek_small_probe(
    left: &mut PullOperator,
    left_key: &CompiledExpr,
    key_mode: JoinKeyMode,
    extra_keys: &[(CompiledExpr, CompiledExpr, JoinKeyMode)],
    build_estimate: Option<u64>,
    memory: &MemoryTracker,
) -> Result<ProbePrefetch, ExecError> {
    let mut prefetch = ProbePrefetch::default();
    let mut rows = 0_u64;
    let mut held = 0_usize;
    loop {
        let ceiling = (memory.limit() / 4).min(memory.remaining() / 2);
        if rows > PROBE_PEEK_ROWS || held > ceiling {
            return Ok(prefetch);
        }
        let Some(batch) = left.next_batch(memory)? else {
            break;
        };
        let bytes = batch.estimated_bytes();
        memory.reserve(bytes)?;
        held = held.saturating_add(bytes);
        rows = rows.saturating_add(u64::try_from(batch.visible_row_count()).unwrap_or(u64::MAX));
        prefetch.batches.push_back((batch, Held::reserved(bytes)));
    }
    if rows > 0
        && build_estimate
            .is_some_and(|build| rows.saturating_mul(PROBE_PREFETCH_BUILD_RATIO) > build)
    {
        return Ok(prefetch);
    }
    let mut keys_reserved = 0_usize;
    let keys = probe_key_set(
        prefetch.held(),
        left_key,
        key_mode,
        &mut keys_reserved,
        memory,
    )?;
    for (extra_left, _, extra_mode) in extra_keys {
        let extra = probe_key_set(
            prefetch.held(),
            extra_left,
            *extra_mode,
            &mut keys_reserved,
            memory,
        )?;
        prefetch.extra_keys.push(Arc::new(extra));
    }
    prefetch.keys = Some(Arc::new(keys));
    prefetch.keys_reserved = keys_reserved;
    Ok(prefetch)
}

/// The distinct normalized values of `key` over the held probe batches,
/// charging each new one to `reserved`.
pub(super) fn probe_key_set<'batch>(
    batches: impl Iterator<Item = (&'batch RecordBatch, usize)>,
    key: &CompiledExpr,
    key_mode: JoinKeyMode,
    reserved: &mut usize,
    memory: &MemoryTracker,
) -> Result<HashSet<JoinHashKey>, ExecError> {
    let mut keys: HashSet<JoinHashKey> = HashSet::new();
    for (batch, bytes) in batches {
        for row in batch.selection().selected_rows() {
            memory
                .ensure_transient(bytes.saturating_add(key.allocation_upper_bound(batch, row)))?;
            let Some(value) = normalized_join_key(key.evaluate(batch, row)?, key_mode)? else {
                continue;
            };
            if keys.contains(&value) {
                continue;
            }
            let cost = value
                .heap_bytes()
                .saturating_add(size_of::<JoinHashKey>())
                .saturating_add(HASH_ENTRY_OVERHEAD);
            memory.reserve(cost)?;
            *reserved = reserved.saturating_add(cost);
            keys.insert(value);
        }
    }
    Ok(keys)
}

/// The probe side's integer keys as a membership structure the build-side
/// filter tests straight from a packed column, without building a `Value`
/// and a hash key per build row. That per-row path cost about 1,800
/// instructions a row on the instruction gate's 4,096-row join - a fifth of
/// the whole query - for a test that is one bit lookup.
#[derive(Debug)]
pub(super) enum IntegerKeySet {
    /// One bit per value from `low` upward, when the keys span a narrow range.
    Bitmap { low: i128, words: Vec<u64> },
    /// The keys themselves when the span is too wide for a bitmap.
    Sparse(HashSet<i128>),
}

impl IntegerKeySet {
    /// Widest key span the bitmap form covers: sixteen million values, two
    /// mebibytes of bits.
    const BITMAP_SPAN: i128 = 1 << 24;

    /// Builds the set from the probe's keys; `None` when any key is not an
    /// integer, since the packed test has nothing to compare then.
    pub(super) fn from_keys(keys: &HashSet<JoinHashKey>) -> Option<Self> {
        let values = keys
            .iter()
            .map(integer_key)
            .collect::<Option<Vec<i128>>>()?;
        Self::from_values(values)
    }

    /// The set of a flat build's keys, from its direct slots: one bit per
    /// offset whose slot names a bucket.
    pub(super) fn from_direct(minimum: i128, slots: &[u32]) -> Self {
        let mut words = vec![0_u64; slots.len().div_ceil(64)];
        for (offset, slot) in slots.iter().enumerate() {
            if *slot != 0 {
                words[offset / 64] |= 1 << (offset % 64);
            }
        }
        Self::Bitmap {
            low: minimum,
            words,
        }
    }

    /// Whether the keys fill at least seven eighths of the span from the
    /// smallest to the largest, or there are none. A scan restricted by a
    /// join already narrows to that span; a test that could drop at most an
    /// eighth more of it is not worth a lookup a row.
    pub(super) fn fills_span(&self) -> bool {
        let (keys, span) = match self {
            Self::Bitmap { words, .. } => {
                let keys = words
                    .iter()
                    .map(|word| word.count_ones() as usize)
                    .sum::<usize>();
                let span = words
                    .iter()
                    .rposition(|word| *word != 0)
                    .map_or(0, |index| {
                        index * 64 + (64 - words[index].leading_zeros() as usize)
                    });
                (keys, span)
            }
            Self::Sparse(values) => {
                let (Some(low), Some(high)) = (values.iter().min(), values.iter().max()) else {
                    return true;
                };
                let span =
                    usize::try_from(high - low).map_or(usize::MAX, |span| span.saturating_add(1));
                (values.len(), span)
            }
        };
        keys == 0 || keys.saturating_mul(8) >= span.saturating_mul(7)
    }

    /// Bytes the set holds.
    pub(super) fn heap_bytes(&self) -> usize {
        match self {
            Self::Bitmap { words, .. } => words.len() * size_of::<u64>(),
            Self::Sparse(values) => values.capacity() * (size_of::<i128>() + 8),
        }
    }

    /// Builds the set from integer values; `None` only when a bitmap span
    /// does not fit the address space.
    pub(super) fn from_values(values: Vec<i128>) -> Option<Self> {
        let (Some(low), Some(high)) = (values.iter().min().copied(), values.iter().max().copied())
        else {
            return Some(Self::Sparse(HashSet::new()));
        };
        if high - low < Self::BITMAP_SPAN {
            let span = usize::try_from(high - low + 1).ok()?;
            let mut words = vec![0_u64; span.div_ceil(64)];
            for value in values {
                let offset = usize::try_from(value - low).ok()?;
                words[offset / 64] |= 1 << (offset % 64);
            }
            Some(Self::Bitmap { low, words })
        } else {
            Some(Self::Sparse(values.into_iter().collect()))
        }
    }

    pub(super) fn contains(&self, value: i128) -> bool {
        match self {
            Self::Bitmap { low, words } => {
                let Some(offset) = value
                    .checked_sub(*low)
                    .and_then(|delta| usize::try_from(delta).ok())
                else {
                    return false;
                };
                words
                    .get(offset / 64)
                    .is_some_and(|word| word & (1 << (offset % 64)) != 0)
            }
            Self::Sparse(values) => values.contains(&value),
        }
    }
}

/// The keys as integers, when every one is an integer and there are at
/// most `limit` of them.
pub(super) fn integer_key_values(keys: &HashSet<JoinHashKey>, limit: usize) -> Option<Vec<i128>> {
    if keys.len() > limit {
        return None;
    }
    keys.iter()
        .map(|key| match key {
            JoinHashKey::NegativeInteger(value) => Some(i128::from(*value)),
            JoinHashKey::NonNegativeInteger(value) => Some(i128::from(*value)),
            _ => None,
        })
        .collect()
}

/// The keys as collation weight bytes, when there are at most `limit` and
/// every one is a text key: what a scan's side index looks rows up by.
pub(super) fn text_key_weights(keys: &HashSet<JoinHashKey>, limit: usize) -> Option<Vec<&[u8]>> {
    if keys.len() > limit {
        return None;
    }
    keys.iter()
        .map(|key| match key {
            JoinHashKey::CollatedText(weights) => Some(weights.as_slice()),
            _ => None,
        })
        .collect()
}

/// The smallest and largest integer key in the set, as values a scan can
/// restrict on; `None` when any key is not an integer.
pub(super) fn integer_key_span(keys: &HashSet<JoinHashKey>) -> Option<(Value, Value)> {
    let mut negatives: Option<(i64, i64)> = None;
    let mut naturals: Option<(u64, u64)> = None;
    for key in keys {
        match key {
            JoinHashKey::NegativeInteger(value) => {
                negatives = Some(negatives.map_or((*value, *value), |(low, high)| {
                    (low.min(*value), high.max(*value))
                }));
            }
            JoinHashKey::NonNegativeInteger(value) => {
                naturals = Some(naturals.map_or((*value, *value), |(low, high)| {
                    (low.min(*value), high.max(*value))
                }));
            }
            _ => return None,
        }
    }
    let minimum = match (negatives, naturals) {
        (Some((low, _)), _) => Value::Int64(low),
        (None, Some((low, _))) => Value::UInt64(low),
        (None, None) => return None,
    };
    let maximum = match (naturals, negatives) {
        (Some((_, high)), _) => Value::UInt64(high),
        (None, Some((_, high))) => Value::Int64(high),
        (None, None) => return None,
    };
    Some((minimum, maximum))
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
/// Number of grace-join partitions; key hashes route rows uniformly, so
/// each partition holds roughly build-bytes / 16.
pub(super) const GRACE_PARTITIONS: usize = 16;

/// One append-mode spill file of `(join key, row values)` pairs.
///
/// Rows are framed into a small in-memory buffer and reach the file in
/// bursts, each an open, append and close, so the thirty-two partitions a
/// grace join feeds round-robin hold one descriptor between them rather
/// than one each. The file is created on the first flush, so a partition
/// that never receives a row costs nothing.
pub(super) struct GraceRun {
    run: Option<spill::AppendRun>,
    /// Framed records not yet on disk.
    buffer: Vec<u8>,
    buffered: u64,
    /// Whether the buffer's capacity is charged to the query. A partition
    /// the ceiling could not afford a buffer for flushes every append.
    charged: bool,
    closed: Option<spill::ClosedRun>,
    sealed: bool,
    entries: u64,
}

/// Bytes a partition buffers before it flushes. Small enough that a
/// join's two sets of sixteen partitions buffer one megabyte between
/// them, large enough that a flush writes whole rows by the hundred.
const GRACE_BUFFER: usize = 32 * 1024;

impl GraceRun {
    const fn create() -> Self {
        Self {
            run: None,
            buffer: Vec::new(),
            buffered: 0,
            charged: false,
            closed: None,
            sealed: false,
            entries: 0,
        }
    }

    fn append(
        &mut self,
        key: &JoinHashKey,
        row: &[Value],
        memory: &MemoryTracker,
    ) -> Result<(), ExecError> {
        if self.sealed {
            return Err(ExecError::InvalidPhysicalPlan("grace run already sealed"));
        }
        // Thirty-two buffers are a megabyte. They leave most of what there is
        // to the scans the join still reads, which cannot do with less than a
        // block of rows takes.
        let roomy = memory.remaining() / 8 >= GRACE_BUFFER;
        if roomy && !self.charged && self.buffer.capacity() == 0 {
            match memory.reserve(GRACE_BUFFER) {
                Ok(()) => {
                    self.buffer.reserve_exact(GRACE_BUFFER);
                    self.charged = true;
                }
                // No room for a buffer: every append goes straight to disk,
                // slower and still correct, rather than failing a join
                // that is spilling precisely because memory is short.
                Err(ExecError::MemoryLimitExceeded { .. }) => {}
                Err(error) => return Err(error),
            }
        }
        let mut encoder = spill::Encoder::with_capacity(64);
        encode_join_key(&mut encoder, key);
        encoder.values(row);
        spill::write_record(&mut self.buffer, &encoder.finish())
            .map_err(|error| ExecError::Source(format!("join spill frame: {error}")))?;
        self.buffered += 1;
        self.entries += 1;
        if !self.charged || self.buffer.len() >= GRACE_BUFFER {
            self.flush(memory)?;
        }
        Ok(())
    }

    /// Writes the buffered rows in one open-append-close.
    fn flush(&mut self, memory: &MemoryTracker) -> Result<(), ExecError> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        if self.run.is_none() {
            self.run = Some(
                spill::AppendRun::create("pintail-join-spill-", memory.spill())
                    .map_err(|error| ExecError::Source(format!("join spill create: {error}")))?,
            );
        }
        self.run
            .as_mut()
            .expect("created above")
            .flush(&self.buffer, self.buffered)
            .map_err(|error| ExecError::Source(format!("join spill write: {error}")))?;
        self.buffer.clear();
        self.buffered = 0;
        Ok(())
    }

    /// Seals the run on first use and opens a fresh reader over its file.
    ///
    /// Every call reopens. The serve loop reads a partition's build side to
    /// find out whether it fits and, when it does not, splits that same
    /// partition by reading it again; a single-use reader turned the second
    /// read into "grace run read twice", so a build side that overflowed
    /// while being served could never be re-partitioned and the depth bound
    /// was unreachable from the path that needs it. A sealed run holds no
    /// descriptor of its own: the closed run keeps the file alive, and the
    /// reader is the only handle for as long as it lives.
    fn reader(&mut self, memory: &MemoryTracker) -> Result<GraceRunReader, ExecError> {
        self.seal(memory)?;
        let reader = match &self.closed {
            Some(closed) => Some(
                closed
                    .open()
                    .map_err(|error| ExecError::Source(format!("join spill reopen: {error}")))?,
            ),
            None => None,
        };
        Ok(GraceRunReader { reader })
    }

    /// Flushes what is buffered and closes the run. Idempotent; a sealed
    /// run refuses further appends.
    fn seal(&mut self, memory: &MemoryTracker) -> Result<(), ExecError> {
        self.sealed = true;
        self.flush(memory)?;
        if let Some(run) = self.run.take() {
            self.closed = Some(run.seal());
        }
        self.abandon(memory);
        Ok(())
    }

    /// Drops the buffer with what it holds, and gives its charge back. For
    /// a run whose buffered rows are written, or that is read no more.
    fn abandon(&mut self, memory: &MemoryTracker) {
        self.sealed = true;
        self.buffer = Vec::new();
        if self.charged {
            memory.release(GRACE_BUFFER);
            self.charged = false;
        }
    }
}

/// Streams back one grace-join spill file; `None` is a run nothing was
/// ever appended to.
struct GraceRunReader {
    reader: Option<spill::RunReader>,
}

impl GraceRunReader {
    fn next_entry(&mut self) -> Result<Option<(JoinHashKey, Vec<Value>)>, ExecError> {
        let Some(reader) = self.reader.as_mut() else {
            return Ok(None);
        };
        let Some(payload) = reader
            .next()
            .map_err(|error| ExecError::Source(format!("join spill read: {error}")))?
        else {
            return Ok(None);
        };
        let mut decoder = spill::Decoder::new(payload);
        let entry = decode_join_key(&mut decoder)
            .and_then(|key| Ok((key, decoder.values()?)))
            .map_err(|error| ExecError::Source(format!("join spill decode: {error}")))?;
        Ok(Some(entry))
    }
}

const JOIN_KEY_NEGATIVE: u8 = 0;
const JOIN_KEY_NON_NEGATIVE: u8 = 1;
const JOIN_KEY_MYSQL_NUMBER: u8 = 2;
const JOIN_KEY_SCALAR: u8 = 3;
const JOIN_KEY_COMPOSITE: u8 = 4;
const JOIN_KEY_NULL: u8 = 5;
const JOIN_KEY_COLLATED_TEXT: u8 = 6;

fn encode_join_key(encoder: &mut spill::Encoder, key: &JoinHashKey) {
    match key {
        JoinHashKey::Null => encoder.u8(JOIN_KEY_NULL),
        JoinHashKey::NegativeInteger(value) => {
            encoder.u8(JOIN_KEY_NEGATIVE);
            encoder.i64(*value);
        }
        JoinHashKey::NonNegativeInteger(value) => {
            encoder.u8(JOIN_KEY_NON_NEGATIVE);
            encoder.u64(*value);
        }
        JoinHashKey::MysqlNumber(value) => {
            encoder.u8(JOIN_KEY_MYSQL_NUMBER);
            encoder.f64(value.get());
        }
        JoinHashKey::Scalar(value) => {
            encoder.u8(JOIN_KEY_SCALAR);
            encoder.value(value);
        }
        JoinHashKey::CollatedText(bytes) => {
            encoder.u8(JOIN_KEY_COLLATED_TEXT);
            encoder.bytes(bytes);
        }
        JoinHashKey::Composite(parts) => {
            encoder.u8(JOIN_KEY_COMPOSITE);
            encoder.count(parts.len());
            for part in parts {
                encode_join_key(encoder, part);
            }
        }
    }
}

fn decode_join_key(decoder: &mut spill::Decoder<'_>) -> Result<JoinHashKey, String> {
    match decoder.u8()? {
        JOIN_KEY_NEGATIVE => Ok(JoinHashKey::NegativeInteger(decoder.i64()?)),
        JOIN_KEY_NON_NEGATIVE => Ok(JoinHashKey::NonNegativeInteger(decoder.u64()?)),
        JOIN_KEY_MYSQL_NUMBER => Ok(JoinHashKey::MysqlNumber(pintail_types::Float64::new(
            decoder.f64()?,
        ))),
        JOIN_KEY_SCALAR => Ok(JoinHashKey::Scalar(decoder.value()?)),
        JOIN_KEY_COLLATED_TEXT => Ok(JoinHashKey::CollatedText(decoder.bytes()?.to_vec())),
        JOIN_KEY_NULL => Ok(JoinHashKey::Null),
        JOIN_KEY_COMPOSITE => {
            let count = decoder.count()?;
            let mut parts = Vec::with_capacity(count.min(64));
            for _ in 0..count {
                parts.push(decode_join_key(decoder)?);
            }
            Ok(JoinHashKey::Composite(parts))
        }
        other => Err(format!("spilled join key holds unknown tag {other}")),
    }
}

/// How many times one partition may be split again before a build side that
/// still will not fit is reported as unjoinable skew.
pub(super) const MAX_GRACE_DEPTH: usize = 3;

fn grace_partition(key: &JoinHashKey, seed: u64) -> usize {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    seed.hash(&mut hasher);
    key.hash(&mut hasher);
    #[allow(clippy::cast_possible_truncation)] // modulo 16 keeps any width
    {
        (hasher.finish() as usize) % GRACE_PARTITIONS
    }
}

/// A partition that hashing cannot shrink is replayed one build row at a
/// time for each probe. Keeping the probe's match count across the replay
/// preserves outer, scalar, semi, and anti semantics without duplicating
/// unmatched output across sub-partitions.
struct SkewReplay {
    build: GraceRun,
    probes: GraceRunReader,
    current: Option<(JoinHashKey, Vec<Value>)>,
    entries: Option<GraceRunReader>,
    matches: usize,
    reserved: usize,
    scalar: Option<Vec<Value>>,
    /// The build rows a budget lets this replay keep, in file order. Every
    /// probe walks these from memory before the file continues where they
    /// stop, so the rows that fit are read from disk once rather than once
    /// per probe.
    resident: Vec<(JoinHashKey, Vec<Value>)>,
    resident_bytes: usize,
    /// Build rows past the resident prefix, in file order.
    tail: Option<GraceRun>,
    prepared: bool,
    /// Position of the current probe within the resident prefix.
    cursor: usize,
}

impl SkewReplay {
    fn new(build: GraceRun, probes: GraceRunReader) -> Self {
        Self {
            build,
            probes,
            current: None,
            entries: None,
            matches: 0,
            reserved: 0,
            scalar: None,
            resident: Vec::new(),
            resident_bytes: 0,
            tail: None,
            prepared: false,
            cursor: 0,
        }
    }

    /// Reads the partition once, keeping what a quarter of the ceiling
    /// affords and writing the rest to its own run. A partition that fits
    /// entirely leaves no tail and is never read from disk again.
    fn prepare(&mut self, memory: &MemoryTracker) -> Result<(), ExecError> {
        if self.prepared {
            return Ok(());
        }
        self.prepared = true;
        let budget = (memory.limit() / 4).min(memory.remaining() / 2);
        let mut source = self.build.reader(memory)?;
        let mut tail = GraceRun::create();
        let mut spilling = false;
        while let Some((key, row)) = source.next_entry()? {
            if !spilling {
                let bytes = estimated_row_payload_bytes(&row)
                    .saturating_add(key.heap_bytes())
                    .saturating_add(size_of::<(JoinHashKey, Vec<Value>)>());
                if self.resident_bytes.saturating_add(bytes) <= budget
                    && memory.reserve(bytes).is_ok()
                {
                    self.resident_bytes = self.resident_bytes.saturating_add(bytes);
                    self.resident.push((key, row));
                    continue;
                }
                spilling = true;
            }
            tail.append(&key, &row, memory)?;
        }
        if tail.entries > 0 {
            self.tail = Some(tail);
        }
        Ok(())
    }

    /// The next build row for the current probe: the resident prefix first,
    /// then the tail file from where the prefix stops.
    fn next_build(
        &mut self,
        memory: &MemoryTracker,
    ) -> Result<Option<(JoinHashKey, Vec<Value>)>, ExecError> {
        if self.cursor < self.resident.len() {
            let entry = self.resident[self.cursor].clone();
            self.cursor += 1;
            return Ok(Some(entry));
        }
        if self.entries.is_none() {
            let Some(tail) = self.tail.as_mut() else {
                return Ok(None);
            };
            self.entries = Some(tail.reader(memory)?);
        }
        self.entries.as_mut().expect("tail opened").next_entry()
    }

    /// Hands back the resident prefix once the partition is served.
    fn release(&mut self, memory: &MemoryTracker) {
        self.clear_probe(memory);
        memory.release(self.resident_bytes);
        self.resident = Vec::new();
        self.resident_bytes = 0;
        if let Some(tail) = &mut self.tail {
            tail.abandon(memory);
        }
    }

    fn clear_probe(&mut self, memory: &MemoryTracker) {
        self.current = None;
        self.scalar = None;
        self.entries = None;
        self.cursor = 0;
        memory.release(self.reserved);
        self.reserved = 0;
        self.matches = 0;
    }

    fn next_row(
        &mut self,
        kind: BoundJoinKind,
        right_width: usize,
        residual: Option<&CompiledExpr>,
        columns: &[BoundColumn],
        memory: &MemoryTracker,
    ) -> Result<Option<Vec<Value>>, ExecError> {
        self.prepare(memory)?;
        loop {
            memory.check_interruption()?;
            if self.current.is_none() {
                let Some((key, row)) = self.probes.next_entry()? else {
                    return Ok(None);
                };
                let bytes = estimated_row_payload_bytes(&row).saturating_add(key.heap_bytes());
                memory.reserve(bytes)?;
                self.reserved = bytes;
                self.current = Some((key, row));
                self.cursor = 0;
                self.entries = None;
            }
            let next = self.next_build(memory)?;
            let (probe_key, left) = self.current.as_ref().expect("probe loaded");
            if let Some((key, right)) = next {
                memory.ensure_transient(
                    estimated_row_payload_bytes(&right).saturating_add(key.heap_bytes()),
                )?;
                if &key != probe_key {
                    continue;
                }
                if residual.is_some() {
                    let candidates = vec![right.clone()];
                    if apply_join_residual(residual, columns, left, Some(&candidates), false)?
                        .is_none_or(|rows| rows.is_empty())
                    {
                        continue;
                    }
                }
                self.matches = self.matches.saturating_add(1);
                match kind {
                    BoundJoinKind::Inner | BoundJoinKind::Left | BoundJoinKind::Scalar => {
                        if kind == BoundJoinKind::Scalar && self.matches > 1 {
                            return Err(ExecError::ScalarSubqueryRows { rows: self.matches });
                        }
                        let mut output = left.clone();
                        output.extend(right);
                        let bytes = estimated_row_payload_bytes(&output);
                        memory.ensure_transient(bytes)?;
                        if kind == BoundJoinKind::Scalar {
                            memory.reserve(bytes)?;
                            self.reserved += bytes;
                            self.scalar = Some(output);
                            continue;
                        }
                        return Ok(Some(output));
                    }
                    BoundJoinKind::Semi => {
                        let output = left.clone();
                        self.clear_probe(memory);
                        return Ok(Some(output));
                    }
                    BoundJoinKind::Anti => {
                        self.clear_probe(memory);
                    }
                    BoundJoinKind::Cross => {
                        return Err(ExecError::InvalidPhysicalPlan(
                            "cross join reached skew replay",
                        ));
                    }
                }
            } else {
                let output = if self.matches == 0 {
                    match kind {
                        BoundJoinKind::Left | BoundJoinKind::Scalar => {
                            let mut row = left.clone();
                            row.extend(std::iter::repeat_n(Value::Null, right_width));
                            Some(row)
                        }
                        BoundJoinKind::Anti => Some(left.clone()),
                        _ => None,
                    }
                } else {
                    self.scalar.take()
                };
                self.clear_probe(memory);
                if output.is_some() {
                    return Ok(output);
                }
            }
        }
    }
}

/// Partitioned join state once the build side overflowed the ceiling.
pub(super) struct GraceJoin {
    build_files: Vec<GraceRun>,
    probe_files: Vec<GraceRun>,
    /// How many times each partition has been re-partitioned. Parallel to
    /// the file vectors, which grow as oversized partitions are split.
    depths: Vec<usize>,
    /// Probe routing finished; partitions are being served.
    probing_done: bool,
    /// Next partition to load in the serve phase.
    current: usize,
    /// The loaded partition's probe entries being replayed.
    replay: Option<GraceRunReader>,
    /// The loaded partition's build rows, read back from its file.
    build: PartitionedBuild<Vec<Value>>,
    /// Bytes reserved for the loaded partition's build map.
    partition_reserved: usize,
    skew: Option<SkewReplay>,
}

impl GraceJoin {
    fn create() -> Self {
        let mut build_files = Vec::with_capacity(GRACE_PARTITIONS);
        let mut probe_files = Vec::with_capacity(GRACE_PARTITIONS);
        for _ in 0..GRACE_PARTITIONS {
            build_files.push(GraceRun::create());
            probe_files.push(GraceRun::create());
        }
        Self {
            build_files,
            probe_files,
            depths: vec![0; GRACE_PARTITIONS],
            probing_done: false,
            current: 0,
            replay: None,
            build: PartitionedBuild::with_partitions(BUILD_PARTITIONS),
            partition_reserved: 0,
            skew: None,
        }
    }

    /// Hands back what is held for the partition being served, and the
    /// write buffers of runs that are not sealed because nothing will read
    /// them any more.
    fn release(&mut self, memory: &MemoryTracker) {
        memory.release(self.partition_reserved);
        self.partition_reserved = 0;
        for run in self.build_files.iter_mut().chain(&mut self.probe_files) {
            run.abandon(memory);
        }
        if let Some(skew) = &mut self.skew {
            skew.release(memory);
        }
    }

    /// What the partitions' write buffers are charged. Each run gives its
    /// own back when it is sealed, so a build that measures its charge by
    /// what the tracker holds leaves these out: given back with the build
    /// too, they were bytes of another operator's.
    fn buffers_charged(&self) -> usize {
        self.build_files
            .iter()
            .chain(&self.probe_files)
            .filter(|run| run.charged)
            .count()
            * GRACE_BUFFER
    }
}

/// Splits one partition whose build side did not fit into a fresh round of
/// partitions under a different hash seed, and appends them to the work
/// list. A different seed is the point: rows that collided under the
/// previous one are spread by this one, so a partition that was merely
/// unlucky becomes joinable. Rows sharing a single key follow each other
/// into the same piece no matter the seed, which is why the depth bound
/// exists to end the recursion.
pub(super) fn split_grace_partition(
    grace: &mut GraceJoin,
    index: usize,
    memory: &MemoryTracker,
) -> Result<(), ExecError> {
    let depth = grace.depths[index];
    if depth >= MAX_GRACE_DEPTH {
        return Err(ExecError::Source(
            "grace join partition still exceeds the memory ceiling after re-partitioning \
             (one join key holds more rows than the ceiling); raise the limit"
                .to_owned(),
        ));
    }
    let first = grace.build_files.len();
    for _ in 0..GRACE_PARTITIONS {
        grace.build_files.push(GraceRun::create());
        grace.probe_files.push(GraceRun::create());
        grace.depths.push(depth + 1);
    }
    let seed = u64::try_from(depth).unwrap_or(0).saturating_add(1);
    // Move each source file out so its replacement can be written to while
    // the original is read; the emptied slot is never served again.
    let mut build = std::mem::replace(&mut grace.build_files[index], GraceRun::create());
    let mut entries = build.reader(memory)?;
    while let Some((key, values)) = entries.next_entry()? {
        let target = first + grace_partition(&key, seed);
        grace.build_files[target].append(&key, &values, memory)?;
    }
    let mut probe = std::mem::replace(&mut grace.probe_files[index], GraceRun::create());
    let mut entries = probe.reader(memory)?;
    while let Some((key, values)) = entries.next_entry()? {
        let target = first + grace_partition(&key, seed);
        grace.probe_files[target].append(&key, &values, memory)?;
    }
    // No piece receives another row. Sealed now, each gives its write
    // buffer back; left open until it was served, the thirty-two pieces of
    // a split kept up to a megabyte charged between them while every
    // partition ahead of them was loaded, and under a ceiling of a few
    // megabytes that is the room those partitions needed to fit.
    for run in grace.build_files[first..]
        .iter_mut()
        .chain(grace.probe_files[first..].iter_mut())
    {
        run.seal(memory)?;
    }
    Ok(())
}

/// Keeps only the build-side rows a residual ON predicate accepts.
///
/// A hash join matches on equality alone, so an ON clause that also compares
/// the two sides with something else - `a.starts_at >= b.effective_from` -
/// needs its remaining conjuncts applied to each candidate pair. Filtering the
/// bucket here rather than above the join is what preserves outer semantics:
/// a left row whose every candidate fails the residual arrives at `join_emit`
/// with an empty bucket and is NULL-extended, exactly as `MySQL` does. Moving
/// the same predicate into WHERE drops that row instead, which is why it is
/// not a workaround.
/// The bucket rows the residual keeps. A semi or anti join asks only
/// whether any row survives, so `first_only` stops at the first.
fn apply_join_residual(
    residual: Option<&CompiledExpr>,
    columns: &[BoundColumn],
    left_values: &[Value],
    matches: Option<&[Vec<Value>]>,
    first_only: bool,
) -> Result<Option<Vec<Vec<Value>>>, ExecError> {
    let (Some(residual), Some(matches)) = (residual, matches) else {
        return Ok(matches.map(<[_]>::to_vec));
    };
    let column_types = columns
        .iter()
        .map(|column| column.data_type)
        .collect::<Vec<_>>();
    let mut kept = Vec::with_capacity(matches.len());
    for right_values in matches {
        let mut candidate = left_values.to_vec();
        candidate.extend(right_values.iter().cloned());
        let vectors = rows_to_columns(std::slice::from_ref(&candidate), &column_types)?;
        let batch = RecordBatch::new(1, vectors)?;
        if predicate_truth(&residual.evaluate(&batch, 0)?)? {
            kept.push(right_values.clone());
            if first_only {
                break;
            }
        }
    }
    // An empty bucket must read as "no match", not as a match producing
    // nothing - the two differ for LEFT and ANTI.
    Ok((!kept.is_empty()).then_some(kept))
}

/// One join-emit step shared by the in-memory probe loop and the grace
/// replay: produces at most one output row and reports whether this left
/// row is finished.
pub(super) fn join_emit(
    kind: BoundJoinKind,
    left_values: &[Value],
    matches: Option<&[Vec<Value>]>,
    match_index: &mut usize,
    right_width: usize,
) -> Result<(Option<Vec<Value>>, bool), ExecError> {
    if kind == BoundJoinKind::Scalar && matches.is_some_and(|rows| rows.len() > 1) {
        return Err(ExecError::ScalarSubqueryRows {
            rows: matches.map_or(0, <[_]>::len),
        });
    }
    let output = match kind {
        BoundJoinKind::Inner | BoundJoinKind::Left | BoundJoinKind::Scalar => {
            if let Some(right_values) = matches.and_then(|matches| matches.get(*match_index)) {
                *match_index += 1;
                let mut output = left_values.to_vec();
                output.extend(right_values.iter().cloned());
                Some(output)
            } else if matches!(kind, BoundJoinKind::Left | BoundJoinKind::Scalar)
                && *match_index == 0
            {
                *match_index = 1;
                let mut output = left_values.to_vec();
                output.extend(std::iter::repeat_n(Value::Null, right_width));
                Some(output)
            } else {
                None
            }
        }
        BoundJoinKind::Semi if matches.is_some() => Some(left_values.to_vec()),
        BoundJoinKind::Anti if matches.is_none() => Some(left_values.to_vec()),
        BoundJoinKind::Semi | BoundJoinKind::Anti => None,
        BoundJoinKind::Cross => {
            return Err(ExecError::InvalidPhysicalPlan(
                "cross semantics reached hash join",
            ));
        }
    };
    let complete = match kind {
        BoundJoinKind::Inner | BoundJoinKind::Left | BoundJoinKind::Scalar => {
            *match_index >= matches.map_or(1, <[_]>::len)
        }
        BoundJoinKind::Semi | BoundJoinKind::Anti => true,
        BoundJoinKind::Cross => unreachable!("handled above"),
    };
    Ok((output, complete))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn next_hash_join_batch(
    left: &mut PullOperator,
    kind: BoundJoinKind,
    left_key: &CompiledExpr,
    key_mode: JoinKeyMode,
    extra_keys: &[(CompiledExpr, CompiledExpr, JoinKeyMode)],
    right_width: usize,
    column_types: &[DataType],
    residual: Option<&CompiledExpr>,
    residual_columns: &[BoundColumn],
    residual_reads: Option<&ResidualReads>,
    state: &mut HashJoinState,
    memory: &MemoryTracker,
) -> Result<Option<RecordBatch>, ExecError> {
    if state.grace.is_some() {
        return next_grace_join_batch(
            left,
            kind,
            left_key,
            key_mode,
            extra_keys,
            right_width,
            column_types,
            residual,
            residual_columns,
            state,
            memory,
        );
    }
    let probe = Probe {
        kind,
        left_key,
        key_mode,
        extra_keys,
        right_width,
        column_types,
    };
    let reads = match (residual, residual_reads) {
        (None, _) => None,
        (Some(_), Some(reads)) => Some(reads),
        (Some(_), None) => {
            return Err(ExecError::InvalidPhysicalPlan(
                "a join residual reached the probe without its read columns",
            ));
        }
    };
    let semi_or_anti = matches!(kind, BoundJoinKind::Semi | BoundJoinKind::Anti);
    if !(semi_or_anti && reads.is_some())
        && let Pooled::Served(output) = next_parallel_probe(left, &probe, reads, state, memory)?
    {
        return Ok(output);
    }
    match reads {
        None => next_hash_join_columns(left, &probe, state, memory),
        Some(reads) if semi_or_anti => {
            next_hash_join_existence_columns(left, &probe, reads, state, memory)
        }
        Some(reads) => next_hash_join_residual_columns(left, &probe, reads, state, memory),
    }
}

/// A residual ON predicate compiled against only the columns it reads.
///
/// The probe gathers each candidate pair into a batch the residual reads.
/// Gathering every probe and build column there copied the whole joined
/// row for each candidate, though a residual such as `b.at >= a.from`
/// reads two of them; the batch holds the read columns alone.
pub(super) struct ResidualReads {
    /// The residual, compiled against `sources` in order.
    expr: CompiledExpr,
    /// Each read column's position in the probe-then-build layout.
    sources: Vec<usize>,
    /// Each read column's type.
    types: Vec<DataType>,
    /// Columns in the probe-then-build layout.
    layout_width: usize,
}

impl ResidualReads {
    /// `predicate` over the probe-then-build `columns`. A predicate that
    /// holds a subquery, or reads by a position rather than a column, is
    /// compiled against every column as before.
    pub(super) fn compile(
        predicate: &BoundExpr,
        columns: &[BoundColumn],
        collation: Collation,
    ) -> Result<Self, ExecError> {
        let mut read = std::collections::BTreeSet::new();
        let sources = if residual_positions(predicate, columns, &mut read) && !read.is_empty() {
            read.into_iter().collect::<Vec<_>>()
        } else {
            (0..columns.len()).collect()
        };
        let narrowed = sources
            .iter()
            .map(|position| columns[*position].clone())
            .collect::<Vec<_>>();
        Ok(Self {
            expr: CompiledExpr::compile(predicate, &narrowed, collation)?,
            types: narrowed.iter().map(|column| column.data_type).collect(),
            sources,
            layout_width: columns.len(),
        })
    }
}

/// Collects the position in `columns` each column of `expr` compiles to -
/// the first that names it, as compilation resolves it. `false` where the
/// expression holds anything whose reads this does not follow.
fn residual_positions(
    expr: &BoundExpr,
    columns: &[BoundColumn],
    read: &mut std::collections::BTreeSet<usize>,
) -> bool {
    use pintail_sql::BoundExprKind;
    match &expr.kind {
        BoundExprKind::Column(column) => {
            let Some(position) = columns.iter().position(|candidate| {
                candidate.database_id == column.database_id
                    && candidate.table_id == column.table_id
                    && candidate.column_id == column.column_id
                    && candidate
                        .relation_name
                        .eq_ignore_ascii_case(&column.relation_name)
            }) else {
                return false;
            };
            read.insert(position);
            true
        }
        BoundExprKind::Literal(_) => true,
        BoundExprKind::Unary { expr, .. } | BoundExprKind::IsNull { expr, .. } => {
            residual_positions(expr, columns, read)
        }
        BoundExprKind::Binary { left, right, .. } => {
            residual_positions(left, columns, read) && residual_positions(right, columns, read)
        }
        BoundExprKind::Scalar { args, .. } => args
            .iter()
            .all(|argument| residual_positions(argument, columns, read)),
        _ => false,
    }
}

/// Candidates a semi or anti join tries for each probe row in its first
/// round; each later round tries twice as many.
const FIRST_TRIES: usize = 4;

/// One probe row of a semi or anti join with a residual, while its
/// candidates are tried.
struct Existence<'build> {
    probe_row: u32,
    bucket: &'build [BuildRow],
    /// Candidates tried so far, from the front of the bucket.
    tried: usize,
    /// Candidates the row's next round tries.
    tries: usize,
    /// Whether a candidate passed the residual.
    found: bool,
}

impl Existence<'_> {
    const fn undecided(&self) -> bool {
        !self.found && self.tried < self.bucket.len()
    }
}

/// A resident semi or anti join with a residual, probed a batch at a time.
///
/// A probe row needs only whether one of its candidates passes the
/// residual, so its candidates are tried a few at a time - `FIRST_TRIES`,
/// then twice as many each round - and the row is decided at the first
/// that passes. A key shared by thousands of build rows then costs each
/// probe row a handful of tests, where testing its whole bucket made the
/// join quadratic in the bucket's size. Candidates after the first that
/// passes are never evaluated, as `EXISTS` stops at its first row.
fn next_hash_join_existence_columns(
    left: &mut PullOperator,
    probe: &Probe<'_>,
    reads: &ResidualReads,
    state: &mut HashJoinState,
    memory: &MemoryTracker,
) -> Result<Option<RecordBatch>, ExecError> {
    let residual = &reads.expr;
    let left_width = reads.layout_width.saturating_sub(probe.right_width);
    loop {
        let exhausted = state
            .batch
            .as_ref()
            .is_none_or(|batch| state.row >= batch.row_count());
        if exhausted && !load_probe_batch(left, state, memory)? {
            return Ok(None);
        }
        let batch = state.batch.as_ref().expect("probe batch loaded");
        let mut rows = Vec::new();
        while state.row < batch.row_count() && rows.len() < SPILL_SERVE_BATCH_ROWS {
            let row = state.row;
            state.row += 1;
            if !batch.selection().is_selected(row) {
                continue;
            }
            let key = probe.key(batch, row)?;
            rows.push(Existence {
                probe_row: probe_row_index(row)?,
                bucket: key
                    .as_ref()
                    .and_then(|key| state.build.get(key))
                    .unwrap_or(&[]),
                tried: 0,
                tries: FIRST_TRIES,
                found: false,
            });
        }
        let mut open = (0..rows.len())
            .filter(|index| rows[*index].undecided())
            .collect::<VecDeque<_>>();
        while !open.is_empty() {
            let mut candidates = Picks::new(&state.build, state.batch_row_bytes, 0);
            let mut owners = Vec::new();
            let mut reached = Vec::new();
            // A round holds about a batch of candidates; the rows it does not
            // reach wait at the front for the next.
            while let Some(&index) = open.front() {
                if !owners.is_empty()
                    && (owners.len() >= SPILL_SERVE_BATCH_ROWS
                        || candidates.bytes.saturating_mul(2) > memory.remaining())
                {
                    break;
                }
                open.pop_front();
                let row = &mut rows[index];
                let bucket = row.bucket;
                let end = bucket.len().min(row.tried.saturating_add(row.tries));
                for build_row in &bucket[row.tried..end] {
                    candidates.push(row.probe_row, Some(*build_row));
                    owners.push(index);
                }
                row.tried = end;
                row.tries = row.tries.saturating_mul(2).min(SPILL_SERVE_BATCH_ROWS);
                reached.push(index);
            }
            let candidate_batch =
                candidates.gather(batch, &reads.sources, &reads.types, left_width)?;
            memory.ensure_transient(candidate_batch.estimated_bytes())?;
            // A probe row decided by an earlier candidate is never tested
            // again, so the vector pass declines any batch that raises
            // something rather than report what the row path would not
            // have reached.
            let mask = match residual.evaluate_filter_mask(&candidate_batch)? {
                Some(mask) => Some(mask),
                None => residual.evaluate_quiet_mask(&candidate_batch),
            };
            for (candidate, &owner) in owners.iter().enumerate() {
                if rows[owner].found {
                    continue;
                }
                rows[owner].found = match &mask {
                    Some(mask) => mask.is_selected(candidate),
                    None => predicate_truth(&residual.evaluate(&candidate_batch, candidate)?)?,
                };
            }
            open.extend(reached.into_iter().filter(|index| rows[*index].undecided()));
        }
        let mut picks = Picks::new(&state.build, state.batch_row_bytes, rows.len());
        let semi = probe.kind == BoundJoinKind::Semi;
        for row in &rows {
            if row.found == semi {
                picks.push(row.probe_row, None);
            }
        }
        if picks.probe_rows.is_empty() {
            continue;
        }
        let output = picks.output(batch, probe.column_types, probe.probe_width())?;
        memory.ensure_transient(output.estimated_bytes())?;
        return Ok(Some(output));
    }
}

/// What a batch probe needs of its join.
struct Probe<'join> {
    kind: BoundJoinKind,
    left_key: &'join CompiledExpr,
    key_mode: JoinKeyMode,
    extra_keys: &'join [(CompiledExpr, CompiledExpr, JoinKeyMode)],
    right_width: usize,
    column_types: &'join [DataType],
}

impl Probe<'_> {
    /// Whether the output pairs probe rows with build rows, rather than
    /// passing probe rows alone as a semi or anti join does.
    const fn pairs(&self) -> bool {
        matches!(
            self.kind,
            BoundJoinKind::Inner | BoundJoinKind::Left | BoundJoinKind::Scalar
        )
    }

    /// The output's probe columns.
    fn probe_width(&self) -> usize {
        if self.pairs() {
            self.column_types.len().saturating_sub(self.right_width)
        } else {
            self.column_types.len()
        }
    }

    /// Row `row`'s normalized join key, `None` where it can match nothing.
    fn key(&self, batch: &RecordBatch, row: usize) -> Result<Option<JoinHashKey>, ExecError> {
        match normalized_join_key(self.left_key.evaluate(batch, row)?, self.key_mode)? {
            Some(primary) => {
                composite_join_key(primary, batch, row, self.extra_keys, JoinSide::Probe)
            }
            None => Ok(None),
        }
    }

    /// `batch`'s key column as packed integers, when the build is a flat
    /// integer table and the key is one such column: a probe row's bucket
    /// is then found from the integer itself, without a `Value` and a
    /// tagged key per row. A NULL key finds nothing either way - under a
    /// null-safe comparison too, since a flat table holds no NULL key.
    fn flat_keys<'batch>(
        &self,
        build: &PartitionedBuild,
        batch: &'batch RecordBatch,
    ) -> Option<(Keys<'batch>, &'batch crate::array::ValidityMask)> {
        if !build.is_dense()
            || !self.extra_keys.is_empty()
            || !matches!(self.key_mode.form, KeyForm::Integer)
        {
            return None;
        }
        match batch.column(self.left_key.column_index()?)?.typed()? {
            (crate::batch::TypedValues::Int64(values), validity) => {
                Some((Keys::Signed(values), validity))
            }
            (crate::batch::TypedValues::UInt64(values), validity) => {
                Some((Keys::Unsigned(values), validity))
            }
            _ => None,
        }
    }

    /// The build rows probe row `row` matches.
    #[inline]
    fn matches<'build>(
        &self,
        build: &'build PartitionedBuild,
        flat: Option<&(Keys<'_>, &crate::array::ValidityMask)>,
        batch: &RecordBatch,
        row: usize,
    ) -> Result<Option<&'build [BuildRow]>, ExecError> {
        if let Some((keys, validity)) = flat {
            return Ok(if validity.is_valid(row) {
                build.flat_find(keys.get(row)).map(|(_, rows)| rows)
            } else {
                None
            });
        }
        let key = self.key(batch, row)?;
        Ok(key.as_ref().and_then(|key| build.get(key)))
    }
}

/// The next probe batch the join reads: one read ahead of the build first,
/// its read-ahead reservation handed back before the probe takes its own
/// so the bytes are charged once. `false` once the probe side is exhausted.
fn load_probe_batch(
    left: &mut PullOperator,
    state: &mut HashJoinState,
    memory: &MemoryTracker,
) -> Result<bool, ExecError> {
    state.clear_batch(memory);
    let Some(batch) = state.next_input(left, memory)? else {
        memory.release(state.filter_reserved);
        state.filter_reserved = 0;
        return Ok(false);
    };
    let batch_bytes = batch.estimated_bytes();
    if let Err(short) = memory.reserve(batch_bytes) {
        if !state.set_ahead_aside(memory) {
            return Err(short);
        }
        memory.reserve(batch_bytes)?;
    }
    state.batch_reserved = Held::reserved(batch_bytes);
    state.batch_row_bytes = batch_bytes / batch.row_count().max(1);
    state.probe_batches += 1;
    state.batch = Some(batch);
    Ok(true)
}

/// Probe batches a join reads one at a time before it probes a round of
/// them on the pool.
const SERIAL_PROBE_BATCHES: usize = 2;

/// Room the ceiling must have left before a round is probed on the pool:
/// the round's whole output is held at once, where the serial probe holds
/// one output batch.
const PARALLEL_PROBE_HEADROOM: usize = 64 << 20;

/// What a pool round did with a call.
enum Pooled {
    /// The call is answered: an output batch, or `None` once the probe is done.
    Served(Option<RecordBatch>),
    /// The serial probe takes this call.
    Serial,
}

/// Serves a resident join from probe batches probed a round at a time on
/// the pool.
///
/// The serial probe runs one probe batch at a time on the statement's
/// thread, so a chain of joins that fans out below an aggregate spent its
/// whole run on one core while the aggregate above waited for it. The build
/// is resident and nothing writes it once probing starts, so a probe
/// batch's output depends on that batch alone: a round reads as many batches
/// as the pool has threads, probes each on its own worker exactly as the
/// serial probe would, and queues the outputs in probe order. The rows, and
/// their order, are the serial probe's; warnings raised on a worker are
/// recorded on the statement's thread in that order too.
///
/// [`Pooled::Serial`] hands the call back to the serial probe: a batch is part way
/// through, the join has not read enough yet to be worth a round, the pool
/// has one thread, or the ceiling is close.
fn next_parallel_probe(
    left: &mut PullOperator,
    probe: &Probe<'_>,
    residual: Option<&ResidualReads>,
    state: &mut HashJoinState,
    memory: &MemoryTracker,
) -> Result<Pooled, ExecError> {
    if let Some((output, bytes)) = state.ready.pop_front() {
        memory.release(bytes);
        return Ok(Pooled::Served(Some(output)));
    }
    let width = rayon::current_num_threads() >> state.narrowed.min(31);
    let idle = state
        .batch
        .as_ref()
        .is_none_or(|batch| state.row >= batch.row_count());
    if idle && state.input_done && state.prefetched.is_empty() {
        state.clear_batch(memory);
        memory.release(state.filter_reserved);
        state.filter_reserved = 0;
        return Ok(Pooled::Served(None));
    }
    if !idle
        || width < 2
        || state.probe_batches < SERIAL_PROBE_BATCHES
        || memory.remaining() < PARALLEL_PROBE_HEADROOM
    {
        return Ok(Pooled::Serial);
    }
    state.clear_batch(memory);
    loop {
        let round = read_round(left, state, memory, width)?;
        let build = &state.build;
        let room = RoundRoom {
            memory,
            left: AtomicUsize::new(memory.remaining() / 2),
        };
        let probed = round
            .par_iter()
            .map(|(batch, _)| {
                WorkerWarnings::capture(|| probe_whole_batch(probe, build, batch, residual, &room))
            })
            .collect::<Vec<_>>();
        let mut probed = round.into_iter().zip(probed);
        for ((batch, mut held), (outputs, warnings)) in probed.by_ref() {
            warnings.replay();
            let mut made = match outputs {
                Ok(made) => made,
                Err(stopped) => {
                    held.release(memory);
                    for ((_, held), _) in probed {
                        held.release(memory);
                    }
                    return Err(stopped);
                }
            };
            state.ready.extend(made.outputs.drain(..));
            if let Some((row, match_index)) = made.rest {
                // The serial probe goes on from here, and what was made of
                // the batches after this one is made again in its turn.
                state.batch_row_bytes = probe_row_bytes(&batch);
                held.take_back(memory);
                state.batch_reserved = held;
                state.batch = Some(batch);
                state.row = row;
                state.match_index = match_index;
                state.narrowed += 1;
                crate::counters::count(|counters| {
                    counters.probe_rounds_cut = counters.probe_rounds_cut.saturating_add(1);
                });
                break;
            }
            drop(batch);
            held.release(memory);
        }
        for (read, (outputs, _)) in probed.rev() {
            drop(outputs);
            state.prefetched.push_front(read);
        }
        if let Some((output, bytes)) = state.ready.pop_front() {
            memory.release(bytes);
            return Ok(Pooled::Served(Some(output)));
        }
        if state.batch.is_some() {
            return Ok(Pooled::Serial);
        }
        if state.input_done && state.prefetched.is_empty() {
            memory.release(state.filter_reserved);
            state.filter_reserved = 0;
            return Ok(Pooled::Served(None));
        }
        // A round whose rows all found nothing reads the next one.
    }
}

/// Up to `width` probe batches to probe at once, each with what it is
/// charged. None are left where the input has ended.
fn read_round(
    left: &mut PullOperator,
    state: &mut HashJoinState,
    memory: &MemoryTracker,
    width: usize,
) -> Result<Vec<(RecordBatch, Held)>, ExecError> {
    let mut round: Vec<(RecordBatch, Held)> = Vec::with_capacity(width);
    let mut round_bytes = 0_usize;
    // The input may be a join that reads rounds too, while this one is set
    // aside. A quarter of what neither the statement nor the rounds above
    // hold is less at each, so that all together fit into what was left.
    let most = memory.remaining().saturating_sub(memory.aside()) / 4;
    while round.len() < width {
        // The input has the room it would have if nothing were read ahead.
        for (_, held) in &mut round {
            held.set_aside(memory);
        }
        let next = state.next_input(left, memory);
        let room = round.iter_mut().all(|(_, held)| held.take_back(memory));
        let batch = match next {
            Ok(Some(batch)) => batch,
            Ok(None) => break,
            Err(error) if round.is_empty() => return Err(error),
            Err(stopped @ (ExecError::QueryCancelled | ExecError::QueryTimedOut)) => {
                for (_, held) in round {
                    held.release(memory);
                }
                return Err(stopped);
            }
            Err(error) => {
                // The batches before it may be all the statement needs.
                state.input_failed = Some(error);
                break;
            }
        };
        let bytes = batch.estimated_bytes();
        if round.is_empty() {
            memory.reserve(bytes)?;
        } else if !room
            || round_bytes.saturating_add(bytes) > most
            || memory.reserve(bytes).is_err()
        {
            // The round is as large as the ceiling allows; this batch
            // opens the next one.
            let held = Held::beside(&batch, memory);
            state.prefetched.push_front((batch, held));
            break;
        }
        round_bytes = round_bytes.saturating_add(bytes);
        state.probe_batches += 1;
        round.push((batch, Held::reserved(bytes)));
    }
    Ok(round)
}

/// Room the outputs of a round have together: half of what the statement
/// has left as it starts, as the operators above need some too.
struct RoundRoom<'memory> {
    memory: &'memory MemoryTracker,
    left: AtomicUsize,
}

impl RoundRoom<'_> {
    /// Charges an output: what was charged, or `None` where there is no room
    /// for it.
    fn take(&self, bytes: usize) -> Option<usize> {
        self.left
            .try_update(AtomicOrdering::Relaxed, AtomicOrdering::Relaxed, |left| {
                left.checked_sub(bytes)
            })
            .ok()?;
        self.memory.reserve(bytes).ok().map(|()| bytes)
    }
}

/// What a worker made of one probe batch.
struct ProbedBatch<'memory> {
    memory: &'memory MemoryTracker,
    /// Its outputs with what each is charged. Whatever is not taken from
    /// here gives its charge back, however the round ends.
    outputs: Vec<(RecordBatch, usize)>,
    /// The row and the match the serial probe goes on from, if the worker
    /// did not come to the end.
    rest: Option<(usize, usize)>,
}

impl Drop for ProbedBatch<'_> {
    fn drop(&mut self) {
        for (output, held) in self.outputs.drain(..) {
            drop(output);
            self.memory.release(held);
        }
    }
}

/// The output batches of one probe batch, in the order the serial probe
/// emits them, up to the first there is no room for. That one is kept as
/// well: it passed the check the serial probe makes of its one output.
///
/// A step that fails is left to the serial probe, with what it warned of.
/// Several workers share what the statement has left, so a step can lack
/// memory here that it has when it is the only one, and a LIMIT may end the
/// statement before a row that fails is reached. A round therefore fails no
/// query that the serial probe answers; only a statement that was stopped
/// ends here.
fn probe_whole_batch<'memory>(
    probe: &Probe<'_>,
    build: &PartitionedBuild,
    batch: &RecordBatch,
    residual: Option<&ResidualReads>,
    room: &RoundRoom<'memory>,
) -> Result<ProbedBatch<'memory>, ExecError> {
    let memory = room.memory;
    let (mut row, mut match_index) = (0, 0);
    let row_bytes = probe_row_bytes(batch);
    let mut probed = ProbedBatch {
        memory,
        outputs: Vec::new(),
        rest: None,
    };
    loop {
        let (before, warned) = ((row, match_index), super::WarningMark::here());
        let next = match residual {
            None => probe_columns_chunk(
                probe,
                build,
                batch,
                row_bytes,
                &mut row,
                &mut match_index,
                memory,
            ),
            Some(reads) => {
                probe_residual_chunk(probe, build, batch, row_bytes, &mut row, reads, memory)
            }
        };
        let output = match next {
            Ok(Some(output)) => output,
            Ok(None) => return Ok(probed),
            Err(stopped @ (ExecError::QueryCancelled | ExecError::QueryTimedOut)) => {
                return Err(stopped);
            }
            Err(_) => {
                drop(warned.take_since());
                probed.rest = Some(before);
                return Ok(probed);
            }
        };
        let held = room.take(output.estimated_bytes());
        probed.outputs.push((output, held.unwrap_or(0)));
        if held.is_none() {
            probed.rest = Some((row, match_index));
            return Ok(probed);
        }
    }
}

/// A resident join with no residual, probed a batch at a time.
///
/// Each probe row's matches are the build rows its key finds, in bucket
/// order, and each join kind emits them as [`join_emit`] does. The output's
/// probe columns are gathered from the probe batch - packed where it packs
/// them - and each matched build row's values are copied once, where the
/// row probe copied every cell into a row and then into a column.
fn next_hash_join_columns(
    left: &mut PullOperator,
    probe: &Probe<'_>,
    state: &mut HashJoinState,
    memory: &MemoryTracker,
) -> Result<Option<RecordBatch>, ExecError> {
    loop {
        let exhausted = state
            .batch
            .as_ref()
            .is_none_or(|batch| state.row >= batch.row_count());
        if exhausted && !load_probe_batch(left, state, memory)? {
            return Ok(None);
        }
        let batch = state.batch.as_ref().expect("probe batch loaded");
        let before = (state.row, state.match_index);
        let warned = super::WarningMark::here();
        match probe_columns_chunk(
            probe,
            &state.build,
            batch,
            state.batch_row_bytes,
            &mut state.row,
            &mut state.match_index,
            memory,
        ) {
            Err(ExecError::MemoryLimitExceeded { .. }) if state.set_ahead_aside(memory) => {
                drop(warned.take_since());
                (state.row, state.match_index) = before;
            }
            output => {
                if let Some(output) = output? {
                    return Ok(Some(output));
                }
            }
        }
    }
}

/// The next output batch of one probe batch through a join without a
/// residual, from probe row `*row` and its bucket's `*match_index` on;
/// `None` once the batch is done.
fn probe_columns_chunk(
    probe: &Probe<'_>,
    build: &PartitionedBuild,
    batch: &RecordBatch,
    batch_row_bytes: usize,
    row: &mut usize,
    match_index: &mut usize,
    memory: &MemoryTracker,
) -> Result<Option<RecordBatch>, ExecError> {
    let kind = probe.kind;
    let flat = probe.flat_keys(build, batch);
    loop {
        if *row >= batch.row_count() {
            return Ok(None);
        }
        let mut picks = Picks::new(build, batch_row_bytes, SPILL_SERVE_BATCH_ROWS);
        while *row < batch.row_count() && picks.probe_rows.len() < SPILL_SERVE_BATCH_ROWS {
            // Turning the picked rows into columns needs about as much again,
            // so under a tight ceiling the batch is cut where that still fits.
            if !picks.probe_rows.is_empty() && picks.bytes.saturating_mul(2) > memory.remaining() {
                break;
            }
            let current = *row;
            if !batch.selection().is_selected(current) {
                *row += 1;
                continue;
            }
            let matches = probe.matches(build, flat.as_ref(), batch, current)?;
            let probe_row = probe_row_index(current)?;
            let room = SPILL_SERVE_BATCH_ROWS - picks.probe_rows.len();
            match (kind, matches) {
                (BoundJoinKind::Scalar, Some(rows)) if rows.len() > 1 => {
                    return Err(ExecError::ScalarSubqueryRows { rows: rows.len() });
                }
                (
                    BoundJoinKind::Inner | BoundJoinKind::Left | BoundJoinKind::Scalar,
                    Some(rows),
                ) => {
                    // A bucket larger than what is left of the batch resumes
                    // at `match_index` on the next call.
                    let end = rows.len().min(*match_index + room);
                    for build_row in &rows[*match_index..end] {
                        picks.push(probe_row, Some(*build_row));
                    }
                    *match_index = end;
                    if *match_index < rows.len() {
                        break;
                    }
                }
                (BoundJoinKind::Left | BoundJoinKind::Scalar | BoundJoinKind::Anti, None)
                | (BoundJoinKind::Semi, Some(_)) => picks.push(probe_row, None),
                (BoundJoinKind::Inner | BoundJoinKind::Semi | BoundJoinKind::Anti, _) => {}
                (BoundJoinKind::Cross, _) => {
                    return Err(ExecError::InvalidPhysicalPlan(
                        "cross semantics reached hash join",
                    ));
                }
            }
            *match_index = 0;
            *row += 1;
        }
        if picks.probe_rows.is_empty() {
            continue;
        }
        let output = picks.output(batch, probe.column_types, probe.probe_width())?;
        memory.ensure_transient(output.estimated_bytes())?;
        return Ok(Some(output));
    }
}

fn probe_row_index(row: usize) -> Result<u32, ExecError> {
    u32::try_from(row).map_err(|_| {
        ExecError::InvalidBatch("a probe batch holds more rows than a join can address")
    })
}

/// A resident join with a residual, probed a batch at a time.
///
/// A chunk of probe rows gathers every candidate its keys find - each probe
/// row with its whole bucket - into one batch the residual reads, where the
/// row probe built a one-row batch per candidate. Each probe row then emits
/// by the candidates that pass, as the row probe decided: an inner or left
/// join keeps the passing pairs, a left join pads a row none passed, a
/// semi or anti join asks whether any passed. Where the residual has no
/// batch kernel it is evaluated candidate by candidate in the row probe's
/// order, a semi or anti row stopping at its first pass, so an error is the
/// one the row probe would raise.
fn next_hash_join_residual_columns(
    left: &mut PullOperator,
    probe: &Probe<'_>,
    reads: &ResidualReads,
    state: &mut HashJoinState,
    memory: &MemoryTracker,
) -> Result<Option<RecordBatch>, ExecError> {
    loop {
        let exhausted = state
            .batch
            .as_ref()
            .is_none_or(|batch| state.row >= batch.row_count());
        if exhausted && !load_probe_batch(left, state, memory)? {
            return Ok(None);
        }
        let batch = state.batch.as_ref().expect("probe batch loaded");
        let (before, warned) = (state.row, super::WarningMark::here());
        match probe_residual_chunk(
            probe,
            &state.build,
            batch,
            state.batch_row_bytes,
            &mut state.row,
            reads,
            memory,
        ) {
            Err(ExecError::MemoryLimitExceeded { .. }) if state.set_ahead_aside(memory) => {
                drop(warned.take_since());
                state.row = before;
            }
            output => {
                if let Some(output) = output? {
                    return Ok(Some(output));
                }
            }
        }
    }
}

/// The next output batch of one probe batch through a join with a
/// residual, from probe row `*row` on; `None` once the batch is done.
fn probe_residual_chunk(
    probe: &Probe<'_>,
    build: &PartitionedBuild,
    batch: &RecordBatch,
    batch_row_bytes: usize,
    row: &mut usize,
    reads: &ResidualReads,
    memory: &MemoryTracker,
) -> Result<Option<RecordBatch>, ExecError> {
    let residual = &reads.expr;
    let left_width = reads.layout_width.saturating_sub(probe.right_width);
    let flat = probe.flat_keys(build, batch);
    loop {
        if *row >= batch.row_count() {
            return Ok(None);
        }
        let mut candidates = Picks::new(build, batch_row_bytes, SPILL_SERVE_BATCH_ROWS);
        // Each probe row with the span of `candidates` its bucket filled.
        let mut groups = Vec::new();
        while *row < batch.row_count() {
            let current = *row;
            if !batch.selection().is_selected(current) {
                *row += 1;
                continue;
            }
            let bucket = probe.matches(build, flat.as_ref(), batch, current)?;
            let size = bucket.map_or(0, <[BuildRow]>::len);
            // A probe row keeps its bucket whole; a chunk holds at least one.
            if !groups.is_empty()
                && (candidates.probe_rows.len() + size > SPILL_SERVE_BATCH_ROWS
                    || candidates.bytes.saturating_mul(2) > memory.remaining())
            {
                break;
            }
            let probe_row = probe_row_index(current)?;
            let start = candidates.probe_rows.len();
            for build_row in bucket.into_iter().flatten() {
                candidates.push(probe_row, Some(*build_row));
            }
            groups.push((probe_row, start..candidates.probe_rows.len()));
            *row += 1;
        }
        if groups.is_empty() {
            continue;
        }
        // Before gathering, not after: a resident build with one popular
        // key can fill `candidates` past the batch bound, because the
        // guard above admits the first probe row's bucket whole however
        // large it is - a bucket cannot be split while `residual_picks`
        // decides semi, anti, outer and scalar semantics from seeing all
        // of it at once. Checking here turns an allocation that fails into
        // a budget that refuses, and the query ends without building the
        // batch first. Splitting a bucket across pulls needs match state
        // carried per probe row and is not attempted here.
        memory.ensure_transient(candidates.bytes)?;
        let candidate_batch = candidates.gather(batch, &reads.sources, &reads.types, left_width)?;
        memory.ensure_transient(candidate_batch.estimated_bytes())?;
        let mask = if candidate_batch.row_count() == 0 {
            None
        } else {
            match residual.evaluate_filter_mask(&candidate_batch)? {
                Some(mask) => Some(mask),
                None => residual.evaluate_quiet_mask(&candidate_batch),
            }
        };
        let passes = |candidate: usize| -> Result<bool, ExecError> {
            match &mask {
                Some(mask) => Ok(mask.is_selected(candidate)),
                None => predicate_truth(&residual.evaluate(&candidate_batch, candidate)?),
            }
        };
        let picks = residual_picks(probe.kind, groups, &candidates, &passes)?;
        if picks.probe_rows.is_empty() {
            continue;
        }
        let output = picks.output(batch, probe.column_types, probe.probe_width())?;
        memory.ensure_transient(output.estimated_bytes())?;
        return Ok(Some(output));
    }
}

/// Each probe row's output by its candidates that pass the residual:
/// `groups` holds each probe row with its span of `candidates`.
fn residual_picks<'build>(
    kind: BoundJoinKind,
    groups: Vec<(u32, std::ops::Range<usize>)>,
    candidates: &Picks<'build>,
    passes: &dyn Fn(usize) -> Result<bool, ExecError>,
) -> Result<Picks<'build>, ExecError> {
    let mut picks = Picks {
        build: candidates.build,
        probe_rows: Vec::with_capacity(groups.len()),
        build_rows: Vec::with_capacity(groups.len()),
        probe_row_bytes: candidates.probe_row_bytes,
        build_row_bytes: candidates.build_row_bytes,
        bytes: 0,
    };
    for (probe_row, span) in groups {
        match kind {
            BoundJoinKind::Semi | BoundJoinKind::Anti => {
                let mut found = false;
                for candidate in span {
                    if passes(candidate)? {
                        found = true;
                        break;
                    }
                }
                if found == (kind == BoundJoinKind::Semi) {
                    picks.push(probe_row, None);
                }
            }
            BoundJoinKind::Inner | BoundJoinKind::Left | BoundJoinKind::Scalar => {
                let mut kept = Vec::new();
                for candidate in span {
                    if passes(candidate)? {
                        kept.push(candidate);
                    }
                }
                if kind == BoundJoinKind::Scalar && kept.len() > 1 {
                    return Err(ExecError::ScalarSubqueryRows { rows: kept.len() });
                }
                if kept.is_empty() && kind != BoundJoinKind::Inner {
                    picks.push(probe_row, None);
                }
                for candidate in kept {
                    picks.push(probe_row, candidates.build_rows[candidate]);
                }
            }
            BoundJoinKind::Cross => {
                return Err(ExecError::InvalidPhysicalPlan(
                    "cross semantics reached hash join",
                ));
            }
        }
    }
    Ok(picks)
}

/// The rows one output batch of a batch probe pairs.
struct Picks<'build> {
    /// The build the build rows are kept in.
    build: &'build PartitionedBuild,
    /// Each output row's probe row, as a gather pick from the one batch.
    probe_rows: Vec<(u32, u32)>,
    /// Each output row's build row, `None` where the probe row stands alone.
    build_rows: Vec<Option<BuildRow>>,
    /// A probe row's share of its batch, for the output's size.
    probe_row_bytes: usize,
    /// About what one build row holds, for the output's size.
    build_row_bytes: usize,
    /// What the output will hold, for the memory valve.
    bytes: usize,
}

impl<'build> Picks<'build> {
    /// `probe_row_bytes` is [`probe_row_bytes`] of the probe batch.
    fn new(build: &'build PartitionedBuild, probe_row_bytes: usize, capacity: usize) -> Self {
        Self {
            build,
            probe_rows: Vec::with_capacity(capacity),
            build_rows: Vec::with_capacity(capacity),
            probe_row_bytes,
            build_row_bytes: build.row_bytes(),
            bytes: 0,
        }
    }

    fn push(&mut self, probe_row: u32, build_row: Option<BuildRow>) {
        self.bytes = self
            .bytes
            .saturating_add(self.probe_row_bytes)
            .saturating_add(if build_row.is_some() {
                self.build_row_bytes
            } else {
                0
            });
        self.probe_rows.push((0, probe_row));
        self.build_rows.push(build_row);
    }

    /// The output batch: the probe columns gathered from `batch`, then the
    /// build columns gathered from the build's kept batches, NULL where a
    /// probe row stands alone.
    fn output(
        &self,
        batch: &RecordBatch,
        column_types: &[DataType],
        probe_width: usize,
    ) -> Result<RecordBatch, ExecError> {
        let mut columns = Vec::with_capacity(column_types.len());
        for (column, data_type) in column_types.iter().take(probe_width).enumerate() {
            let source = batch.column(column).ok_or(ExecError::InvalidBatch(
                "join output is outside a probe column",
            ))?;
            columns.push(super::gather::gather(
                &[source],
                &self.probe_rows,
                *data_type,
            )?);
        }
        let build_picks = self
            .build_rows
            .iter()
            .map(|row| row.map(|row| (row.batch, row.row)))
            .collect::<Vec<_>>();
        for (column, data_type) in column_types.iter().skip(probe_width).enumerate() {
            columns.push(super::gather::gather_optional(
                &self.build.sources(column)?,
                &build_picks,
                *data_type,
            )?);
        }
        Ok(RecordBatch::new(self.probe_rows.len(), columns)?)
    }

    /// The columns at `sources` of the probe-then-build layout alone, a
    /// probe column below `probe_width` and a build column from there on.
    fn gather(
        &self,
        batch: &RecordBatch,
        sources: &[usize],
        types: &[DataType],
        probe_width: usize,
    ) -> Result<RecordBatch, ExecError> {
        let mut build_picks = None;
        let mut columns = Vec::with_capacity(sources.len());
        for (&source, &data_type) in sources.iter().zip(types) {
            if source < probe_width {
                let column = batch.column(source).ok_or(ExecError::InvalidBatch(
                    "join output is outside a probe column",
                ))?;
                columns.push(super::gather::gather(
                    &[column],
                    &self.probe_rows,
                    data_type,
                )?);
            } else {
                let picks = build_picks.get_or_insert_with(|| {
                    self.build_rows
                        .iter()
                        .map(|row| row.map(|row| (row.batch, row.row)))
                        .collect::<Vec<_>>()
                });
                columns.push(super::gather::gather_optional(
                    &self.build.sources(source - probe_width)?,
                    picks,
                    data_type,
                )?);
            }
        }
        Ok(RecordBatch::new(self.probe_rows.len(), columns)?)
    }
}

/// About what one row of a probe batch holds, for the output's size.
fn probe_row_bytes(batch: &RecordBatch) -> usize {
    batch.estimated_bytes() / batch.row_count().max(1)
}

/// Serves a grace-partitioned join: routes remaining probe rows to their
/// partition files (NULL-key rows resolve immediately), then loads each
/// build partition and replays its probe file through the shared emit
/// logic.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(super) fn next_grace_join_batch(
    left: &mut PullOperator,
    kind: BoundJoinKind,
    left_key: &CompiledExpr,
    key_mode: JoinKeyMode,
    extra_keys: &[(CompiledExpr, CompiledExpr, JoinKeyMode)],
    right_width: usize,
    column_types: &[DataType],
    residual: Option<&CompiledExpr>,
    residual_columns: &[BoundColumn],
    state: &mut HashJoinState,
    memory: &MemoryTracker,
) -> Result<Option<RecordBatch>, ExecError> {
    let mut rows = Vec::<Vec<Value>>::with_capacity(SPILL_SERVE_BATCH_ROWS);
    let mut buffered_bytes = 0_usize;
    let push = |rows: &mut Vec<Vec<Value>>,
                buffered_bytes: &mut usize,
                output: Vec<Value>|
     -> Result<(), ExecError> {
        let output_bytes = estimated_row_payload_bytes(&output);
        memory.ensure_transient(
            buffered_bytes
                .saturating_add(output_bytes)
                .saturating_add(size_of::<Vec<Value>>()),
        )?;
        *buffered_bytes = buffered_bytes
            .saturating_add(output_bytes)
            .saturating_add(size_of::<Vec<Value>>());
        rows.push(output);
        Ok(())
    };

    // Phase B: route the probe side to partition files.
    loop {
        let probing_done = state.grace.as_ref().is_some_and(|grace| grace.probing_done);
        if probing_done {
            break;
        }
        if rows.len() >= SPILL_SERVE_BATCH_ROWS {
            break;
        }
        if state.left_values.is_none()
            && !prepare_hash_join_left(left, left_key, key_mode, extra_keys, state, memory, false)?
        {
            let grace = state.grace.as_mut().expect("grace state engaged");
            grace.probing_done = true;
            // Routing is over, so no run receives another row. Closing every
            // writer now drops the join's largest descriptor holding - two
            // per partition - before serving opens them again one at a time.
            for run in grace
                .build_files
                .iter_mut()
                .chain(grace.probe_files.iter_mut())
            {
                run.seal(memory)?;
            }
            break;
        }
        let left_values = state
            .left_values
            .take()
            .expect("prepared join row is present");
        let key = state.left_key.take();
        match key {
            Some(key) => {
                let grace = state.grace.as_mut().expect("grace state engaged");
                grace.probe_files[grace_partition(&key, 0)].append(&key, &left_values, memory)?;
            }
            None => match kind {
                // NULL keys never match: inner/semi drop the row, left
                // emits it null-extended, anti passes it through.
                BoundJoinKind::Inner | BoundJoinKind::Semi => {}
                BoundJoinKind::Left | BoundJoinKind::Scalar => {
                    let mut output = left_values.clone();
                    output.extend(std::iter::repeat_n(Value::Null, right_width));
                    push(&mut rows, &mut buffered_bytes, output)?;
                }
                BoundJoinKind::Anti => {
                    push(&mut rows, &mut buffered_bytes, left_values.clone())?;
                }
                BoundJoinKind::Cross => {
                    return Err(ExecError::InvalidPhysicalPlan(
                        "cross semantics reached hash join",
                    ));
                }
            },
        }
        state.match_index = 0;
        memory.release(state.left_reserved);
        state.left_reserved = 0;
    }

    // Phase C: serve partitions.
    while rows.len() < SPILL_SERVE_BATCH_ROWS {
        // Turning the buffered rows into a batch needs about as much again
        // for the columns, so under a tight ceiling the batch is cut where
        // that copy still fits rather than refused once it is buffered.
        if !rows.is_empty() && buffered_bytes.saturating_mul(4) > memory.remaining() {
            break;
        }
        let grace = state.grace.as_mut().expect("grace state engaged");
        if !grace.probing_done {
            break;
        }
        if let Some(skew) = &mut grace.skew {
            if let Some(output) =
                skew.next_row(kind, right_width, residual, residual_columns, memory)?
            {
                push(&mut rows, &mut buffered_bytes, output)?;
                continue;
            }
            skew.release(memory);
            grace.skew = None;
        }
        if grace.replay.is_none() {
            if grace.current >= grace.build_files.len() {
                // Served: the partition files go now rather than when the
                // operator is dropped, which for a streamed join is later.
                let held = state
                    .grace
                    .take()
                    .map_or(0, |grace| grace.partition_reserved);
                memory.release(held);
                break;
            }
            let index = grace.current;
            grace.current += 1;
            // Load this partition's build rows into the partition map.
            grace.build.clear();
            memory.release(grace.partition_reserved);
            grace.partition_reserved = 0;
            let used_before = memory.used();
            let mut overflowed = false;
            let mut entries = grace.build_files[index].reader(memory)?;
            while let Some((key, values)) = entries.next_entry()? {
                // The partition this key lands in decides whether anything
                // grows; comparing the summed length against the summed
                // capacity let a full partition grow untracked while the others
                // still had room.
                if grace
                    .build
                    .reserve_for_key(
                        &key,
                        size_of::<JoinHashKey>()
                            .saturating_add(size_of::<Vec<Vec<Value>>>())
                            .saturating_add(HASH_ENTRY_OVERHEAD),
                        0,
                        memory,
                    )
                    .is_err()
                {
                    overflowed = true;
                    break;
                }
                if memory
                    .reserve(
                        key.heap_bytes()
                            .saturating_add(estimated_row_payload_bytes(&values)),
                    )
                    .is_err()
                {
                    overflowed = true;
                    break;
                }
                grace.build.entry_or_default(key).push(values);
            }
            if overflowed {
                // This partition's build side does not fit. Give back what it
                // took and split it again rather than failing the query.
                drop(entries);
                grace.build.clear();
                memory.release(memory.used().saturating_sub(used_before));
                if grace.depths[index] >= MAX_GRACE_DEPTH {
                    let build =
                        std::mem::replace(&mut grace.build_files[index], GraceRun::create());
                    let probes = grace.probe_files[index].reader(memory)?;
                    grace.skew = Some(SkewReplay::new(build, probes));
                    continue;
                }
                split_grace_partition(grace, index, memory)?;
                continue;
            }
            grace.partition_reserved = memory.used().saturating_sub(used_before);
            grace.replay = Some(grace.probe_files[index].reader(memory)?);
        }
        let Some(replay) = grace.replay.as_mut() else {
            break;
        };
        let Some((key, left_values)) = replay.next_entry()? else {
            grace.replay = None;
            continue;
        };
        let matches = grace.build.get(&key);
        let filtered = if residual.is_some() {
            apply_join_residual(
                residual,
                residual_columns,
                &left_values,
                matches,
                matches!(kind, BoundJoinKind::Semi | BoundJoinKind::Anti),
            )?
        } else {
            None
        };
        let matches = if residual.is_some() {
            filtered.as_deref()
        } else {
            matches
        };
        let mut match_index = 0_usize;
        loop {
            let (output, complete) =
                join_emit(kind, &left_values, matches, &mut match_index, right_width)?;
            let emitted = output.is_some();
            if let Some(output) = output {
                push(&mut rows, &mut buffered_bytes, output)?;
            }
            // Mirrors the resident loop: an unmatched row is finished even
            // when the completion test says otherwise (inner, no matches).
            if complete || !emitted {
                break;
            }
        }
    }

    if rows.is_empty() {
        // Served to the end, or nothing to serve: the grace state is gone
        // once every partition has been read.
        if let Some(grace) = state.grace.as_mut() {
            memory.release(grace.partition_reserved);
            grace.partition_reserved = 0;
        }
        state.build.clear();
        state.clear_batch(memory);
        return Ok(None);
    }
    memory.ensure_transient(
        buffered_bytes.saturating_add(estimated_record_batch_bytes(&rows, column_types.len())),
    )?;
    let columns = rows_to_columns(&rows, column_types)?;
    Ok(Some(RecordBatch::new(rows.len(), columns)?))
}

#[allow(clippy::too_many_arguments)] // resident and spilled probes share row preparation
fn prepare_hash_join_left(
    left: &mut PullOperator,
    left_key: &CompiledExpr,
    key_mode: JoinKeyMode,
    extra_keys: &[(CompiledExpr, CompiledExpr, JoinKeyMode)],
    state: &mut HashJoinState,
    memory: &MemoryTracker,
    discard_unmatched: bool,
) -> Result<bool, ExecError> {
    loop {
        let exhausted = state
            .batch
            .as_ref()
            .is_some_and(|batch| state.row >= batch.row_count());
        if state.batch.is_none() || exhausted {
            state.clear_batch(memory);
            // Batches read ahead of the build come first, in order; their
            // read-ahead reservation is handed back before the probe takes
            // its own, so the bytes are charged once.
            let next = match state.prefetched.pop_front() {
                Some((batch, held)) => {
                    held.release(memory);
                    Some(batch)
                }
                None => left.next_batch(memory)?,
            };
            let Some(batch) = next else {
                memory.release(state.filter_reserved);
                state.filter_reserved = 0;
                return Ok(false);
            };
            let batch_bytes = batch.estimated_bytes();
            memory.reserve(batch_bytes)?;
            state.batch_reserved = Held::reserved(batch_bytes);
            state.batch_row_bytes = batch_bytes / batch.row_count().max(1);
            state.batch = Some(batch);
        }
        let batch = state.batch.as_ref().expect("left batch initialized");
        let row = state.row;
        state.row += 1;
        if !batch.selection().is_selected(row) {
            continue;
        }
        let key_memory = left_key
            .allocation_upper_bound(batch, row)
            .saturating_add(
                extra_keys
                    .iter()
                    .map(|(key, _, _)| key.allocation_upper_bound(batch, row))
                    .fold(0_usize, usize::saturating_add),
            )
            .saturating_mul(12)
            .saturating_add(if extra_keys.is_empty() {
                0
            } else {
                (extra_keys.len() + 1).saturating_mul(size_of::<JoinHashKey>())
            });
        memory.ensure_transient(key_memory)?;
        state.left_key = match normalized_join_key(left_key.evaluate(batch, row)?, key_mode)? {
            Some(primary) => composite_join_key(primary, batch, row, extra_keys, JoinSide::Probe)?,
            None => None,
        };
        // Inner/semi probes with no resident bucket cannot produce a row.
        // Test the complete normalized key before touching projected values:
        // decoding decimal/text payloads for rejected probes dominates sparse
        // joins. Spilled, outer, anti and scalar joins retain their row path.
        if discard_unmatched
            && state
                .left_key
                .as_ref()
                .is_none_or(|key| state.build.get(key).is_none())
        {
            state.left_key = None;
            continue;
        }
        let row_bytes = estimated_batch_row_bytes(batch, row)?;
        memory.ensure_transient(row_bytes.saturating_add(key_memory))?;
        let left_bytes = row_bytes.saturating_sub(size_of::<Vec<Value>>());
        memory.reserve(left_bytes)?;
        state.left_reserved = left_bytes;
        state.left_values = Some(batch_row(batch, row)?);
        state.match_index = 0;
        return Ok(true);
    }
}

pub(super) fn normalized_hash_key(value: Value, collation: Collation) -> Option<Value> {
    (!matches!(value, Value::Null)).then(|| normalized_collation_value(value, collation))
}

/// [`normalized_collation_text`] for a `GROUP BY` key. The equivalence is the
/// same except under `unicode_ci`, where `MySQL`'s grouping trims trailing
/// spaces by character rather than by weight (see
/// [`crate::collation::unicode_ci_group_key`]).
pub(crate) fn normalized_group_text(text: &str, collation: Collation) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    if collation != Collation::Utf8mb4UnicodeCi {
        return normalized_collation_text(text, collation);
    }
    let key = crate::collation::unicode_ci_group_key(text);
    let mut encoded = String::with_capacity(key.len().saturating_mul(2));
    for byte in key {
        encoded.push(char::from(HEX[usize::from(byte >> 4)]));
        encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    encoded
}

/// [`normalized_collation_value`] for a `GROUP BY` key.
pub(super) fn normalized_group_value(value: Value, collation: Collation) -> Value {
    match value {
        Value::Utf8(text) | Value::Enum { label: text, .. } => {
            Value::Utf8(normalized_group_text(&text, collation))
        }
        Value::DecimalAverage(average) => {
            Value::Utf8(normalized_group_text(&average.canonical(), collation))
        }
        value => value,
    }
}

/// [`normalized_hash_key`] for a `GROUP BY` key.
pub(super) fn normalized_group_hash_key(value: Value, collation: Collation) -> Option<Value> {
    (!matches!(value, Value::Null)).then(|| normalized_group_value(value, collation))
}

#[derive(Clone, Debug, Eq, Hash, PartialEq, serde::Deserialize, serde::Serialize)]
pub(super) enum JoinHashKey {
    NegativeInteger(i64),
    NonNegativeInteger(u64),
    MysqlNumber(pintail_types::Float64),
    Scalar(Value),
    /// A text key as its collation weight bytes.
    ///
    /// Comparing these bytewise is comparing the strings under the
    /// collation, which is what the key needs. They used to be hex-encoded
    /// into a `Value::Utf8` and held as a `Scalar`, because a `Value`'s text
    /// has to be valid UTF-8 and weight bytes are not - so every keyed row
    /// paid a second allocation of twice the length, and two character
    /// pushes per weight byte, to satisfy the type rather than the join.
    CollatedText(Vec<u8>),
    /// NULL under a null-safe key, which matches only NULL.
    Null,
    /// Multi-key equality: primary key first, extras in declaration order.
    Composite(Vec<JoinHashKey>),
}

impl JoinHashKey {
    pub(super) fn heap_bytes(&self) -> usize {
        match self {
            Self::Scalar(value) => value.heap_bytes(),
            Self::CollatedText(bytes) => bytes.len(),
            Self::NegativeInteger(_)
            | Self::NonNegativeInteger(_)
            | Self::MysqlNumber(_)
            | Self::Null => 0,
            Self::Composite(parts) => parts
                .iter()
                .map(|part| size_of::<Self>().saturating_add(part.heap_bytes()))
                .fold(0, usize::saturating_add),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum JoinSide {
    Build,
    Probe,
}

/// Extends a primary join key with the extra equality keys, or returns
/// `None` when any component is NULL (the row can never match). Single-key
/// joins pass through untouched, keeping their hash shape identical.
pub(super) fn composite_join_key(
    primary: JoinHashKey,
    batch: &RecordBatch,
    row: usize,
    extra_keys: &[(CompiledExpr, CompiledExpr, JoinKeyMode)],
    side: JoinSide,
) -> Result<Option<JoinHashKey>, ExecError> {
    if extra_keys.is_empty() {
        return Ok(Some(primary));
    }
    let mut parts = Vec::with_capacity(1 + extra_keys.len());
    parts.push(primary);
    for (probe_key, build_key, mode) in extra_keys {
        let expr = match side {
            JoinSide::Probe => probe_key,
            JoinSide::Build => build_key,
        };
        let Some(part) = normalized_join_key(expr.evaluate(batch, row)?, *mode)? else {
            return Ok(None);
        };
        parts.push(part);
    }
    Ok(Some(JoinHashKey::Composite(parts)))
}

pub(super) fn normalized_join_key(
    value: Value,
    mode: JoinKeyMode,
) -> Result<Option<JoinHashKey>, ExecError> {
    if matches!(value, Value::Null) {
        return Ok(mode.null_safe.then_some(JoinHashKey::Null));
    }
    let key = match mode.form {
        // Text keys hold their weight bytes. An ENUM keys as its label,
        // because MySQL compares an ENUM to a string column by string, and
        // a DECIMAL average by its canonical text; anything else under this
        // form is not text and keys as itself.
        KeyForm::CollatedText(collation) => match value {
            Value::Utf8(text) | Value::Enum { label: text, .. } => {
                JoinHashKey::CollatedText(collation_sort_key(&text, collation))
            }
            Value::DecimalAverage(average) => {
                JoinHashKey::CollatedText(collation_sort_key(&average.canonical(), collation))
            }
            value => JoinHashKey::Scalar(value),
        },
        KeyForm::Binary | KeyForm::Boolean => JoinHashKey::Scalar(value),
        KeyForm::Integer => match value {
            Value::Int64(value) if value < 0 => JoinHashKey::NegativeInteger(value),
            Value::Int64(value) => JoinHashKey::NonNegativeInteger(
                u64::try_from(value).expect("nonnegative i64 fits u64"),
            ),
            Value::UInt64(value) => JoinHashKey::NonNegativeInteger(value),
            _ => return Err(ExecError::InvalidExpressionType),
        },
        KeyForm::MysqlNumber => {
            let value = mysql_f64(&value)?;
            let value = if value == 0.0 { 0.0 } else { value };
            if !value.is_finite() {
                return Err(ExecError::InvalidExpressionType);
            }
            JoinHashKey::MysqlNumber(pintail_types::Float64::new(value))
        }
    };
    Ok(Some(key))
}

pub(super) fn normalized_collation_value(value: Value, collation: Collation) -> Value {
    match value {
        Value::Utf8(value) => Value::Utf8(normalized_collation_text(&value, collation)),
        // An ENUM hashes and matches as its label: MySQL compares an ENUM to
        // a string column by string, so `enum_col = varchar_col` keys must
        // collide with the plain-text side.
        Value::Enum { label, .. } => Value::Utf8(normalized_collation_text(&label, collation)),
        Value::DecimalAverage(value) => {
            Value::Utf8(normalized_collation_text(&value.canonical(), collation))
        }
        value => value,
    }
}

/// Text normalization for grouping, hashing, DISTINCT, and set membership.
/// The returned hexadecimal ICU primary sort key compares bytewise in the
/// same order as [`compare_collated_text`], so every hash-based and ordered
/// operator shares one case- and accent-insensitive equivalence relation.
pub(crate) fn normalized_collation_text(text: &str, collation: Collation) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let key = collation_sort_key(text, collation);
    let mut encoded = String::with_capacity(key.len().saturating_mul(2));
    for byte in key {
        encoded.push(char::from(HEX[usize::from(byte >> 4)]));
        encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    encoded
}

/// The collation's weight bytes for `text`.
///
/// These are a sort key: comparing two of them bytewise is comparing the
/// strings under the collation, which is what lets a sort prepare one per
/// row instead of collating inside every comparison.
pub(crate) fn collation_sort_key(text: &str, collation: Collation) -> Vec<u8> {
    // general_ci has its own flat weight table, and crucially its own PAD
    // SPACE rule; running it through the ICU collator would silently answer
    // with the other collation's semantics.
    let mut key = Vec::new();
    match collation {
        Collation::Latin1SwedishCi | Collation::Latin1Bin => {
            key = crate::collation::latin1_sort_key(text, collation == Collation::Latin1Bin);
        }
        Collation::Tis620ThaiCi | Collation::Tis620Bin => {
            key = crate::collation::tis620_sort_key(text, collation == Collation::Tis620Bin);
        }
        Collation::Latin2GeneralCi | Collation::Latin2Bin => {
            key = crate::collation::latin2_sort_key(text, collation == Collation::Latin2Bin);
        }
        Collation::Koi8RGeneralCi | Collation::Koi8RBin => {
            key = crate::collation::koi8r_sort_key(text, collation == Collation::Koi8RBin);
        }
        Collation::Utf8mb4GeneralCi => key = crate::collation::general_ci_sort_key(text),
        Collation::Utf8mb4UnicodeCi => key = crate::collation::unicode_ci_sort_key(text),
        Collation::Utf8mb4Bin => key = crate::collation::bin_sort_key(text),
        Collation::Json => {
            key = crate::json_order::json_sort_key(text)
                .unwrap_or_else(|| crate::collation::bin_sort_key(text));
        }
        Collation::Utf8mb40900AiCi => {
            crate::collation::ai_ci_ascii::append_key(text, &mut key, &collator_ai_ci_key);
        }
        Collation::Utf8mb40900AsCs => MYSQL_AS_CS_COLLATOR.with(|collator| {
            collator
                .write_sort_key_to(text, &mut key)
                .expect("Vec-backed collation keys cannot fail");
        }),
    }
    key
}

/// Compares text under the collation the plan resolved at bind time.
#[must_use]
pub fn compare_collated_text(left: &str, right: &str, collation: Collation) -> std::cmp::Ordering {
    match collation {
        Collation::Latin1SwedishCi | Collation::Latin1Bin => {
            crate::collation::compare_latin1(left, right, collation == Collation::Latin1Bin)
        }
        Collation::Tis620ThaiCi | Collation::Tis620Bin => {
            crate::collation::compare_tis620(left, right, collation == Collation::Tis620Bin)
        }
        Collation::Latin2GeneralCi | Collation::Latin2Bin => {
            crate::collation::compare_latin2(left, right, collation == Collation::Latin2Bin)
        }
        Collation::Koi8RGeneralCi | Collation::Koi8RBin => {
            crate::collation::compare_koi8r(left, right, collation == Collation::Koi8RBin)
        }
        Collation::Utf8mb4GeneralCi => crate::collation::compare_general_ci(left, right),
        Collation::Utf8mb4UnicodeCi => crate::collation::compare_unicode_ci(left, right),
        Collation::Utf8mb4Bin => crate::collation::compare_bin(left, right),
        // Text that is not JSON (possible only through casts and mixed
        // sources) falls back to the byte comparison rather than erroring
        // out of a comparator that cannot return errors.
        Collation::Json => crate::json_order::compare_json_text(left, right)
            .unwrap_or_else(|| crate::collation::compare_bin(left, right)),
        Collation::Utf8mb40900AiCi => {
            MYSQL_DEFAULT_COLLATOR.with(|collator| collator.compare(left, right))
        }
        Collation::Utf8mb40900AsCs => {
            MYSQL_AS_CS_COLLATOR.with(|collator| collator.compare(left, right))
        }
    }
}

thread_local! {
    static MYSQL_DEFAULT_COLLATOR: icu_collator::CollatorBorrowed<'static> = {
        let mut options = icu_collator::options::CollatorOptions::default();
        options.strength = Some(icu_collator::options::Strength::Primary);
        icu_collator::Collator::try_new(icu_collator::CollatorPreferences::default(), options)
            .expect("compiled ICU root collation data is available")
    };
    static MYSQL_AS_CS_COLLATOR: icu_collator::CollatorBorrowed<'static> = {
        let mut options = icu_collator::options::CollatorOptions::default();
        options.strength = Some(icu_collator::options::Strength::Tertiary);
        icu_collator::Collator::try_new(icu_collator::CollatorPreferences::default(), options)
            .expect("compiled ICU root collation data is available")
    };
}

/// A replayable nested-loop side or result. Its resident prefix is replaced
/// by one append-only run as soon as its share of the query budget fills.
struct LoopRows {
    rows: Vec<Vec<Value>>,
    writer: Option<spill::RunWriter>,
    run: Option<spill::ClosedRun>,
    reserved: usize,
}

impl LoopRows {
    fn new() -> Self {
        Self {
            rows: Vec::new(),
            writer: None,
            run: None,
            reserved: 0,
        }
    }

    fn push(&mut self, row: Vec<Value>, memory: &MemoryTracker) -> Result<(), ExecError> {
        let bytes = estimated_row_payload_bytes(&row);
        if self.writer.is_none()
            && (self.reserved + bytes > memory.limit() / 8
                || bytes.saturating_mul(2) > memory.remaining())
        {
            let mut writer = spill::RunWriter::create("pintail-loop-", memory.spill())
                .map_err(|error| ExecError::Source(error.to_string()))?;
            for row in &self.rows {
                write_loop_row(&mut writer, row)?;
            }
            self.rows = Vec::new();
            memory.release(self.reserved);
            self.reserved = 0;
            self.writer = Some(writer);
        }
        if let Some(writer) = &mut self.writer {
            memory.ensure_transient(bytes)?;
            write_loop_row(writer, &row)?;
        } else {
            self.reserved += reserve_vec_elements(&mut self.rows, 1, 0, memory)?;
            memory.reserve(bytes)?;
            self.reserved += bytes;
            self.rows.push(row);
        }
        Ok(())
    }

    fn seal(&mut self) -> Result<(), ExecError> {
        if let Some(writer) = self.writer.take() {
            self.run = Some(
                writer
                    .finish()
                    .map_err(|error| ExecError::Source(error.to_string()))?,
            );
        }
        Ok(())
    }

    fn reader(&self) -> Result<LoopReader<'_>, ExecError> {
        if let Some(run) = &self.run {
            Ok(LoopReader::Disk(
                run.open()
                    .map_err(|error| ExecError::Source(error.to_string()))?,
            ))
        } else {
            Ok(LoopReader::Memory(self.rows.iter()))
        }
    }

    fn finish(
        mut self,
        memory: &MemoryTracker,
        collation: Collation,
    ) -> Result<super::SortedRows, ExecError> {
        self.seal()?;
        if let Some(run) = self.run {
            super::sort::SpilledMerge::new(vec![run], &[], Vec::new(), None, collation, memory)
                .map(super::SortedRows::Spilled)
        } else {
            Ok(super::SortedRows::Memory(super::MaterializedRows {
                rows: self.rows,
                position: 0,
                spilled: None,
                ready: None,
            }))
        }
    }
}

fn write_loop_row(writer: &mut spill::RunWriter, row: &[Value]) -> Result<(), ExecError> {
    let mut encoder = spill::Encoder::new();
    encoder.values(row);
    writer
        .write(&encoder.finish())
        .map_err(|error| ExecError::Source(error.to_string()))
}

enum LoopReader<'a> {
    Memory(std::slice::Iter<'a, Vec<Value>>),
    Disk(spill::RunReader),
}

impl LoopReader<'_> {
    fn next_row(&mut self) -> Result<Option<Vec<Value>>, ExecError> {
        match self {
            Self::Memory(rows) => Ok(rows.next().cloned()),
            Self::Disk(reader) => reader
                .next()
                .map_err(|error| ExecError::Source(error.to_string()))?
                .map(|payload| {
                    spill::Decoder::new(payload)
                        .values()
                        .map_err(ExecError::Source)
                })
                .transpose(),
        }
    }
}

// Keep the candidate ownership and each join kind in one evaluation loop.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(super) fn execute_nested_loop_join(
    left_input: &mut PullOperator,
    right_input: &mut PullOperator,
    left_columns: &[BoundColumn],
    right_columns: &[BoundColumn],
    kind: BoundJoinKind,
    keys: &[(BoundExpr, BoundExpr)],
    ranges: &[RangeKey],
    condition: &BoundExpr,
    provider: &dyn ScanProvider,
    memory: &MemoryTracker,
    collation: Collation,
) -> Result<super::SortedRows, ExecError> {
    let mut columns = left_columns.to_vec();
    columns.extend_from_slice(right_columns);
    let column_types = columns
        .iter()
        .map(|column| column.data_type)
        .collect::<Vec<_>>();
    let loop_keys = LoopKeys::compile(keys, left_columns, right_columns, collation)?;
    // With no equality to bucket by, an inequality narrows the candidates:
    // the right rows sorted once by its right side, searched per left row.
    let mut range_index = match &loop_keys {
        None => RangeIndex::compile(ranges, left_columns, right_columns, collation)?,
        Some(_) => None,
    };
    let mut range_values: Vec<Option<RangeValue>> = Vec::new();
    let mut second_values: Vec<Option<RangeValue>> = Vec::new();
    let mut right_rows = LoopRows::new();
    // Each in-memory right row's key, in row order. A right side that
    // spills is replayed whole instead, so its keys are dropped.
    let mut right_keys: Vec<Option<JoinHashKey>> = Vec::new();
    let mut keys_reserved = 0_usize;
    while let Some(batch) = right_input.next_batch(memory)? {
        for row in batch.selection().selected_rows() {
            right_rows.push(batch_row(&batch, row)?, memory)?;
            if let Some(index) = &mut range_index {
                let value = if right_rows.writer.is_some() {
                    Err(())
                } else {
                    index.domain.value(index.right.evaluate(&batch, row)?)
                };
                if let Ok(value) = value {
                    range_values.push(value);
                    // A second bound whose right side leaves its domain is
                    // given up alone; the sorted side still narrows.
                    let second = match &index.second {
                        Some(second) => {
                            Some(second.domain.value(second.right.evaluate(&batch, row)?))
                        }
                        None => None,
                    };
                    match second {
                        Some(Ok(value)) => second_values.push(value),
                        Some(Err(())) => {
                            index.second = None;
                            second_values = Vec::new();
                        }
                        None => {}
                    }
                } else {
                    range_index = None;
                    range_values = Vec::new();
                    second_values = Vec::new();
                }
            }
            let Some(loop_keys) = &loop_keys else {
                continue;
            };
            if right_rows.writer.is_some() {
                memory.release(keys_reserved);
                keys_reserved = 0;
                right_keys = Vec::new();
                continue;
            }
            let key = LoopKeys::key(&loop_keys.right, &batch, row)?;
            let bytes = std::mem::size_of::<Option<JoinHashKey>>()
                .saturating_add(key.as_ref().map_or(0, JoinHashKey::heap_bytes));
            memory.reserve(bytes)?;
            keys_reserved = keys_reserved.saturating_add(bytes);
            right_keys.push(key);
        }
    }
    right_rows.seal()?;
    if let Some(index) = &mut range_index {
        if right_rows.run.is_some() {
            range_index = None;
        } else {
            // A row whose value is NULL on either bounded side matches no
            // left row, so it is left out of the sorted run.
            let seconded = index.second.is_some();
            let mut sorted = range_values
                .drain(..)
                .enumerate()
                .filter_map(|(row, value)| value.map(|value| (value, row)))
                .filter(|(_, row)| {
                    !seconded || second_values.get(*row).is_some_and(Option::is_some)
                })
                .collect::<Vec<_>>();
            let domain = index.domain;
            sorted.sort_by(|(left, left_row), (right, right_row)| {
                domain.compare(left, right).then(left_row.cmp(right_row))
            });
            // The slots, and the text a value holds outside its slot.
            let mut bytes = sorted.iter().fold(
                sorted.len().saturating_mul(
                    std::mem::size_of::<(RangeValue, usize)>() + std::mem::size_of::<usize>(),
                ),
                |bytes, (value, _)| bytes.saturating_add(value.heap_bytes()),
            );
            if let Some(second) = &mut index.second {
                second.values = sorted
                    .iter()
                    .filter_map(|(_, row)| second_values.get_mut(*row).and_then(Option::take))
                    .collect();
                second.seal();
                bytes = bytes.saturating_add(second.bytes());
            }
            if memory.reserve(bytes).is_ok() {
                keys_reserved = keys_reserved.saturating_add(bytes);
                index.rows = sorted.iter().map(|(_, row)| *row).collect();
                index.sorted = sorted;
            } else {
                // No room for the sorted run: every pair is tested, as it
                // is for a right side that spills.
                range_index = None;
            }
        }
    }
    let mut range_candidates: Vec<usize> = Vec::new();
    let mut range_positions: Vec<usize> = Vec::new();
    // What a join with no hashable key did: left rows whose candidates came
    // from the sorted side, those a second bound narrowed, and pairs tested.
    let (mut searches, mut second_bounds, mut pairs_tested) = (0_u64, 0_u64, 0_u64);
    let buckets = match &loop_keys {
        Some(_) if right_rows.run.is_none() => {
            let mut buckets: HashMap<JoinHashKey, Vec<usize>> = HashMap::new();
            for (index, key) in right_keys.into_iter().enumerate() {
                if let Some(key) = key {
                    buckets.entry(key).or_default().push(index);
                }
            }
            Some(buckets)
        }
        _ => None,
    };
    // A spilled side has no buckets, but the equalities still reject
    // nonmatching pairs before their dependent subqueries are resolved.
    let replay_filter = if right_rows.run.is_some() && loop_keys.is_some() {
        loop_key_filter(keys, &columns, collation)?
    } else {
        None
    };
    let mut output = LoopRows::new();
    // A condition with no subquery reads only the pair's own values, so it
    // compiles once. Cloning, resolving and compiling it for every
    // candidate pair cost far more than testing the pair.
    let fixed = if super::expression_has_subquery(condition) {
        None
    } else {
        Some(CompiledExpr::compile(condition, &columns, collation)?)
    };
    // One memo for the whole join: the ON condition's subqueries are keyed
    // by the (left, right) values they substitute, and a nested loop
    // revisits the same right row once per left row.
    let mut memo = super::memo::DependentMemo::for_expressions(std::iter::once(condition));
    while let Some(left_batch) = left_input.next_batch(memory)? {
        let batch_bytes = left_batch.estimated_bytes();
        memory.reserve(batch_bytes)?;
        for row in left_batch.selection().selected_rows() {
            let left = batch_row(&left_batch, row)?;
            let left_bytes = estimated_row_payload_bytes(&left);
            memory.reserve(left_bytes)?;
            memory.check_interruption()?;
            let mut matches = 0_usize;
            // With buckets, only the right rows sharing this row's key are
            // candidates, and a NULL key reaches none; without, every row.
            let bucket = match (&loop_keys, &buckets) {
                (Some(loop_keys), Some(buckets)) => Some(
                    LoopKeys::key(&loop_keys.left, &left_batch, row)?
                        .and_then(|key| buckets.get(&key))
                        .map_or(&[][..], Vec::as_slice),
                ),
                (None, None) => match &range_index {
                    Some(index) => {
                        // One match decides a semi or anti join, so any order
                        // will do; every other kind emits pairs in the right
                        // input's order, so its candidates are put back in it.
                        let any_order = matches!(kind, BoundJoinKind::Semi | BoundJoinKind::Anti);
                        match index.reach(&left_batch, row, &mut range_positions)? {
                            RangeReach::Unknown => None,
                            RangeReach::Span(lo, hi) if any_order => {
                                Some(index.rows.get(lo..hi).unwrap_or(&[]))
                            }
                            RangeReach::Span(lo, hi) => {
                                range_candidates.clear();
                                if let Some(span) = index.rows.get(lo..hi) {
                                    range_candidates.extend_from_slice(span);
                                    range_candidates.sort_unstable();
                                }
                                Some(range_candidates.as_slice())
                            }
                            RangeReach::Positions => {
                                second_bounds += 1;
                                range_candidates.clear();
                                range_candidates.extend(
                                    range_positions
                                        .iter()
                                        .filter_map(|position| index.rows.get(*position)),
                                );
                                if !any_order {
                                    range_candidates.sort_unstable();
                                }
                                Some(range_candidates.as_slice())
                            }
                        }
                    }
                    None => None,
                },
                _ => None,
            };
            if loop_keys.is_none() && bucket.is_some() {
                searches += 1;
            }
            let mut replay = match bucket {
                Some(_) => None,
                None => Some(right_rows.reader()?),
            };
            let mut position = 0_usize;
            loop {
                let right = match (bucket, &mut replay) {
                    (Some(bucket), _) => {
                        let Some(index) = bucket.get(position) else {
                            break;
                        };
                        position += 1;
                        right_rows.rows[*index].clone()
                    }
                    (None, Some(replay)) => {
                        let Some(right) = replay.next_row()? else {
                            break;
                        };
                        right
                    }
                    (None, None) => unreachable!("an unbucketed row replays the right side"),
                };
                pairs_tested += 1;
                memory.ensure_transient(
                    estimated_row_payload_bytes(&left)
                        .saturating_add(estimated_row_payload_bytes(&right)),
                )?;
                let right_bytes = estimated_row_payload_bytes(&right);
                let candidate_bytes = left_bytes.saturating_add(right_bytes);
                memory.reserve(right_bytes.saturating_add(candidate_bytes))?;
                let mut candidate = left.clone();
                candidate.extend(right.iter().cloned());
                let candidate_batch_bytes = estimated_record_batch_bytes(
                    std::slice::from_ref(&candidate),
                    column_types.len(),
                );
                memory.reserve(candidate_batch_bytes)?;
                let vectors = rows_to_columns(std::slice::from_ref(&candidate), &column_types)?;
                let batch = RecordBatch::new(1, vectors)?;
                let possible = match &replay_filter {
                    Some(filter) => predicate_truth(&filter.evaluate(&batch, 0)?)?,
                    None => true,
                };
                let accepted = if !possible {
                    false
                } else if let Some(fixed) = &fixed {
                    predicate_truth(&fixed.evaluate(&batch, 0)?)?
                } else {
                    let mut predicate = super::hollow_clone(condition);
                    let context = super::DependentRow {
                        batch: &batch,
                        row: 0,
                        columns: &columns,
                        provider,
                        memory,
                        collation,
                        // A subquery correlated to the left side alone asks
                        // the same of every pair of one left row, and of
                        // every left row of the batch in one execution.
                        ahead: std::slice::from_ref(&left_batch),
                    };
                    if memory.remaining() < memory.limit() / 2 {
                        super::record_dependent_memo(memo.finish(memory));
                        memo =
                            super::memo::DependentMemo::for_expressions(std::iter::once(condition));
                    }
                    memo.begin_row();
                    resolve_dependent_expr_subqueries(&mut predicate, &context, &mut memo)?;
                    let predicate = CompiledExpr::compile(&predicate, &columns, collation)?;
                    predicate_truth(&predicate.evaluate(&batch, 0)?)?
                };
                drop(batch);
                drop(right);
                memory.release(
                    right_bytes
                        .saturating_add(candidate_bytes)
                        .saturating_add(candidate_batch_bytes),
                );
                if !accepted {
                    continue;
                }
                matches = matches.saturating_add(1);
                match kind {
                    BoundJoinKind::Inner | BoundJoinKind::Left => {
                        output.push(candidate, memory)?;
                    }
                    BoundJoinKind::Scalar => {
                        if matches > 1 {
                            return Err(ExecError::ScalarSubqueryRows { rows: matches });
                        }
                        output.push(candidate, memory)?;
                    }
                    // One match decides both: the row is kept by a semi join and
                    // dropped by an anti join, whatever else would match.
                    BoundJoinKind::Semi | BoundJoinKind::Anti => break,
                    BoundJoinKind::Cross => {
                        return Err(ExecError::InvalidPhysicalPlan(
                            "nested-loop ON evaluation cannot represent a cross join",
                        ));
                    }
                }
            }
            match kind {
                BoundJoinKind::Left | BoundJoinKind::Scalar if matches == 0 => {
                    let mut row = left.clone();
                    row.extend(std::iter::repeat_n(Value::Null, right_columns.len()));
                    output.push(row, memory)?;
                }
                BoundJoinKind::Semi if matches > 0 => {
                    output.push(left.clone(), memory)?;
                }
                BoundJoinKind::Anti if matches == 0 => {
                    output.push(left.clone(), memory)?;
                }
                BoundJoinKind::Inner
                | BoundJoinKind::Left
                | BoundJoinKind::Scalar
                | BoundJoinKind::Semi
                | BoundJoinKind::Anti => {}
                BoundJoinKind::Cross => unreachable!("cross joins return above"),
            }
            drop(left);
            memory.release(left_bytes);
        }
        memory.release(batch_bytes);
    }
    super::record_dependent_memo(memo.finish(memory));
    if loop_keys.is_none() {
        crate::counters::count(|counters| {
            counters.range_join_searches = counters.range_join_searches.saturating_add(searches);
            counters.range_join_second_bounds = counters
                .range_join_second_bounds
                .saturating_add(second_bounds);
            counters.range_join_pairs_tested = counters
                .range_join_pairs_tested
                .saturating_add(pairs_tested);
        });
    }
    let retained = right_rows.reserved;
    drop(buckets);
    drop(right_rows);
    memory.release(retained.saturating_add(keys_reserved));
    output.finish(memory, collation)
}

/// The bucket equalities as a predicate over a replayed pair. A spill
/// gives up the in-memory index, not the fact that unequal keys cannot
/// match. Compile once, with the original comparison types and collations.
fn loop_key_filter(
    keys: &[(BoundExpr, BoundExpr)],
    columns: &[BoundColumn],
    collation: Collation,
) -> Result<Option<CompiledExpr>, ExecError> {
    let binary = |op, left: BoundExpr, right: BoundExpr| BoundExpr {
        nullable: left.nullable || right.nullable,
        data_type: Some(DataType::Boolean),
        kind: pintail_sql::BoundExprKind::Binary {
            op,
            left: Box::new(left),
            right: Box::new(right),
        },
    };
    let equalities = keys
        .iter()
        .map(|(left, right)| binary(pintail_sql::BinaryOp::Equal, left.clone(), right.clone()));
    pintail_sql::join_all(equalities, &|left, right| {
        binary(pintail_sql::BinaryOp::And, left, right)
    })
    .map(|expression| CompiledExpr::compile(&expression, columns, collation))
    .transpose()
}

/// The compiled equality keys a dependent join buckets its right input by,
/// each side with the key mode its pair hashes under - the same
/// normalization a hash join applies, so two values the equality calls equal
/// land in one bucket.
struct LoopKeys {
    left: Vec<(CompiledExpr, JoinKeyMode)>,
    right: Vec<(CompiledExpr, JoinKeyMode)>,
}

/// One inequality of a join condition, `left op right`, with `op` one of
/// `<`, `<=`, `>`, `>=`: the left input's expression on the left.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RangeKey {
    /// The left input's side.
    pub left: BoundExpr,
    /// How the left side compares to the right.
    pub op: pintail_sql::BinaryOp,
    /// The right input's side.
    pub right: BoundExpr,
    /// The domain the two sides order in.
    pub domain: RangeDomain,
}

/// How a join condition's inequality compares its sides, which decides the
/// domains it can be searched in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RangeComparison {
    /// The general comparison: text under this collation, or under the
    /// execution's own where the comparison names none.
    General(Option<Collation>),
    /// The exact comparison of decimals and integers.
    ExactDecimal,
}

/// A domain two sides of an inequality order the same way in as they do
/// under SQL comparison, so the right side can be sorted once and searched
/// per left row. A value that does not read in its domain - a date-time of
/// another width, a decimal past the domain's digits, a number where text
/// was declared - is never ordered: the join tests every pair instead.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RangeDomain {
    /// Integers with integers.
    Integer,
    /// Doubles with doubles.
    Float,
    /// Dates with dates, or date-times of one precision with each other:
    /// canonical text of this many bytes, which orders as time does.
    Calendar {
        /// Bytes of the canonical text.
        width: u8,
    },
    /// Decimals with decimals or integers under the exact comparison, as
    /// whole units of this many fraction digits.
    Decimal {
        /// Fraction digits of a unit.
        scale: u8,
    },
    /// Text with text under the collation the comparison resolved; `None`
    /// until the execution settles it as its own.
    Text(Option<Collation>),
}

impl RangeDomain {
    pub(super) fn of(
        left: Option<DataType>,
        right: Option<DataType>,
        comparison: RangeComparison,
    ) -> Option<Self> {
        let integer = |data_type| {
            matches!(
                data_type,
                Some(
                    DataType::Int8
                        | DataType::Int16
                        | DataType::Int32
                        | DataType::Int64
                        | DataType::UInt8
                        | DataType::UInt16
                        | DataType::UInt32
                        | DataType::UInt64
                        | DataType::Year
                )
            )
        };
        let float = |data_type| matches!(data_type, Some(DataType::Float32 | DataType::Float64));
        let collation = match comparison {
            RangeComparison::ExactDecimal => {
                let scale = |data_type| match data_type {
                    Some(DataType::Decimal { scale, .. }) => Some(scale),
                    _ if integer(data_type) => Some(0),
                    _ => None,
                };
                return Some(Self::Decimal {
                    scale: scale(left)?.max(scale(right)?),
                });
            }
            RangeComparison::General(collation) => collation,
        };
        match (left, right) {
            _ if integer(left) && integer(right) => Some(Self::Integer),
            _ if float(left) && float(right) => Some(Self::Float),
            (Some(DataType::Date32), Some(DataType::Date32)) => Some(Self::Calendar { width: 10 }),
            (
                Some(DataType::DateTime64 { fsp: left }),
                Some(DataType::DateTime64 { fsp: right }),
            ) if left == right && left <= 6 => Some(Self::Calendar {
                width: if left == 0 { 19 } else { 20 + left },
            }),
            // JSON text orders by its values, which is not an order two
            // arbitrary texts are guaranteed to share.
            (Some(DataType::Utf8), Some(DataType::Utf8)) if collation != Some(Collation::Json) => {
                Some(Self::Text(collation))
            }
            _ => None,
        }
    }

    /// The domain two inequalities over one sorted side are both read in:
    /// their own when they agree, the finer unit when both are decimal.
    fn joined(self, other: Self) -> Option<Self> {
        match (self, other) {
            (Self::Decimal { scale: left }, Self::Decimal { scale: right }) => {
                Some(Self::Decimal {
                    scale: left.max(right),
                })
            }
            _ if self == other => Some(self),
            _ => None,
        }
    }

    /// This domain for an execution under `collation`: text whose
    /// comparison named no collation orders under the execution's, as the
    /// compiled comparison does. `None` where that order is JSON's.
    fn settled(self, collation: Collation) -> Option<Self> {
        match self {
            Self::Text(None) if collation == Collation::Json => None,
            Self::Text(None) => Some(Self::Text(Some(collation))),
            other => Some(other),
        }
    }

    /// The value in this domain; `None` for NULL, which no inequality
    /// accepts. A value the domain does not read is an error the caller
    /// answers by not narrowing.
    fn value(self, value: Value) -> Result<Option<RangeValue>, ()> {
        Ok(Some(match (self, value) {
            (_, Value::Null) => return Ok(None),
            (Self::Integer, Value::Int64(number)) => RangeValue::Integer(i128::from(number)),
            (Self::Integer, Value::UInt64(number)) => RangeValue::Integer(i128::from(number)),
            // Adding zero turns a negative zero into the zero it equals.
            (Self::Float, Value::Float64(number)) => RangeValue::Float(number.get() + 0.0),
            (Self::Calendar { width }, Value::Utf8(text))
                if is_calendar_text(&text, usize::from(width)) =>
            {
                RangeValue::Text(text)
            }
            (Self::Decimal { scale }, Value::Int64(number)) => RangeValue::Integer(
                10_i128
                    .checked_pow(u32::from(scale))
                    .and_then(|unit| unit.checked_mul(i128::from(number)))
                    .ok_or(())?,
            ),
            (Self::Decimal { scale }, Value::UInt64(number)) => RangeValue::Integer(
                10_i128
                    .checked_pow(u32::from(scale))
                    .and_then(|unit| unit.checked_mul(i128::from(number)))
                    .ok_or(())?,
            ),
            (Self::Decimal { scale }, Value::Utf8(text)) => {
                RangeValue::Integer(pintail_types::parse_decimal_scaled(&text, scale).ok_or(())?)
            }
            (Self::Text(_), Value::Utf8(text)) => RangeValue::Text(text),
            _ => return Err(()),
        }))
    }

    /// Orders two values of this domain as the comparison orders them.
    fn compare(self, left: &RangeValue, right: &RangeValue) -> Ordering {
        match (left, right) {
            (RangeValue::Integer(left), RangeValue::Integer(right)) => left.cmp(right),
            (RangeValue::Float(left), RangeValue::Float(right)) => left.total_cmp(right),
            (RangeValue::Text(left), RangeValue::Text(right)) => match self {
                Self::Text(Some(collation)) => compare_collated_text(left, right, collation),
                _ => left.cmp(right),
            },
            _ => Ordering::Equal,
        }
    }
}

/// Whether `text` is a canonical date (`YYYY-MM-DD`, 10 bytes) or date-time
/// (`YYYY-MM-DD HH:MM:SS[.f...]`) of exactly `width` bytes: digits around
/// fixed punctuation, so two such texts order bytewise as their instants.
fn is_calendar_text(text: &str, width: usize) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == width
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => *byte == b'-',
            10 => *byte == b' ',
            13 | 16 => *byte == b':',
            19 => *byte == b'.',
            _ => byte.is_ascii_digit(),
        })
}

/// A value of a [`RangeDomain`], ordered by [`RangeDomain::compare`].
#[derive(Clone, Debug)]
enum RangeValue {
    Integer(i128),
    Float(f64),
    Text(String),
}

impl RangeValue {
    /// Bytes held outside the value's own slot.
    fn heap_bytes(&self) -> usize {
        match self {
            Self::Text(text) => text.capacity(),
            Self::Integer(_) | Self::Float(_) => 0,
        }
    }
}

/// An inequality over a second right-side expression, `left op right`: the
/// rows the sorted side's own bounds reach are narrowed to those it accepts
/// without visiting the rest. A tree over the sorted rows keeps the
/// position of each stretch's extreme value - the greatest where the left
/// value must lie below, the least where it must lie above - so a stretch
/// whose extreme the left value does not pass is skipped whole.
struct SecondBound {
    domain: RangeDomain,
    op: pintail_sql::BinaryOp,
    left: CompiledExpr,
    right: CompiledExpr,
    /// The right side's value at each sorted position.
    values: Vec<RangeValue>,
    /// A complete binary tree over the sorted positions, leaves after
    /// `leaves - 1` internal nodes: the position of the extreme value
    /// beneath each node, `usize::MAX` beneath none.
    tree: Vec<usize>,
    leaves: usize,
}

impl SecondBound {
    /// Whether the value this bound prefers of two positions is `first`'s.
    fn prefers(&self, first: usize, second: usize) -> bool {
        use pintail_sql::BinaryOp;
        let order = self
            .domain
            .compare(&self.values[first], &self.values[second]);
        match self.op {
            // left below right: the greatest right value decides a stretch.
            BinaryOp::Less | BinaryOp::LessOrEqual => order != Ordering::Less,
            _ => order != Ordering::Greater,
        }
    }

    /// Whether `left op` the value at `position` holds.
    fn accepts(&self, value: &RangeValue, position: usize) -> bool {
        use pintail_sql::BinaryOp;
        let order = self.domain.compare(value, &self.values[position]);
        match self.op {
            BinaryOp::Less => order == Ordering::Less,
            BinaryOp::LessOrEqual => order != Ordering::Greater,
            BinaryOp::Greater => order == Ordering::Greater,
            BinaryOp::GreaterOrEqual => order != Ordering::Less,
            _ => true,
        }
    }

    /// Builds the tree once `values` holds every sorted position's value.
    fn seal(&mut self) {
        self.leaves = self.values.len().next_power_of_two().max(1);
        self.tree = vec![usize::MAX; self.leaves * 2 - 1];
        for position in 0..self.values.len() {
            self.tree[self.leaves - 1 + position] = position;
        }
        for node in (0..self.leaves - 1).rev() {
            let (first, second) = (self.tree[node * 2 + 1], self.tree[node * 2 + 2]);
            let extreme = match (first, second) {
                (usize::MAX, other) | (other, usize::MAX) => other,
                (first, second) if self.prefers(first, second) => first,
                (_, second) => second,
            };
            self.tree[node] = extreme;
        }
    }

    /// Bytes the tree and the values hold.
    fn bytes(&self) -> usize {
        self.tree
            .len()
            .saturating_mul(size_of::<usize>())
            .saturating_add(self.values.len().saturating_mul(size_of::<RangeValue>()))
            .saturating_add(self.values.iter().map(RangeValue::heap_bytes).sum())
    }

    /// Appends to `out` the sorted positions within `low..high` whose value
    /// `value` accepts.
    fn collect(&self, value: &RangeValue, low: usize, high: usize, out: &mut Vec<usize>) {
        // (node, the positions it spans)
        let mut pending = vec![(0_usize, 0_usize, self.leaves)];
        while let Some((node, start, end)) = pending.pop() {
            if start >= high || end <= low {
                continue;
            }
            let extreme = self.tree[node];
            if extreme == usize::MAX || !self.accepts(value, extreme) {
                continue;
            }
            if end - start == 1 {
                out.push(start);
                continue;
            }
            let middle = start + (end - start) / 2;
            pending.push((node * 2 + 2, middle, end));
            pending.push((node * 2 + 1, start, middle));
        }
    }
}

/// What a left row's bounds leave of the sorted right input.
enum RangeReach {
    /// A bound's value is not one its domain reads: every pair is tested.
    Unknown,
    /// The sorted positions `low..high`.
    Span(usize, usize),
    /// The sorted positions listed, a second bound having narrowed a span.
    Positions,
}

/// The right input sorted by one range key's right side, and the bounds of
/// that key the left rows are searched with.
struct RangeIndex {
    domain: RangeDomain,
    /// `(op, left side)` for each inequality over the sorted right side.
    bounds: Vec<(pintail_sql::BinaryOp, CompiledExpr)>,
    right: CompiledExpr,
    /// `(value, right row)` in value order; NULL values are left out.
    sorted: Vec<(RangeValue, usize)>,
    /// The right rows of `sorted`, in the same order: a semi or anti join
    /// needs only one match, so it reads a span of these in place rather
    /// than copying the span and sorting it back into input order.
    rows: Vec<usize>,
    /// An inequality over another right-side expression, when there is one.
    second: Option<Box<SecondBound>>,
}

impl RangeIndex {
    fn compile(
        ranges: &[RangeKey],
        left_columns: &[BoundColumn],
        right_columns: &[BoundColumn],
        collation: Collation,
    ) -> Result<Option<Self>, ExecError> {
        let Some(first) = ranges.first() else {
            return Ok(None);
        };
        // Every inequality over the first one's right side that shares its
        // domain bounds the sorted side.
        let Some(mut domain) = first.domain.settled(collation) else {
            return Ok(None);
        };
        let settled = |range: &RangeKey| range.domain.settled(collation);
        for range in ranges.iter().filter(|range| range.right == first.right) {
            domain = settled(range)
                .and_then(|other| domain.joined(other))
                .unwrap_or(domain);
        }
        let mut bounds = Vec::new();
        for range in ranges.iter().filter(|range| range.right == first.right) {
            if settled(range).and_then(|other| domain.joined(other)) != Some(domain) {
                continue;
            }
            bounds.push((
                range.op,
                CompiledExpr::compile(&range.left, left_columns, collation)?,
            ));
        }
        if bounds.is_empty() {
            return Ok(None);
        }
        let second = ranges
            .iter()
            .filter(|range| range.right != first.right)
            .find_map(|range| settled(range).map(|domain| (range, domain)))
            .map(|(range, domain)| {
                Ok::<_, ExecError>(Box::new(SecondBound {
                    domain,
                    op: range.op,
                    left: CompiledExpr::compile(&range.left, left_columns, collation)?,
                    right: CompiledExpr::compile(&range.right, right_columns, collation)?,
                    values: Vec::new(),
                    tree: Vec::new(),
                    leaves: 0,
                }))
            })
            .transpose()?;
        Ok(Some(Self {
            domain,
            bounds,
            right: CompiledExpr::compile(&first.right, right_columns, collation)?,
            sorted: Vec::new(),
            rows: Vec::new(),
            second,
        }))
    }

    /// The span of `sorted` (and `rows`) the left row's bounds reach; an
    /// empty span for a NULL bound, `None` when a bound falls outside the
    /// domain and the row must test every pair.
    fn span(&self, batch: &RecordBatch, row: usize) -> Result<Option<(usize, usize)>, ExecError> {
        use pintail_sql::BinaryOp;
        let (mut lo, mut hi) = (0, self.sorted.len());
        for (op, left) in &self.bounds {
            let Ok(value) = self.domain.value(left.evaluate(batch, row)?) else {
                return Ok(None);
            };
            let Some(value) = value else {
                return Ok(Some((0, 0)));
            };
            let position = |strict: bool| {
                self.sorted.partition_point(|(right, _)| {
                    let order = self.domain.compare(right, &value);
                    order == Ordering::Less || (!strict && order == Ordering::Equal)
                })
            };
            match op {
                // value < right: past every right value at or below it.
                BinaryOp::Less => lo = lo.max(position(false)),
                BinaryOp::LessOrEqual => lo = lo.max(position(true)),
                // value > right: before the first right value at or above it.
                BinaryOp::Greater => hi = hi.min(position(true)),
                BinaryOp::GreaterOrEqual => hi = hi.min(position(false)),
                _ => return Ok(None),
            }
        }
        Ok(Some((lo, hi.max(lo))))
    }

    /// What the left row's bounds leave of the sorted side. Where a second
    /// bound narrows the span, the sorted positions it keeps are written to
    /// `positions`.
    fn reach(
        &self,
        batch: &RecordBatch,
        row: usize,
        positions: &mut Vec<usize>,
    ) -> Result<RangeReach, ExecError> {
        let Some((low, high)) = self.span(batch, row)? else {
            return Ok(RangeReach::Unknown);
        };
        let Some(second) = &self.second else {
            return Ok(RangeReach::Span(low, high));
        };
        match second.domain.value(second.left.evaluate(batch, row)?) {
            // Not a value the second domain reads: the span stands.
            Err(()) => Ok(RangeReach::Span(low, high)),
            // NULL is on neither side of the second inequality.
            Ok(None) => Ok(RangeReach::Span(low, low)),
            Ok(Some(value)) => {
                positions.clear();
                second.collect(&value, low, high, positions);
                Ok(RangeReach::Positions)
            }
        }
    }
}

/// The right side of a join's inequalities sorted once, to count the right
/// rows each left row's bounds reach instead of pairing it with them.
pub(super) struct RangeCounter {
    index: RangeIndex,
}

impl RangeCounter {
    /// `None` unless every inequality bounds the one right side in a
    /// domain that orders as SQL compares: the count is then exactly the
    /// span the bounds leave.
    pub(super) fn compile(
        ranges: &[RangeKey],
        left_columns: &[BoundColumn],
        right_columns: &[BoundColumn],
        collation: Collation,
    ) -> Result<Option<Self>, ExecError> {
        Ok(
            RangeIndex::compile(ranges, left_columns, right_columns, collation)?
                .filter(|index| index.bounds.len() == ranges.len() && index.second.is_none())
                .map(|index| Self { index }),
        )
    }

    /// Takes one right row: the bytes its value holds outside the sorted
    /// run's own slots, or `None` when its value is not one the domain
    /// reads, which no count here answers for.
    pub(super) fn push(
        &mut self,
        batch: &RecordBatch,
        row: usize,
    ) -> Result<Option<usize>, ExecError> {
        match self
            .index
            .domain
            .value(self.index.right.evaluate(batch, row)?)
        {
            Ok(Some(value)) => {
                let bytes = value.heap_bytes();
                self.index.sorted.push((value, 0));
                Ok(Some(bytes))
            }
            // NULL is on neither side of any inequality.
            Ok(None) => Ok(Some(0)),
            Err(()) => Ok(None),
        }
    }

    /// Orders the rows taken; no row is taken after it.
    pub(super) fn seal(&mut self) {
        let domain = self.index.domain;
        self.index
            .sorted
            .sort_by(|left, right| domain.compare(&left.0, &right.0));
    }

    /// Right rows taken so far.
    pub(super) fn len(&self) -> usize {
        self.index.sorted.len()
    }

    /// The bytes the sorted run's slots take, spare ones included.
    pub(super) fn slot_bytes(&self) -> usize {
        self.index
            .sorted
            .capacity()
            .saturating_mul(size_of::<(RangeValue, usize)>())
    }

    /// The right rows the left row's bounds reach, or `None` when a bound
    /// is not one the domain reads.
    pub(super) fn count(&self, batch: &RecordBatch, row: usize) -> Result<Option<u64>, ExecError> {
        Ok(self
            .index
            .span(batch, row)?
            .map(|(low, high)| (high - low) as u64))
    }
}

impl LoopKeys {
    /// `None` when there are no keys, or a pair has no hashable mode - the
    /// join then tests every pair, which is always correct.
    fn compile(
        keys: &[(BoundExpr, BoundExpr)],
        left_columns: &[BoundColumn],
        right_columns: &[BoundColumn],
        collation: Collation,
    ) -> Result<Option<Self>, ExecError> {
        if keys.is_empty() {
            return Ok(None);
        }
        let mut left = Vec::with_capacity(keys.len());
        let mut right = Vec::with_capacity(keys.len());
        for (left_key, right_key) in keys {
            let Some(mode) = super::hash_join_key_mode(
                left_key.data_type,
                right_key.data_type,
                super::pair_key_collation(left_key, right_key, collation),
            ) else {
                return Ok(None);
            };
            left.push((
                CompiledExpr::compile(left_key, left_columns, collation)?,
                mode,
            ));
            right.push((
                CompiledExpr::compile(right_key, right_columns, collation)?,
                mode,
            ));
        }
        Ok(Some(Self { left, right }))
    }

    /// One side's key for a row, or `None` when any part is NULL: an
    /// equality with NULL is never true, so such a row meets no candidate.
    fn key(
        side: &[(CompiledExpr, JoinKeyMode)],
        batch: &RecordBatch,
        row: usize,
    ) -> Result<Option<JoinHashKey>, ExecError> {
        let mut parts = Vec::with_capacity(side.len());
        for (expr, mode) in side {
            let Some(part) = normalized_join_key(expr.evaluate(batch, row)?, *mode)? else {
                return Ok(None);
            };
            parts.push(part);
        }
        Ok(Some(JoinHashKey::Composite(parts)))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::{HashJoinState, Held, MemoryTracker, PartitionedBuild, RecordBatch};

    /// Everything a probe holds comes back when the plan stops early.
    ///
    /// The release sites all sit on the path the probe reaches by running
    /// out of rows. A `LIMIT` that has its rows stops pulling before any
    /// of them, and what stayed charged narrowed the ceiling for every
    /// operator above for the rest of the query.
    #[test]
    fn a_probe_that_is_never_drained_hands_its_reservations_back() {
        let memory = MemoryTracker::new(usize::MAX);
        let baseline = memory.used();
        let mut state = HashJoinState {
            build: PartitionedBuild::with_partitions(1),
            grace: None,
            key_bounds: None,
            batch: None,
            batch_reserved: Held::default(),
            batch_row_bytes: 0,
            row: 0,
            match_index: 0,
            left_values: None,
            left_key: None,
            left_reserved: 0,
            prefetched: VecDeque::new(),
            ready: VecDeque::new(),
            probe_batches: 0,
            input_done: false,
            input_failed: None,
            narrowed: 0,
            filter_reserved: 0,
            build_reserved: 0,
        };
        // What a probe stopped under a LIMIT is holding: the resident build
        // itself - the largest of these - the build-side key filter, the
        // batch it was reading, the row it had unpacked, and the batches
        // read ahead of the build.
        for (bytes, field) in [(65536_usize, 3_u8), (4096, 0), (2048, 1), (1024, 2)] {
            memory.reserve(bytes).expect("reserve");
            match field {
                0 => state.filter_reserved = bytes,
                1 => state.batch_reserved = Held::reserved(bytes),
                3 => state.build_reserved = bytes,
                _ => state.left_reserved = bytes,
            }
        }
        memory.reserve(512).expect("reserve");
        state.prefetched.push_back((
            RecordBatch::new(0, Vec::new()).expect("batch"),
            Held::reserved(512),
        ));
        assert!(memory.used() > baseline, "the state is holding something");
        state.release_all(&memory);
        assert_eq!(
            memory.used(),
            baseline,
            "a probe that is never drained still squares its account"
        );
    }

    /// A build that spilled holds its partitions instead of a resident map,
    /// and that holding is the operator's, not the partition writer's.
    #[test]
    fn a_spilled_build_hands_its_partitions_back_too() {
        use super::GraceJoin;
        let memory = MemoryTracker::new(usize::MAX);
        let baseline = memory.used();
        let mut grace = GraceJoin::create();
        memory.reserve(32768).expect("reserve");
        grace.partition_reserved = 32768;
        let mut state = HashJoinState {
            build: PartitionedBuild::with_partitions(1),
            grace: Some(grace),
            key_bounds: None,
            batch: None,
            batch_reserved: Held::default(),
            batch_row_bytes: 0,
            row: 0,
            match_index: 0,
            left_values: None,
            left_key: None,
            left_reserved: 0,
            prefetched: VecDeque::new(),
            ready: VecDeque::new(),
            probe_batches: 0,
            input_done: false,
            input_failed: None,
            narrowed: 0,
            filter_reserved: 0,
            build_reserved: 0,
        };
        assert!(memory.used() > baseline, "the partitions are charged");
        state.release_all(&memory);
        assert_eq!(
            memory.used(),
            baseline,
            "the partitions are released with the rest of the state"
        );
    }

    use crate::collation::Collation;

    /// A build that goes to partitions, whether it is refused by the budget
    /// or passes its share, gives back what it took and no more: what is
    /// charged for others beside it stays.
    #[test]
    fn a_build_that_spills_gives_back_what_it_took_and_no_more() {
        use super::{GRACE_PARTITIONS, JoinKeyMode, KeyForm, PullOperator, next_hash_join_batch};
        use crate::expression::CompiledExpr;
        use pintail_sql::BoundJoinKind;
        use pintail_types::{DataType, Value};

        const OTHERS: usize = 700_000;
        // Text keys, so that the build takes the general path.
        let rows = |count: u64, width: usize| PullOperator::Rows {
            rows: (0..count)
                .map(|id| vec![Value::Utf8(format!("{id}{}", "x".repeat(width)))])
                .collect(),
            cursor: 0,
            column_types: vec![DataType::Utf8],
        };
        let mode = JoinKeyMode {
            form: KeyForm::CollatedText(Collation::default()),
            null_safe: false,
        };
        let key = CompiledExpr::Column(0);
        // Refused before the table holds a row, and spilled once it holds
        // them all.
        for limit in [4 << 20, 5 << 20, 6 << 20, 8 << 20, 64 << 20] {
            let memory = MemoryTracker::new(limit);
            memory.reserve(OTHERS).expect("room");
            let mut state = super::build_hash_join_state(
                &mut rows(12_000, 100),
                &key,
                mode,
                &[],
                0,
                &memory,
                Collation::default(),
            )
            .expect("builds");
            let spilled = state.grace.is_some();
            assert_eq!(spilled, limit < 64 << 20, "under {limit} bytes");
            let buffers = state
                .grace
                .as_ref()
                .map_or(0, super::GraceJoin::buffers_charged);
            assert!(buffers <= GRACE_PARTITIONS * super::GRACE_BUFFER);
            assert_eq!(
                memory.used(),
                OTHERS + buffers + state.build_reserved,
                "under {limit} bytes"
            );
            if spilled {
                assert!(
                    state
                        .build
                        .partitions
                        .iter()
                        .all(|partition| partition.capacity() == 0),
                    "the table it was before is freed under {limit} bytes"
                );
                // The least and the greatest key are all it still holds.
                assert!(state.build_reserved < 1_024, "{}", state.build_reserved);
            }
            let mut left = rows(12_000, 100);
            let mut joined = 0;
            while let Some(batch) = next_hash_join_batch(
                &mut left,
                BoundJoinKind::Inner,
                &key,
                mode,
                &[],
                1,
                &[DataType::Utf8, DataType::Utf8],
                None,
                &[],
                None,
                &mut state,
                &memory,
            )
            .expect("joins")
            {
                joined += batch.visible_row_count();
                assert!(memory.used() >= OTHERS, "under {limit} bytes");
            }
            assert_eq!(joined, 12_000, "under {limit} bytes");
            state.finish(&memory);
            assert_eq!(memory.used(), OTHERS, "under {limit} bytes");
        }
    }

    /// Read no further than any batch, a partitioned join gives back the
    /// buffers of its runs, the partition it serves and the rows a partition
    /// of one key keeps: all of it, and once.
    #[test]
    fn a_partitioned_join_stopped_early_gives_back_all_it_took() {
        use super::{JoinKeyMode, KeyForm, PullOperator, next_hash_join_batch};
        use crate::expression::CompiledExpr;
        use pintail_sql::BoundJoinKind;
        use pintail_types::{DataType, Value};

        const OTHERS: usize = 700_000;
        const LIMIT: usize = 6 << 20;
        let text = |id: u64| Value::Utf8(format!("{id}{}", "x".repeat(100)));
        let rows = |rows: Vec<Value>| PullOperator::Rows {
            rows: rows.into_iter().map(|value| vec![value]).collect(),
            cursor: 0,
            column_types: vec![DataType::Utf8],
        };
        let mode = JoinKeyMode {
            form: KeyForm::CollatedText(Collation::default()),
            null_safe: false,
        };
        let key = CompiledExpr::Column(0);
        // Every key its own, and one key for all.
        for distinct in [u64::MAX, 1] {
            let (mut buffers, mut skewed, mut whole) = (0, 0, false);
            for stop in 0.. {
                let memory = MemoryTracker::new(LIMIT);
                memory.reserve(OTHERS).expect("room");
                let mut state = super::build_hash_join_state(
                    &mut rows((0..24_000).map(|id| text(id % distinct)).collect()),
                    &key,
                    mode,
                    &[],
                    0,
                    &memory,
                    Collation::default(),
                )
                .expect("builds");
                assert!(state.grace.is_some(), "it is partitioned");
                // Rows with no key are served while the others are routed.
                let served = 2 * u64::try_from(super::SPILL_SERVE_BATCH_ROWS).expect("small");
                let keyed = if distinct == 1 { 2 } else { 6_000 };
                let probe = (0..served).map(|_| Value::Null);
                let mut left = rows(
                    probe
                        .chain((0..keyed).map(|id| text(id % distinct)))
                        .collect(),
                );
                for _ in 0..stop {
                    let batch = next_hash_join_batch(
                        &mut left,
                        BoundJoinKind::Left,
                        &key,
                        mode,
                        &[],
                        1,
                        &[DataType::Utf8, DataType::Utf8],
                        None,
                        &[],
                        None,
                        &mut state,
                        &memory,
                    )
                    .expect("joins");
                    if batch.is_none() {
                        whole = true;
                        break;
                    }
                }
                if let Some(grace) = &state.grace {
                    buffers += usize::from(grace.buffers_charged() > 0);
                    skewed += usize::from(
                        grace
                            .skew
                            .as_ref()
                            .is_some_and(|skew| skew.resident_bytes > 0),
                    );
                }
                state.release_all(&memory);
                assert_eq!(memory.used(), OTHERS, "stopped after {stop} batches");
                state.finish(&memory);
                assert_eq!(memory.used(), OTHERS, "given back twice after {stop}");
                if whole || stop == 12 {
                    break;
                }
            }
            assert!(buffers > 1, "it was stopped while it routed rows");
            assert_eq!(
                skewed > 0,
                distinct == 1,
                "it was stopped in one key's rows"
            );
        }
    }

    /// A reservation that is refused is not given back: a cancellation can
    /// come at any of them.
    #[test]
    fn a_join_cancelled_as_it_probes_gives_back_no_more_than_it_took() {
        use super::{JoinKeyMode, KeyForm, PullOperator, next_hash_join_batch};
        use crate::execution::{ExecutionCancellation, with_execution_cancellation};
        use crate::expression::CompiledExpr;
        use pintail_sql::BoundJoinKind;
        use pintail_types::{DataType, Value};

        const OTHERS: usize = 100_000;
        let rows = |keys: std::ops::Range<u64>| PullOperator::Rows {
            rows: keys.map(|_| vec![Value::Utf8("x".repeat(100))]).collect(),
            cursor: 0,
            column_types: vec![DataType::Utf8],
        };
        let mode = JoinKeyMode {
            form: KeyForm::CollatedText(Collation::default()),
            null_safe: false,
        };
        let key = CompiledExpr::Column(0);
        let mut stopped = 0;
        for checks in 0..100 {
            let cancellation = ExecutionCancellation::new();
            let memory =
                with_execution_cancellation(cancellation.clone(), || MemoryTracker::new(1 << 20));
            memory.reserve(OTHERS).expect("room");
            let mut state = super::build_hash_join_state(
                &mut rows(0..4_000),
                &key,
                mode,
                &[],
                0,
                &memory,
                Collation::default(),
            )
            .expect("builds");
            // Every key is the same, so its partition is replayed.
            assert!(state.grace.is_some(), "it is partitioned");
            let mut left = rows(0..2);
            cancellation.cancel_after(checks);
            let ended = next_hash_join_batch(
                &mut left,
                BoundJoinKind::Semi,
                &key,
                mode,
                &[],
                1,
                &[DataType::Utf8],
                None,
                &[],
                None,
                &mut state,
                &memory,
            );
            stopped += usize::from(ended.is_err());
            state.release_all(&memory);
            assert!(memory.used() >= OTHERS, "cancelled at check {checks}");
        }
        assert!(stopped > 20, "{stopped}");
    }

    #[test]
    fn skew_scalar_checks_every_match_before_returning_a_row() {
        use super::{GraceRun, JoinHashKey, SkewReplay};
        use crate::execution::{ExecError, MemoryTracker};
        use pintail_sql::BoundJoinKind;
        use pintail_types::Value;
        let memory = MemoryTracker::new(2 * 1024 * 1024);
        let key = JoinHashKey::NonNegativeInteger(1);
        let mut build = GraceRun::create();
        build
            .append(&key, &[Value::UInt64(10)], &memory)
            .expect("build");
        build
            .append(&key, &[Value::UInt64(20)], &memory)
            .expect("build");
        build.seal(&memory).expect("seal");
        let mut probes = GraceRun::create();
        probes
            .append(&key, &[Value::UInt64(1)], &memory)
            .expect("probe");
        let mut replay = SkewReplay::new(build, probes.reader(&memory).expect("reader"));
        assert!(matches!(
            replay.next_row(BoundJoinKind::Scalar, 1, None, &[], &memory),
            Err(ExecError::ScalarSubqueryRows { rows: 2 })
        ));
    }

    fn drain_partitions(runs: &mut [super::GraceRun], memory: &super::MemoryTracker) -> Vec<u64> {
        let mut ids = Vec::new();
        for run in runs {
            let mut reader = run.reader(memory).expect("partition reader");
            while let Some((_, values)) = reader.next_entry().expect("partition entry") {
                match values.first() {
                    Some(pintail_types::Value::UInt64(id)) => ids.push(*id),
                    other => panic!("unexpected spilled row {other:?}"),
                }
            }
        }
        ids
    }

    #[test]
    fn scalar_join_null_extends_zero_matches_and_errors_on_two() {
        use pintail_sql::BoundJoinKind;
        use pintail_types::Value;

        let left = vec![Value::UInt64(7)];
        let mut match_index = 0;
        let (row, complete) =
            super::join_emit(BoundJoinKind::Scalar, &left, None, &mut match_index, 1)
                .expect("zero matches");
        assert_eq!(row, Some(vec![Value::UInt64(7), Value::Null]));
        assert!(complete);

        let matches = vec![
            vec![Value::Utf8("first".to_owned())],
            vec![Value::Utf8("second".to_owned())],
        ];
        assert!(matches!(
            super::join_emit(
                BoundJoinKind::Scalar,
                &left,
                Some(matches.as_slice()),
                &mut 0,
                1,
            ),
            Err(super::ExecError::ScalarSubqueryRows { rows: 2 })
        ));
    }

    #[test]
    fn splitting_an_oversized_partition_keeps_every_row_and_spreads_the_keys() {
        use super::MemoryTracker;
        use super::{GRACE_PARTITIONS, GraceJoin, JoinHashKey, split_grace_partition};
        let memory = MemoryTracker::new(usize::MAX);
        let mut grace = GraceJoin::create();
        let ids = (0..500_u64).collect::<Vec<_>>();
        for id in &ids {
            let key = JoinHashKey::NonNegativeInteger(*id);
            let row = vec![pintail_types::Value::UInt64(*id)];
            grace.build_files[0]
                .append(&key, &row, &memory)
                .expect("build");
            grace.probe_files[0]
                .append(&key, &row, &memory)
                .expect("probe");
        }

        split_grace_partition(&mut grace, 0, &memory).expect("split");
        assert_eq!(grace.build_files.len(), GRACE_PARTITIONS * 2);
        assert_eq!(grace.depths[GRACE_PARTITIONS], 1);

        let mut build = drain_partitions(&mut grace.build_files[GRACE_PARTITIONS..], &memory);
        let mut probe = drain_partitions(&mut grace.probe_files[GRACE_PARTITIONS..], &memory);
        build.sort_unstable();
        probe.sort_unstable();
        assert_eq!(build, ids, "no build row may be lost in a split");
        assert_eq!(probe, ids, "probe rows follow their keys");

        // The emptied original must never be served again.
        assert!(
            drain_partitions(&mut grace.build_files[0..1], &memory).is_empty(),
            "the split partition is left empty"
        );
    }

    #[test]
    fn the_probe_reads_ahead_for_left_and_anti_joins_and_for_small_inner_probes() {
        use super::{PROBE_PREFETCH_BUILD_RATIO, PROBE_PREFETCH_ROWS, probe_prefetch_applies};
        use pintail_sql::BoundJoinKind;
        assert!(probe_prefetch_applies(BoundJoinKind::Left, None, None));
        assert!(probe_prefetch_applies(
            BoundJoinKind::Anti,
            Some(u64::MAX),
            None
        ));
        assert!(probe_prefetch_applies(
            BoundJoinKind::Inner,
            Some(PROBE_PREFETCH_ROWS),
            None
        ));
        assert!(probe_prefetch_applies(BoundJoinKind::Semi, Some(1), None));
        // An inner probe with no statistics, or too many rows, keeps its
        // scan unstarted so the build's key span can still restrict it.
        assert!(!probe_prefetch_applies(BoundJoinKind::Inner, None, None));
        assert!(!probe_prefetch_applies(
            BoundJoinKind::Inner,
            Some(PROBE_PREFETCH_ROWS + 1),
            None
        ));
        assert!(!probe_prefetch_applies(
            BoundJoinKind::Scalar,
            Some(1),
            None
        ));
        // With both sides estimated, a probe the build's size filters
        // nothing and is not read ahead, whatever the join kind; a probe
        // the ratio smaller is.
        assert!(!probe_prefetch_applies(
            BoundJoinKind::Inner,
            Some(4_096),
            Some(4_096)
        ));
        assert!(!probe_prefetch_applies(
            BoundJoinKind::Left,
            Some(4_096),
            Some(4_096)
        ));
        assert!(!probe_prefetch_applies(
            BoundJoinKind::Inner,
            Some(1_025),
            Some(1_024 * PROBE_PREFETCH_BUILD_RATIO)
        ));
        assert!(probe_prefetch_applies(
            BoundJoinKind::Inner,
            Some(1_024),
            Some(1_024 * PROBE_PREFETCH_BUILD_RATIO)
        ));
        assert!(probe_prefetch_applies(
            BoundJoinKind::Semi,
            Some(128),
            Some(20_000_000)
        ));
    }

    #[test]
    fn an_integer_key_span_covers_both_signs_and_refuses_other_keys() {
        use super::{JoinHashKey, integer_key_span};
        use pintail_types::Value;
        let keys = [
            JoinHashKey::NonNegativeInteger(7),
            JoinHashKey::NegativeInteger(-3),
            JoinHashKey::NonNegativeInteger(42),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            integer_key_span(&keys),
            Some((Value::Int64(-3), Value::UInt64(42)))
        );
        let naturals = [
            JoinHashKey::NonNegativeInteger(9),
            JoinHashKey::NonNegativeInteger(2),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            integer_key_span(&naturals),
            Some((Value::UInt64(2), Value::UInt64(9)))
        );
        let negatives = [
            JoinHashKey::NegativeInteger(-9),
            JoinHashKey::NegativeInteger(-2),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            integer_key_span(&negatives),
            Some((Value::Int64(-9), Value::Int64(-2)))
        );
        let mixed = [
            JoinHashKey::NonNegativeInteger(1),
            JoinHashKey::MysqlNumber(pintail_types::Float64::new(1.5)),
        ]
        .into_iter()
        .collect();
        assert_eq!(integer_key_span(&mixed), None);
        assert_eq!(integer_key_span(&std::collections::HashSet::new()), None);
    }

    #[test]
    fn a_partition_read_once_by_the_serve_loop_can_still_be_split() {
        use super::{
            GRACE_PARTITIONS, GraceJoin, JoinHashKey, MemoryTracker, split_grace_partition,
        };
        let memory = MemoryTracker::new(usize::MAX);
        let mut grace = GraceJoin::create();
        let ids = (0..300_u64).collect::<Vec<_>>();
        for id in &ids {
            let key = JoinHashKey::NonNegativeInteger(*id);
            let row = vec![pintail_types::Value::UInt64(*id)];
            grace.build_files[0]
                .append(&key, &row, &memory)
                .expect("build");
            grace.probe_files[0]
                .append(&key, &row, &memory)
                .expect("probe");
        }
        // Exactly the serve loop's sequence: read the build side, decide it
        // does not fit, drop the reader, ask for a split of the same slot.
        let mut first = grace.build_files[0].reader(&memory).expect("first read");
        let mut seen = 0;
        while first.next_entry().expect("entry").is_some() {
            seen += 1;
        }
        assert_eq!(seen, ids.len());
        drop(first);
        split_grace_partition(&mut grace, 0, &memory)
            .expect("a partition the serve loop already read must still split");
        let mut build = drain_partitions(&mut grace.build_files[GRACE_PARTITIONS..], &memory);
        let mut probe = drain_partitions(&mut grace.probe_files[GRACE_PARTITIONS..], &memory);
        build.sort_unstable();
        probe.sort_unstable();
        assert_eq!(build, ids, "the second read must see every build row");
        assert_eq!(probe, ids, "probe rows follow their keys through the split");
    }

    #[test]
    fn a_sealed_run_reads_repeatably_holds_no_writer_and_refuses_appends() {
        use super::{ExecError, GraceRun, JoinHashKey, MemoryTracker};
        let memory = MemoryTracker::new(usize::MAX);
        let mut run = GraceRun::create();
        for id in 0..10_u64 {
            run.append(
                &JoinHashKey::NonNegativeInteger(id),
                &[pintail_types::Value::UInt64(id)],
                &memory,
            )
            .expect("append");
        }
        assert!(
            !run.buffer.is_empty() || run.run.is_some(),
            "open for appends until first read"
        );
        for _ in 0..3 {
            let mut reader = run.reader(&memory).expect("reader");
            let mut count = 0;
            while reader.next_entry().expect("entry").is_some() {
                count += 1;
            }
            assert_eq!(count, 10, "each read starts from the first record");
            assert!(
                run.run.is_none() && run.buffer.is_empty(),
                "sealed: no writer, no buffer, no descriptor of its own"
            );
        }
        let refused = run
            .append(
                &JoinHashKey::NonNegativeInteger(99),
                &[pintail_types::Value::UInt64(99)],
                &memory,
            )
            .expect_err("a sealed run takes no more rows");
        assert!(matches!(
            refused,
            ExecError::InvalidPhysicalPlan("grace run already sealed")
        ));
    }

    #[test]
    fn hash_repartitioning_stops_at_its_depth_bound() {
        use super::{ExecError, MemoryTracker};
        use super::{GraceJoin, MAX_GRACE_DEPTH, split_grace_partition};
        let memory = MemoryTracker::new(usize::MAX);
        let mut grace = GraceJoin::create();
        grace.depths[0] = MAX_GRACE_DEPTH;
        let error = split_grace_partition(&mut grace, 0, &memory).expect_err("depth bound");
        let ExecError::Source(message) = error else {
            panic!("expected a source error at the depth bound");
        };
        assert!(
            message.contains("one join key holds more rows than the ceiling"),
            "the message must name the cause, saw {message}"
        );
    }

    #[test]
    fn collation_keys_match_comparison_for_case_accents_and_expansions() {
        use std::cmp::Ordering;

        for (left, right) in [
            ("CaFé", "cafe"),
            ("é", "e\u{301}"),
            ("Straße", "STRASSE"),
            ("Ａ", "a"),
        ] {
            assert_eq!(
                super::compare_collated_text(left, right, Collation::Utf8mb40900AiCi),
                Ordering::Equal
            );
            assert_eq!(
                super::normalized_collation_text(left, Collation::Utf8mb40900AiCi),
                super::normalized_collation_text(right, Collation::Utf8mb40900AiCi)
            );
        }
        assert_eq!(
            super::compare_collated_text("Émile", "Ernie", Collation::Utf8mb40900AiCi),
            Ordering::Less
        );
        assert!(
            super::normalized_collation_text("Émile", Collation::Utf8mb40900AiCi)
                < super::normalized_collation_text("Ernie", Collation::Utf8mb40900AiCi)
        );

        // utf8mb4_0900_ai_ci is a NO PAD collation: unlike older PAD SPACE
        // collations, a trailing space participates in comparison and keys.
        assert_ne!(
            super::compare_collated_text("a", "a ", Collation::Utf8mb40900AiCi),
            Ordering::Equal
        );
        assert_ne!(
            super::normalized_collation_text("a", Collation::Utf8mb40900AiCi),
            super::normalized_collation_text("a ", Collation::Utf8mb40900AiCi)
        );
    }
}

#[cfg(test)]
mod dense_join_table_tests {
    use super::{JoinHashKey, PartitionedBuild};
    use pintail_types::Value;

    /// Inserts one row per `(key, payload)` pair without going through
    /// `build_hash_join_state`'s batch/memory machinery - a bare
    /// `PartitionedBuild` is enough to test `finalize_dense` and its
    /// accessors directly. A key mentioned more than once produces a bucket
    /// with more than one row, covering duplicates.
    fn build(rows: &[(JoinHashKey, u64)]) -> PartitionedBuild<Vec<Value>> {
        let mut build = PartitionedBuild::with_partitions(4);
        for (key, payload) in rows {
            build
                .entry_or_default(key.clone())
                .push(vec![Value::UInt64(*payload)]);
        }
        build
    }

    fn payloads(bucket: &[Vec<Value>]) -> Vec<u64> {
        let mut values: Vec<u64> = bucket
            .iter()
            .map(|row| match row.first() {
                Some(Value::UInt64(value)) => *value,
                other => panic!("unexpected row {other:?}"),
            })
            .collect();
        values.sort_unstable();
        values
    }

    /// An emptied table that kept its room held it to the end of the query,
    /// where nothing counted it any more.
    #[test]
    fn a_build_that_was_served_gives_its_room_back() {
        for dense in [false, true] {
            let rows = (0..500)
                .map(|key| (JoinHashKey::NonNegativeInteger(key), 1))
                .collect::<Vec<_>>();
            let mut build = build(&rows);
            if dense {
                build.finalize_dense();
                assert!(build.partitions.iter().all(|held| held.capacity() == 0));
            }
            build.clear();
            assert!(!build.is_dense() && build.is_empty());
            assert!(build.partitions.iter().all(|held| held.capacity() == 0));
        }
    }

    #[test]
    fn a_narrow_integer_span_with_duplicates_finalizes_dense_and_matches_the_hashed_result() {
        let rows = [
            (JoinHashKey::NonNegativeInteger(10), 1),
            (JoinHashKey::NonNegativeInteger(10), 2), // duplicate key, second row
            (JoinHashKey::NonNegativeInteger(11), 3),
            (JoinHashKey::NegativeInteger(-5), 4),
        ];
        let mut hashed = build(&rows);
        // Captured before finalizing: the answer the general (hashed) path
        // gives, which the dense path below must reproduce exactly.
        let expected: Vec<(JoinHashKey, Vec<u64>)> = rows
            .iter()
            .map(|(key, _)| key.clone())
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .map(|key| {
                let expected = payloads(hashed.get(&key).expect("row was inserted"));
                (key, expected)
            })
            .collect();
        assert!(!hashed.is_dense());

        hashed.finalize_dense();
        assert!(hashed.is_dense(), "a span of 16 fits MAX_DENSE_SPAN");
        assert_eq!(hashed.len(), 3, "three distinct keys, one with two rows");
        for (key, expected) in &expected {
            let dense = payloads(hashed.get(key).expect("dense get finds the same key"));
            assert_eq!(&dense, expected, "dense and hashed paths must agree");
            let (flat_index, via_dense_get) = hashed
                .dense_get(key)
                .expect("dense_get mirrors get once dense");
            assert_eq!(&payloads(via_dense_get), expected);
            assert!(flat_index < hashed.len());
        }
        assert!(
            hashed.get(&JoinHashKey::NonNegativeInteger(999)).is_none(),
            "a key never inserted must miss on the dense path too"
        );
    }

    #[test]
    fn a_span_past_max_dense_span_never_finalizes() {
        let mut build = build(&[
            (JoinHashKey::NonNegativeInteger(0), 1),
            // MAX_DENSE_SPAN is 1 << 22; this key alone puts the span past it.
            (JoinHashKey::NonNegativeInteger(1 << 23), 2),
        ]);
        build.finalize_dense();
        assert!(
            !build.is_dense(),
            "a span this wide must stay on the hashed path rather than allocate a huge table"
        );
        assert_eq!(
            payloads(build.get(&JoinHashKey::NonNegativeInteger(0)).expect("row")),
            vec![1]
        );
        assert_eq!(
            payloads(
                build
                    .get(&JoinHashKey::NonNegativeInteger(1 << 23))
                    .expect("row")
            ),
            vec![2]
        );
    }

    #[test]
    fn a_non_integer_key_never_finalizes() {
        let mut build = build(&[]);
        build
            .entry_or_default(JoinHashKey::Scalar(Value::Utf8("a".to_owned())))
            .push(vec![Value::UInt64(1)]);
        build.finalize_dense();
        assert!(!build.is_dense());
        assert_eq!(
            payloads(
                build
                    .get(&JoinHashKey::Scalar(Value::Utf8("a".to_owned())))
                    .expect("row")
            ),
            vec![1]
        );
    }
}

#[cfg(test)]
mod integer_key_set_tests {
    use super::{IntegerKeySet, JoinHashKey};
    use std::collections::HashSet;

    fn keys(values: &[i64]) -> HashSet<JoinHashKey> {
        values
            .iter()
            .map(|value| {
                if *value < 0 {
                    JoinHashKey::NegativeInteger(*value)
                } else {
                    JoinHashKey::NonNegativeInteger(u64::try_from(*value).expect("non-negative"))
                }
            })
            .collect()
    }

    #[test]
    fn a_narrow_span_is_a_bitmap_that_answers_both_signs() {
        let set = IntegerKeySet::from_keys(&keys(&[-3, 0, 5, 127])).expect("integers");
        assert!(matches!(set, IntegerKeySet::Bitmap { low: -3, .. }));
        for value in [-3, 0, 5, 127] {
            assert!(set.contains(value), "{value}");
        }
        for value in [
            -4,
            -1,
            1,
            6,
            126,
            128,
            i128::from(i64::MAX),
            i128::from(i64::MIN),
        ] {
            assert!(!set.contains(value), "{value}");
        }
    }

    #[test]
    fn a_set_fills_its_span_only_when_few_values_between_its_ends_are_missing() {
        let full: Vec<i64> = (10..=73).collect();
        assert!(
            IntegerKeySet::from_keys(&keys(&full))
                .expect("integers")
                .fills_span()
        );
        let mut gapped = full.clone();
        gapped.retain(|value| value % 4 != 0);
        assert!(
            !IntegerKeySet::from_keys(&keys(&gapped))
                .expect("integers")
                .fills_span()
        );
        let mut one_missing = full;
        one_missing.retain(|value| *value != 40);
        assert!(
            IntegerKeySet::from_keys(&keys(&one_missing))
                .expect("integers")
                .fills_span()
        );
        let direct = IntegerKeySet::from_direct(-5, &[1, 0, 0, 0, 2, 0, 0, 3]);
        assert!(!direct.fills_span());
        assert!(direct.contains(-5) && direct.contains(-1) && direct.contains(2));
        assert!(!direct.contains(-4) && !direct.contains(3) && !direct.contains(-6));
        assert!(
            IntegerKeySet::from_keys(&keys(&[]))
                .expect("empty")
                .fills_span()
        );
        let sparse = IntegerKeySet::from_keys(&keys(&[0, i64::MAX])).expect("integers");
        assert!(!sparse.fills_span());
    }

    #[test]
    fn a_wide_span_falls_back_to_the_sparse_set() {
        let set = IntegerKeySet::from_keys(&keys(&[0, i64::MAX])).expect("integers");
        assert!(matches!(set, IntegerKeySet::Sparse(_)));
        assert!(set.contains(0));
        assert!(set.contains(i128::from(i64::MAX)));
        assert!(!set.contains(1));
    }

    #[test]
    fn non_integer_keys_and_empty_sets_are_handled() {
        let mut mixed = keys(&[1]);
        mixed.insert(JoinHashKey::Scalar(pintail_types::Value::Utf8(
            "x".to_owned(),
        )));
        assert!(IntegerKeySet::from_keys(&mixed).is_none());
        let empty = IntegerKeySet::from_keys(&HashSet::new()).expect("empty is a set");
        assert!(!empty.contains(0));
    }
}
