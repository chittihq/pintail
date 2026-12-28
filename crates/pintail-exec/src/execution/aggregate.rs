//! Aggregate compilation, accumulator state, spill and the hash,
//! scan-fused and join-fused aggregate builders.

use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet, hash_map::Entry},
    hash::{DefaultHasher, Hash, Hasher},
};

use pintail_sql::{
    AggregateFunction, BoundAggregate, BoundColumn, BoundJoinKind, BoundOrderKey, DatePart,
    ScalarFunction,
};
use pintail_types::{DataType, Value};

use crate::collation::Collation;
use rayon::prelude::*;

// `SpanStream` is driven directly by the fold rather than through an
// operator, so its trait method has to be in scope.
use crate::BatchStream as _;

use super::distinct_keys::{TextKeys, UnitKind};
use super::fused_join_fold::{
    GroupStates, Lane, LanePool, LaneScales, LaneTotals, StatePool, UniqueKeyGroups, fold_morsel,
    plan_lanes,
};
use super::join::{
    BuildRow, JoinGroupPlan, PartitionedBuild, build_hash_join_state, normalized_group_hash_key,
    normalized_group_value, normalized_hash_key, normalized_join_key, resolve_join_group_plan,
};
use super::morsel::{Morsel, default_morsel_limit, split_into_morsels, split_into_morsels_bounded};
use super::two_pass::{
    TwoPassKeySource, TwoPassLane, build_streaming_two_pass_aggregate, two_pass_lanes,
};
use super::{
    ExecError, FoldedRound, HASH_ENTRY_OVERHEAD, JoinKeyMode, MaterializedRows, MemoryTracker,
    OneShotStream, PullOperator, SESSION_GROUP_CONCAT_MAX_LEN, SESSION_GROUP_CONCAT_WARNINGS,
    compare_sort_values, estimated_row_payload_bytes, reserve_hash_map_entries,
    reserve_hash_set_entries, reserve_vec_elements,
};
use crate::{
    ColumnVector, RecordBatch,
    expression::{
        CompiledExpr, compare_mysql, compare_utf8_mysql, mysql_f64, mysql_i64, mysql_u64,
    },
    spill,
};

#[derive(Clone)]
pub(super) struct CompiledAggregate {
    pub(super) function: AggregateFunction,
    pub(super) expr: Option<CompiledExpr>,
    pub(super) input_type: Option<DataType>,
    pub(super) binary_width: Option<u32>,
    pub(super) distinct: bool,
    pub(super) data_type: Option<DataType>,
    /// The 64-bit integer type a SUM over integers accumulates in, when
    /// this is one. The answer is a DECIMAL - `MySQL` sums integers into
    /// one, so no total overflows - and the fold still adds machine
    /// integers: the total is spelled as a decimal once, when its group is
    /// finished. A SUM the planner itself types as an integer (a re-folded
    /// COUNT) carries that type here and answers in it.
    pub(super) sum_carrier: Option<DataType>,
    /// `GROUP_CONCAT` separator (`MySQL` defaults to a comma).
    pub(super) separator: String,
    /// `GROUP_CONCAT ... ORDER BY` keys as `(expr, ascending, value kind)`.
    pub(super) order_within: Vec<(CompiledExpr, bool, pintail_sql::OrderValueKind)>,
    /// The collation this plan compares text with, resolved once at bind
    /// time. Carried on the compiled aggregate because every operator that
    /// touches a text value already holds one, which keeps it from having to
    /// travel as a parameter beside the data it describes.
    pub(super) collation: Collation,
}

impl CompiledAggregate {
    pub(super) fn compile(
        aggregate: &BoundAggregate,
        columns: &[BoundColumn],
        collation: Collation,
    ) -> Result<Self, ExecError> {
        let input_type = aggregate
            .expr
            .as_ref()
            .and_then(|expression| expression.data_type);
        // COUNT(DISTINCT col) folds col's values under COL's collation: a
        // general_ci column PAD-folds 'red' and 'red ' into one distinct
        // value whatever collation the rest of the plan resolved.
        let plan_collation = collation;
        let collation = aggregate
            .expr
            .as_ref()
            .and_then(|expression| {
                // DISTINCT over JSON folds documents structurally; text
                // arguments fold under their own column collation.
                if expression.data_type == Some(pintail_types::DataType::Json) {
                    return Some(Collation::Json);
                }
                expression
                    .text_collation()
                    .and_then(Collation::from_mysql_name)
            })
            .unwrap_or(collation);
        // A multi-argument COUNT(DISTINCT) keys each row from its
        // components' own types rather than through the text of a tuple.
        let tuple = (aggregate.distinct && aggregate.function == AggregateFunction::Count)
            .then_some(aggregate.expr.as_ref())
            .flatten()
            .and_then(crate::expression::tuple_key::components);
        let collation = if tuple.is_some() {
            crate::expression::tuple_key::KEY_COLLATION
        } else {
            collation
        };
        Ok(Self {
            collation,
            function: aggregate.function,
            expr: match tuple {
                Some(components) => Some(CompiledExpr::tuple_key(
                    &components,
                    columns,
                    plan_collation,
                )?),
                None => aggregate
                    .expr
                    .as_ref()
                    .map(|expression| CompiledExpr::compile(expression, columns, collation))
                    .transpose()?,
            },
            input_type,
            binary_width: aggregate
                .expr
                .as_ref()
                .and_then(pintail_sql::BoundExpr::binary_width),
            distinct: aggregate.distinct,
            data_type: aggregate.data_type,
            sum_carrier: sum_carrier(aggregate.function, input_type, aggregate.data_type),
            separator: aggregate
                .separator
                .clone()
                .unwrap_or_else(|| ",".to_owned()),
            order_within: aggregate
                .order_within
                .iter()
                .map(|(expression, ascending)| {
                    Ok::<_, ExecError>((
                        CompiledExpr::compile(expression, columns, collation)?,
                        *ascending,
                        pintail_sql::OrderValueKind::from_type(expression.data_type),
                    ))
                })
                .collect::<Result<Vec<_>, _>>()?,
        })
    }
}

pub(super) struct AggregateGroup {
    pub(super) values: Vec<Value>,
    pub(super) states: Vec<AggregateState>,
}

/// Widest span (in distinct values) a bitmap will cover. `COUNT(DISTINCT)`
/// keeps one of these per GROUP, not one per query like a join's build
/// side, so this is kept well under a join's own dense-table cap - a query
/// with many groups must not each pin down a multi-megabyte array.
const DISTINCT_BITMAP_MAX_SPAN: i128 = 1 << 20;

/// Span per member under which a set past [`DISTINCT_BITMAP_MAX_SPAN`]
/// still moves to a bitmap: at 128 values a member the bitmap is sixteen
/// bytes a member, no more than the hashed set holds at its fullest
/// (a sixteen-byte key and a control byte, at seven eighths load). A set
/// of two million prices spread over ten million cents, or of seconds
/// spread over three years, is this shape, and no fixed cap small enough
/// for a query of many groups admits it.
const DENSE_PROMOTE_SPAN_PER_KEY: i128 = 128;

/// Span per member a bitmap may grow to before it goes back to a hashed
/// set: thirty-two bytes a member, what the hashed set holds just after
/// it doubles. Twice the promotion density, so a set sent back to hashing
/// has to double its members before it qualifies again and the two
/// conversions cannot alternate insert by insert.
const DENSE_KEEP_SPAN_PER_KEY: i128 = 256;

/// The widest span a bitmap of `members` keys may cover: the fixed cap, or
/// `per_key` values a member when that is wider.
fn bitmap_span_cap(members: usize, per_key: i128) -> i128 {
    DISTINCT_BITMAP_MAX_SPAN.max(
        i128::try_from(members)
            .unwrap_or(i128::MAX)
            .saturating_mul(per_key),
    )
}

/// Distinct integer keys seen before a bitmap is tried. Below this a
/// `HashSet`'s overhead already beats any bitmap wide enough to be exact,
/// so there is nothing to gain from converting yet.
const DISTINCT_BITMAP_MIN_COUNT: usize = 64;

#[derive(Clone)]
/// Boxed so the `min`/`max` tracking added for the bitmap (e86) does not
/// grow every `DistinctSeen` (and so every `AggregateState`) by the size
/// of two `i128`s: one lives per GROUP, of which a query can have
/// hundreds of thousands, so that growth alone regressed a two-pass
/// aggregate's tight memory ceiling past a spill it used to make cleanly
/// (`tests/sqllogic/tests/two_pass_spill.rs`) even though the group's own
/// distinct count never got near the bitmap threshold.
struct IntsSeen {
    set: HashSet<i128, std::hash::BuildHasherDefault<IntKeyHasher>>,
    min: i128,
    max: i128,
}

#[derive(Clone)]
/// Boxed for the same reason as [`IntsSeen`]: an `i128` field inline in
/// an enum variant forces the WHOLE enum to 16-byte alignment, padding
/// `DistinctSeen` up even when this variant is never the active one -
/// boxing both `i128`-carrying variants keeps every enum field a plain
/// pointer-sized value, so `DistinctSeen` costs no more per group than it
/// did before the bitmap existed.
struct BitmapSeen {
    min: i128,
    bits: Vec<u64>,
    count: usize,
}

#[derive(Clone)]
/// DISTINCT key set. Integer-keyed values dedup through a plain i128 set
/// (no Value allocation, no enum-cell hashing — e16 measured 2.6x); once
/// enough of them span fewer than `DISTINCT_BITMAP_MAX_SPAN` values, they
/// move again into a bitmap (e86), which trades the hash-and-probe per key
/// for one bit test/set. A key that later widens the span past the cap
/// demotes back to `Ints` - `Ints`'s own running span only ever grows, so
/// this happens at most once per group. A set whose first key is text
/// keys by collation weight (`Texts`). Any other mix of keys migrates
/// whichever form is active to normalized Values.
///
/// A set whose keys are read back as the values they stand for - every
/// DISTINCT aggregate but COUNT replays them when two states merge or a
/// spilled state returns - cannot key text by its weight alone: the weight
/// of `'1.50'` is not a number and not the text. Such a set keeps the value
/// it first met under each normalized key (`Spelled`).
///
/// Under a [`KeyDomain`] with `units`, the integer keys are a DECIMAL or
/// temporal column's packed units and stand for the canonical text those
/// units format to.
enum DistinctSeen {
    /// The first few integer keys, each fitting 64 bits, held in the state
    /// itself and compared one by one. A statement of many groups has few
    /// rows in most of them, and a boxed hash table per group and per
    /// DISTINCT aggregate was two allocations and a table of buckets for
    /// two or three keys. The set every state starts as; it moves to
    /// `Ints` with the key that does not fit.
    Few {
        len: u8,
        keys: [i64; FEW_KEYS],
    },
    Ints(Box<IntsSeen>),
    /// Exact membership over `min..min + bits.len() * 64`.
    Bitmap(Box<BitmapSeen>),
    /// Boxed for the same reason as [`IntsSeen`].
    Texts(Box<TextKeys>),
    Values(HashSet<Value>),
    /// Normalized key to the value first met under it.
    Spelled(HashMap<Value, Value>),
}

/// Keys a DISTINCT set holds in place before it becomes a hash table: as
/// many as leave the set no larger than its widest other form.
const FEW_KEYS: usize = 4;

/// How a DISTINCT set reads its keys: the collation text compares under,
/// and what integer keys stand for.
#[derive(Clone, Copy)]
struct KeyDomain {
    collation: Collation,
    /// `Some` when integer keys are a column's packed units.
    units: Option<UnitKind>,
    /// Whether the keys are read back as values (see [`replays_keys`]).
    replays: bool,
}

impl KeyDomain {
    /// The normalized value an integer key stands for.
    fn normalized_int(self, key: i128) -> Result<Value, ExecError> {
        let value = match self.units {
            Some(kind) => Value::Utf8(kind.text_of_key(key).ok_or(ExecError::InvalidBatch(
                "a distinct unit key outside its column's type",
            ))?),
            None => int_key_value(key),
        };
        Ok(normalized_hash_key(value, self.collation).unwrap_or(Value::Null))
    }
}

/// The boxing above is a memory decision, and it is invisible: adding an
/// `i128` field to a variant costs nothing at the call sites, compiles
/// clean, and silently pads this enum - and with it every group's state -
/// for a query holding hundreds of thousands of groups. It regressed a
/// two-pass aggregate past a spill ceiling once already. A `HashSet` is
/// the widest variant, so that is the bound; a change that pushes past it
/// fails here rather than in whichever memory-ceiling test happens to sit
/// closest to the edge.
const _: () = assert!(
    size_of::<DistinctSeen>() <= size_of::<HashSet<Value>>() + size_of::<usize>(),
    "DistinctSeen grew past its widest variant: box the field that widened it"
);

/// splitmix-style hasher for raw integer distinct keys: `SipHash` cost is
/// pure overhead here — the keys are column data in a per-query set, not
/// a persistent attacker-fed table.
#[derive(Default)]
struct IntKeyHasher(u64);

impl std::hash::Hasher for IntKeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, _bytes: &[u8]) {
        unreachable!("integer distinct keys hash through write_i128");
    }

    fn write_i128(&mut self, value: i128) {
        self.0 = int_key_hash(value);
    }
}

/// The hash an integer distinct key takes in its set.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn int_key_hash(value: i128) -> u64 {
    let low = value as u64;
    let high = (value >> 64) as u64;
    crate::batch::mix64(low ^ high.wrapping_mul(0x9e37_79b9_7f4a_7c15))
}

/// Members a hashed set holds before a batch of keys is put in table
/// order first: below this the table sits in cache whatever the order.
const ORDERED_INSERT_MIN_MEMBERS: usize = 1 << 15;

/// Reorders `items` so that keys landing near each other in a hash table
/// of `capacity` entries come together. A set of millions of distinct keys
/// is far larger than the cache, and inserting a batch in arrival order
/// misses on every key; in table order the inserts walk the table once.
/// The table places a key by the low bits of its hash, so one counting
/// pass over the top bits of that position is enough. Only the order
/// changes, never which keys are inserted.
pub(super) fn order_by_table_position<T: Copy>(
    items: &mut Vec<T>,
    scratch: &mut Vec<T>,
    capacity: usize,
    hash: impl Fn(&T) -> u64,
) {
    const WINDOW_BITS: u32 = 12;
    let buckets = capacity.max(1).next_power_of_two();
    let bits = buckets.trailing_zeros();
    if bits <= WINDOW_BITS || items.len() < 2 {
        return;
    }
    let mask = buckets as u64 - 1;
    let shift = bits - WINDOW_BITS;
    #[allow(clippy::cast_possible_truncation)] // a window index is 12 bits
    let window = |item: &T| ((hash(item) & mask) >> shift) as usize;
    let mut starts = vec![0_usize; (1 << WINDOW_BITS) + 1];
    for item in items.iter() {
        starts[window(item) + 1] += 1;
    }
    for index in 0..(1 << WINDOW_BITS) {
        starts[index + 1] += starts[index];
    }
    let Some(first) = items.first().copied() else {
        return;
    };
    scratch.clear();
    scratch.resize(items.len(), first);
    for item in items.iter() {
        let slot = &mut starts[window(item)];
        scratch[*slot] = *item;
        *slot += 1;
    }
    std::mem::swap(items, scratch);
}

/// splitmix-style hasher for the two-pass `(group sentinel, seen)` map keys:
/// like [`IntKeyHasher`], the keys are per-query column data, so `SipHash`'s
/// `DoS` resistance buys nothing.
#[derive(Default)]
pub(super) struct GroupKeyHasher(u64);

impl std::hash::Hasher for GroupKeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, _bytes: &[u8]) {
        unreachable!("two-pass group keys hash through write_u64/write_u8");
    }

    fn write_u64(&mut self, value: u64) {
        self.0 = crate::batch::mix64(value ^ self.0);
    }

    fn write_u8(&mut self, value: u8) {
        self.0 ^= u64::from(value).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

pub(super) type GroupKeyMap =
    HashMap<(u64, bool), Vec<AggregateState>, std::hash::BuildHasherDefault<GroupKeyHasher>>;

/// A zeroed vector whose pages are written as it is made. Memory asked for
/// zeroed can come back as fresh pages the kernel maps to its shared zero
/// page, so the first read-modify-write of each page - a bitmap insert, a
/// counter bump - faults twice, and the second fault copies the zero page
/// and flushes the TLB of every core the process runs on. Writing the
/// zeros first takes a single plain fault per page.
pub(super) fn written_zeros<T: Copy + Default>(len: usize) -> Vec<T> {
    let mut values = Vec::with_capacity(len);
    // Hidden from the optimizer, which would otherwise fold the allocation
    // and the fill back into one zeroed allocation.
    std::hint::black_box(&mut values);
    values.resize(len, T::default());
    values
}

fn written_zero_words(len: usize) -> Vec<u64> {
    written_zeros(len)
}

fn int_distinct_key(value: &Value) -> Option<i128> {
    match value {
        Value::Int64(value) => Some(i128::from(*value)),
        Value::UInt64(value) => Some(i128::from(*value)),
        _ => None,
    }
}

/// The packed units a `COUNT`, `SUM` or `AVG` of a DISTINCT column keys by,
/// when the column is a DECIMAL, DATE or DATETIME. A SUM or an AVG reads a
/// merged key back as the value it adds: the canonical text the key stands
/// for (see [`AggregateState::absorb_distinct`]). Every other DISTINCT
/// aggregate keeps the value it was given.
fn distinct_unit_kind(aggregate: &CompiledAggregate) -> Option<UnitKind> {
    if !aggregate.distinct
        || !matches!(
            aggregate.function,
            AggregateFunction::Count | AggregateFunction::Sum | AggregateFunction::Average
        )
    {
        return None;
    }
    aggregate.expr.as_ref()?.column_index()?;
    UnitKind::of_type(aggregate.input_type?)
}

/// Whether a DISTINCT aggregate reads the keys of its set back as values:
/// a merge of two states, or a spilled state returning, replays each key
/// through the update. COUNT only counts them.
fn replays_keys(aggregate: &CompiledAggregate) -> bool {
    aggregate.distinct && aggregate.function != AggregateFunction::Count
}

fn int_key_value(key: i128) -> Value {
    i64::try_from(key).map_or_else(
        |_| Value::UInt64(u64::try_from(key).expect("distinct int keys fit u64")),
        Value::Int64,
    )
}

impl DistinctSeen {
    /// Returns whether the key is new. `false` means the caller must skip
    /// the aggregate update (already counted).
    fn insert_value(
        &mut self,
        value: &Value,
        memory: &MemoryTracker,
        domain: KeyDomain,
    ) -> Result<bool, ExecError> {
        if domain.replays
            && (matches!(self, Self::Spelled(_))
                || matches!(
                    value,
                    Value::Utf8(_) | Value::Enum { .. } | Value::DecimalAverage(_)
                ))
        {
            return self.insert_spelled(value, memory, domain);
        }
        if let Some(kind) = domain.units {
            // A unit-keyed column's value arriving as text - a row the
            // store has not packed - keys by the same units when it is
            // spelled canonically. Any other spelling is a different text,
            // and sends the set to normalized values.
            if !matches!(self, Self::Values(_))
                && let Value::Utf8(text) = value
                && let Some(key) = kind.key_of_text(text)
            {
                return self.insert_int(key, memory, domain);
            }
        } else if let Some(key) = int_distinct_key(value) {
            return self.insert_int(key, memory, domain);
        } else if let Value::Utf8(text) = value
            && let Some(new) = self.insert_text(text, memory, domain.collation)?
        {
            return Ok(new);
        }
        self.migrate_to_values(memory, domain)?;
        let key = normalized_hash_key(value.clone(), domain.collation).unwrap_or(Value::Null);
        self.insert_normalized(key, memory)
    }

    /// Inserts a batch of integer keys, answering how many were new. A
    /// large hashed set takes them in table order (see
    /// [`order_by_table_position`]); `keys` comes back reordered.
    fn insert_ints(
        &mut self,
        keys: &mut Vec<i128>,
        scratch: &mut Vec<i128>,
        memory: &MemoryTracker,
        domain: KeyDomain,
    ) -> Result<u64, ExecError> {
        if let Self::Ints(ints) = self
            && ints.set.len() >= ORDERED_INSERT_MIN_MEMBERS
        {
            reserve_hash_set_entries(
                &mut ints.set,
                keys.len(),
                size_of::<i128>().saturating_add(HASH_ENTRY_OVERHEAD),
                0,
                memory,
            )?;
            order_by_table_position(keys, scratch, ints.set.capacity(), |key| int_key_hash(*key));
        }
        let mut added = 0_u64;
        for key in keys.iter() {
            if self.insert_int(*key, memory, domain)? {
                added += 1;
            }
        }
        Ok(added)
    }

    /// Inserts `text` by its collation weight, when the set is empty or
    /// already keyed that way; `None` when it holds integers or values.
    fn insert_text(
        &mut self,
        text: &str,
        memory: &MemoryTracker,
        collation: Collation,
    ) -> Result<Option<bool>, ExecError> {
        if self.holds_no_integers() {
            *self = Self::Texts(Box::new(TextKeys::new(collation)));
        }
        match self {
            Self::Texts(keys) => keys.insert(text, collation, memory).map(Some),
            _ => Ok(None),
        }
    }

    /// Inserts `value` under its normalized key, keeping the value itself:
    /// the first one met stands for every later value equal to it.
    fn insert_spelled(
        &mut self,
        value: &Value,
        memory: &MemoryTracker,
        domain: KeyDomain,
    ) -> Result<bool, ExecError> {
        if !matches!(self, Self::Spelled(_)) {
            let held: Vec<Value> = match std::mem::replace(self, Self::Spelled(HashMap::new())) {
                few @ Self::Few { .. } => few.few().map(int_key_value).collect(),
                Self::Ints(ints) => ints.set.into_iter().map(int_key_value).collect(),
                Self::Bitmap(bitmap) => bitmap_members(bitmap.min, &bitmap.bits)
                    .map(int_key_value)
                    .collect(),
                Self::Values(set) => set.into_iter().collect(),
                Self::Texts(_) => {
                    return Err(ExecError::InvalidPhysicalPlan(
                        "a distinct set that replays its keys held text weights",
                    ));
                }
                Self::Spelled(_) => Vec::new(),
            };
            memory.reserve(
                held.len()
                    .saturating_mul(size_of::<Value>().saturating_add(HASH_ENTRY_OVERHEAD)),
            )?;
            if let Self::Spelled(map) = self {
                map.extend(held.into_iter().map(|key| (key.clone(), key)));
            }
        }
        let Self::Spelled(map) = self else {
            return Err(ExecError::InvalidPhysicalPlan(
                "a spelled distinct key needs a spelled set",
            ));
        };
        let key = normalized_hash_key(value.clone(), domain.collation).unwrap_or(Value::Null);
        if map.contains_key(&key) {
            return Ok(false);
        }
        memory.reserve(
            2_usize
                .saturating_mul(size_of::<Value>())
                .saturating_add(HASH_ENTRY_OVERHEAD)
                .saturating_add(key.heap_bytes())
                .saturating_add(value.heap_bytes()),
        )?;
        map.insert(key, value.clone());
        Ok(true)
    }

    /// A set that has taken no key yet.
    const fn empty() -> Self {
        Self::Few {
            len: 0,
            keys: [0; FEW_KEYS],
        }
    }

    /// Whether this is an integer-keyed set with no key in it, which may
    /// still become a set of text keys.
    fn holds_no_integers(&self) -> bool {
        match self {
            Self::Few { len, .. } => *len == 0,
            Self::Ints(ints) => ints.set.is_empty(),
            _ => false,
        }
    }

    /// Moves the keys held in place into a hash table with room for one
    /// more.
    fn spread_few(&mut self, memory: &MemoryTracker) -> Result<(), ExecError> {
        let Self::Few { len, keys } = self else {
            return Ok(());
        };
        let held = &keys[..usize::from(*len)];
        let mut ints = IntsSeen {
            set: HashSet::default(),
            min: i128::MAX,
            max: i128::MIN,
        };
        reserve_hash_set_entries(
            &mut ints.set,
            held.len() + 1,
            size_of::<i128>().saturating_add(HASH_ENTRY_OVERHEAD),
            0,
            memory,
        )?;
        for key in held {
            let key = i128::from(*key);
            ints.set.insert(key);
            ints.min = ints.min.min(key);
            ints.max = ints.max.max(key);
        }
        *self = Self::Ints(Box::new(ints));
        Ok(())
    }

    /// [`Self::insert_int`] for a set that holds its keys in place. Kept
    /// out of line: inlined, it widened the loop a large set inserts in.
    #[inline(never)]
    fn insert_few(
        &mut self,
        key: i128,
        memory: &MemoryTracker,
        domain: KeyDomain,
    ) -> Result<bool, ExecError> {
        if let Self::Few { len, keys } = self {
            let held = usize::from(*len);
            if let Ok(small) = i64::try_from(key) {
                if keys[..held].contains(&small) {
                    return Ok(false);
                }
                if held < FEW_KEYS {
                    keys[held] = small;
                    *len += 1;
                    return Ok(true);
                }
            }
            self.spread_few(memory)?;
        }
        self.insert_int(key, memory, domain)
    }

    /// The keys held in place, empty for every other form.
    fn few(&self) -> impl Iterator<Item = i128> + '_ {
        let held: &[i64] = match self {
            Self::Few { len, keys } => &keys[..usize::from(*len)],
            _ => &[],
        };
        held.iter().map(|key| i128::from(*key))
    }

    /// Inserts an already normalized key into a set of values.
    fn insert_normalized(&mut self, key: Value, memory: &MemoryTracker) -> Result<bool, ExecError> {
        let Self::Values(set) = self else {
            return Err(ExecError::InvalidPhysicalPlan(
                "a normalized distinct key needs a set of values",
            ));
        };
        reserve_hash_set_entries(
            set,
            1,
            size_of::<Value>().saturating_add(HASH_ENTRY_OVERHEAD),
            0,
            memory,
        )?;
        if set.contains(&key) {
            return Ok(false);
        }
        memory.reserve(key.heap_bytes())?;
        set.insert(key);
        Ok(true)
    }

    fn insert_int(
        &mut self,
        key: i128,
        memory: &MemoryTracker,
        domain: KeyDomain,
    ) -> Result<bool, ExecError> {
        match self {
            Self::Few { .. } => self.insert_few(key, memory, domain),
            Self::Ints(ints) => {
                let IntsSeen { set, min, max } = ints.as_mut();
                reserve_hash_set_entries(
                    set,
                    1,
                    size_of::<i128>().saturating_add(HASH_ENTRY_OVERHEAD),
                    0,
                    memory,
                )?;
                let inserted = set.insert(key);
                if inserted {
                    *min = (*min).min(key);
                    *max = (*max).max(key);
                }
                if set.len() >= DISTINCT_BITMAP_MIN_COUNT
                    && *max - *min < bitmap_span_cap(set.len(), DENSE_PROMOTE_SPAN_PER_KEY)
                {
                    self.promote_to_bitmap(memory)?;
                }
                Ok(inserted)
            }
            Self::Bitmap(bitmap) => {
                let BitmapSeen { min, bits, count } = bitmap.as_mut();
                let span = bits.len().saturating_mul(64);
                if let Some(offset) = key
                    .checked_sub(*min)
                    .and_then(|delta| usize::try_from(delta).ok())
                    .filter(|offset| *offset < span)
                {
                    let word = offset / 64;
                    let bit = 1_u64 << (offset % 64);
                    if bits[word] & bit != 0 {
                        return Ok(false);
                    }
                    bits[word] |= bit;
                    *count += 1;
                    return Ok(true);
                }
                // Past the window the bitmap was sized to when it was
                // built. A column's true range often only becomes apparent
                // after many rows (id % 100_000 seen in roughly ascending
                // order widens its observed span one value at a time for a
                // long stretch before covering it), so growing to exactly
                // the newly needed bound thrashed on nearly every insert
                // just as badly as demote-then-repromote did (e86: 10M
                // rows regressed 1.5-30x before this was caught). Doubling
                // the needed span and biasing the extra room toward
                // whichever side just grew amortizes the reallocation the
                // same way `Vec`'s own growth does - a handful of
                // reallocations total instead of one per insert. Only
                // demotes for good when even the minimum needed span would
                // not fit the cap.
                let old_span = i128::try_from(span).unwrap_or(i128::MAX);
                let needed_min = (*min).min(key);
                let needed_max = (*min + old_span - 1).max(key);
                let cap = bitmap_span_cap(*count, DENSE_KEEP_SPAN_PER_KEY);
                if needed_max - needed_min >= cap {
                    self.demote_bitmap_to_ints(key);
                    return self.insert_int(key, memory, domain);
                }
                let needed_span = needed_max - needed_min + 1;
                let headroom_span = needed_span.saturating_mul(2).min(cap).max(needed_span);
                let extra = headroom_span - needed_span;
                let (grow_min, grow_max) = if key > *min + old_span - 1 {
                    (needed_min, needed_max + extra)
                } else {
                    (needed_min - extra, needed_max)
                };
                self.grow_bitmap(grow_min, grow_max, memory)?;
                self.insert_int(key, memory, domain)
            }
            Self::Texts(_) => {
                self.migrate_to_values(memory, domain)?;
                self.insert_int(key, memory, domain)
            }
            Self::Values(_) => self.insert_normalized(domain.normalized_int(key)?, memory),
            Self::Spelled(_) => self.insert_spelled(&int_key_value(key), memory, domain),
        }
    }

    /// Builds the bitmap over the integer set's current `[min, max]` and
    /// switches to it (experiments/RESULTS.md e86). Only called once that
    /// span already passed [`DISTINCT_BITMAP_MAX_SPAN`]'s check.
    fn promote_to_bitmap(&mut self, memory: &MemoryTracker) -> Result<(), ExecError> {
        let Self::Ints(ints) = self else {
            return Ok(());
        };
        let IntsSeen { set, min, max } = ints.as_mut();
        // Windows start on a multiple of 64 so two bitmaps' words line up
        // and a merge can union them word by word.
        let base = *min - min.rem_euclid(64);
        let span =
            usize::try_from(*max - base).expect("checked under DISTINCT_BITMAP_MAX_SPAN") + 1;
        let words = span.div_ceil(64);
        memory.reserve(words.saturating_mul(size_of::<u64>()))?;
        let mut bits = written_zero_words(words);
        let count = set.len();
        for key in set.iter() {
            let offset = usize::try_from(key - base).expect("within the span just computed");
            bits[offset / 64] |= 1_u64 << (offset % 64);
        }
        *self = Self::Bitmap(Box::new(BitmapSeen {
            min: base,
            bits,
            count,
        }));
        Ok(())
    }

    /// Reallocates the bitmap to cover `[new_min, new_max]` (already
    /// checked against [`DISTINCT_BITMAP_MAX_SPAN`]) and copies its
    /// existing members across, without inserting anything new - the
    /// caller's own `insert_int` retry does that.
    fn grow_bitmap(
        &mut self,
        new_min: i128,
        new_max: i128,
        memory: &MemoryTracker,
    ) -> Result<(), ExecError> {
        let Self::Bitmap(bitmap) = self else {
            return Ok(());
        };
        let BitmapSeen { min, bits, count } = bitmap.as_mut();
        let new_min = new_min - new_min.rem_euclid(64);
        let new_words = usize::try_from(new_max - new_min + 1)
            .expect("checked span")
            .div_ceil(64);
        memory.reserve(
            new_words
                .saturating_sub(bits.len())
                .saturating_mul(size_of::<u64>()),
        )?;
        let mut new_bits = written_zero_words(new_words);
        for key in bitmap_members(*min, bits) {
            let offset = usize::try_from(key - new_min).expect("within the new span");
            new_bits[offset / 64] |= 1_u64 << (offset % 64);
        }
        *self = Self::Bitmap(Box::new(BitmapSeen {
            min: new_min,
            bits: new_bits,
            count: *count,
        }));
        Ok(())
    }

    /// Converts an existing bitmap's members back into the general integer
    /// set, widened to also cover `incoming`. Does not insert `incoming`
    /// itself - the caller's own `insert_int` retry does that.
    fn demote_bitmap_to_ints(&mut self, incoming: i128) {
        let Self::Bitmap(bitmap) = self else {
            return;
        };
        let BitmapSeen { min, bits, count } = bitmap.as_mut();
        let mut set = HashSet::with_capacity_and_hasher(
            count.saturating_add(1),
            std::hash::BuildHasherDefault::default(),
        );
        let mut max = *min + i128::try_from(bits.len().saturating_mul(64)).unwrap_or(i128::MAX) - 1;
        for (word_index, word) in bits.iter().enumerate() {
            let mut remaining = *word;
            while remaining != 0 {
                let bit = remaining.trailing_zeros();
                remaining &= remaining - 1;
                let offset = word_index.saturating_mul(64) + usize::try_from(bit).expect("< 64");
                set.insert(*min + i128::try_from(offset).expect("within the bitmap's own span"));
            }
        }
        let min = (*min).min(incoming);
        max = max.max(incoming);
        // Memory already charged when the bitmap and the set it grew from
        // were built; this conversion is not itself charged again, matching
        // `migrate_to_values` below.
        *self = Self::Ints(Box::new(IntsSeen { set, min, max }));
    }

    /// Inserts a key that another distinct set already normalized. Text
    /// keys are collation sort keys, and normalizing a sort key again
    /// yields a different key, so a merged or revived key must be taken
    /// as it is rather than sent through [`Self::insert_value`].
    fn absorb(
        &mut self,
        key: Value,
        memory: &MemoryTracker,
        domain: KeyDomain,
    ) -> Result<bool, ExecError> {
        if let Some(int) = int_distinct_key(&key) {
            return self.insert_int(int, memory, domain);
        }
        if matches!(self, Self::Spelled(_)) {
            return self.insert_spelled(&key, memory, domain);
        }
        // A unit key no 64-bit integer holds travels as the canonical text
        // it stands for (see [`Self::drain_values`]).
        if let Some(kind) = domain.units
            && let Value::Utf8(text) = &key
            && let Some(units) = kind.key_of_text(text)
        {
            return self.insert_int(units, memory, domain);
        }
        self.migrate_to_values(memory, domain)?;
        self.insert_normalized(key, memory)
    }

    /// Respells the set as normalized values: an integer as itself, a unit
    /// key as the canonical text it stands for, a text key as the hex of
    /// its collation weight.
    fn migrate_to_values(
        &mut self,
        memory: &MemoryTracker,
        domain: KeyDomain,
    ) -> Result<(), ExecError> {
        let keys: Vec<Value> = match self {
            Self::Few { .. } => self
                .few()
                .map(|key| domain.normalized_int(key))
                .collect::<Result<_, _>>()?,
            Self::Ints(ints) => std::mem::take(&mut ints.set)
                .into_iter()
                .map(|key| domain.normalized_int(key))
                .collect::<Result<_, _>>()?,
            Self::Bitmap(bitmap) => bitmap_members(bitmap.min, &bitmap.bits)
                .map(|key| domain.normalized_int(key))
                .collect::<Result<_, _>>()?,
            Self::Texts(keys) => std::mem::replace(keys.as_mut(), TextKeys::new(domain.collation))
                .into_normalized(domain.collation)
                .map(Value::Utf8)
                .collect(),
            Self::Values(_) | Self::Spelled(_) => return Ok(()),
        };
        let mut set = HashSet::with_capacity(keys.len());
        memory.reserve(
            keys.len()
                .saturating_mul(size_of::<Value>().saturating_add(HASH_ENTRY_OVERHEAD))
                .saturating_add(keys.iter().map(Value::heap_bytes).sum::<usize>()),
        )?;
        set.extend(keys);
        *self = Self::Values(set);
        Ok(())
    }

    /// Takes every member of another integer-keyed set, returning how many
    /// were new here, or hands `other` back when either side holds values
    /// (the caller then takes the general per-value merge). Two bitmaps
    /// union word by word: their windows start on multiples of 64, so a
    /// word of one lines up with a word of the other. Replaying members
    /// one at a time through a `Value` each was the whole cost of merging
    /// parallel partials of a `COUNT(DISTINCT)`.
    fn union_ints(
        &mut self,
        other: Self,
        memory: &MemoryTracker,
        domain: KeyDomain,
    ) -> Result<Result<u64, Self>, ExecError> {
        // Two sets of text keys union key by key, and an empty set takes
        // the other whole.
        if let Self::Texts(theirs) = other {
            if self.holds_no_integers() {
                let added = theirs.len() as u64;
                *self = Self::Texts(theirs);
                return Ok(Ok(added));
            }
            return match self {
                Self::Texts(mine) => mine.union(*theirs, domain.collation, memory).map(Ok),
                _ => Ok(Err(Self::Texts(theirs))),
            };
        }
        if matches!(self, Self::Values(_) | Self::Texts(_) | Self::Spelled(_))
            || matches!(other, Self::Values(_) | Self::Spelled(_))
        {
            return Ok(Err(other));
        }
        if let (Self::Bitmap(mine), Self::Bitmap(theirs)) = (&mut *self, &other)
            && mine.min.rem_euclid(64) == 0
            && theirs.min.rem_euclid(64) == 0
        {
            let span = |bitmap: &BitmapSeen| {
                i128::try_from(bitmap.bits.len().saturating_mul(64)).unwrap_or(i128::MAX)
            };
            let low = mine.min.min(theirs.min);
            let high = (mine.min + span(mine)).max(theirs.min + span(theirs));
            if high - low <= DISTINCT_BITMAP_MAX_SPAN + 64 {
                if low < mine.min || high > mine.min + span(mine) {
                    let words = usize::try_from((high - low) / 64).expect("checked span");
                    memory.reserve(
                        words
                            .saturating_sub(mine.bits.len())
                            .saturating_mul(size_of::<u64>()),
                    )?;
                    let mut bits = written_zero_words(words);
                    let shift = usize::try_from((mine.min - low) / 64).expect("aligned offset");
                    bits[shift..shift + mine.bits.len()].copy_from_slice(&mine.bits);
                    mine.bits = bits;
                    mine.min = low;
                }
                let shift = usize::try_from((theirs.min - mine.min) / 64).expect("aligned offset");
                let mut added = 0_u64;
                for (word, incoming) in mine.bits[shift..].iter_mut().zip(&theirs.bits) {
                    added += u64::from((incoming & !*word).count_ones());
                    *word |= incoming;
                }
                mine.count += usize::try_from(added).expect("count fits usize");
                return Ok(Ok(added));
            }
        }
        let members: Box<dyn Iterator<Item = i128> + '_> = match &other {
            Self::Few { .. } => Box::new(other.few()),
            Self::Ints(ints) => Box::new(ints.set.iter().copied()),
            Self::Bitmap(bitmap) => Box::new(bitmap_members(bitmap.min, &bitmap.bits)),
            Self::Values(_) | Self::Texts(_) | Self::Spelled(_) => unreachable!("checked above"),
        };
        let mut added = 0_u64;
        for key in members {
            if self.insert_int(key, memory, domain)? {
                added += 1;
            }
        }
        Ok(Ok(added))
    }

    /// Every key as [`Self::absorb`] takes it back: integers and unit keys
    /// as integers, everything else normalized. A unit key outside 64 bits,
    /// as a DECIMAL of more than nineteen digits has, leaves as the
    /// canonical text it stands for, which `absorb` keys back to the same
    /// units.
    fn drain_values(self, domain: KeyDomain) -> Vec<Value> {
        let key_value = |key: i128| match domain.units {
            Some(kind) if i64::try_from(key).is_err() && u64::try_from(key).is_err() => {
                Value::Utf8(kind.text_of_key(key).unwrap_or_default())
            }
            _ => int_key_value(key),
        };
        match self {
            Self::Texts(keys) => keys
                .into_normalized(domain.collation)
                .map(Value::Utf8)
                .collect(),
            Self::Few { .. } => self.few().map(key_value).collect(),
            Self::Ints(ints) => ints.set.into_iter().map(key_value).collect(),
            Self::Bitmap(bitmap) => bitmap_members(bitmap.min, &bitmap.bits)
                .map(key_value)
                .collect(),
            Self::Values(set) => set.into_iter().collect(),
            Self::Spelled(map) => map.into_values().collect(),
        }
    }
}

/// Every member a distinct bitmap holds, as the raw integer keys it packs.
///
/// Visits only the set bits (`trailing_zeros` plus clearing the lowest set
/// bit each step), not all 64 positions of every word: a bitmap sized to a
/// column's full range but holding a sparse subset - the common case for
/// one parallel morsel's own partial distinct set before it merges into the
/// group's - must not pay for the positions that are not there.
fn bitmap_members(min: i128, bits: &[u64]) -> impl Iterator<Item = i128> + '_ {
    bits.iter().enumerate().flat_map(move |(word_index, word)| {
        let mut remaining = *word;
        std::iter::from_fn(move || {
            if remaining == 0 {
                return None;
            }
            let bit = remaining.trailing_zeros();
            remaining &= remaining - 1;
            Some(
                min + i128::try_from(
                    word_index.saturating_mul(64) + usize::try_from(bit).expect("< 64"),
                )
                .expect("within the bitmap's own span"),
            )
        })
    })
}

/// A COUNT(DISTINCT) state's bitmap opened for a run of unchecked inserts:
/// a key inside the bitmap's window sets its bit with no test and no count,
/// so consecutive keys do not wait on each other's word loads or branch on
/// whether a key was new. The state's counts are stale until
/// [`AggregateState::settle_distinct_bits`] recounts the bitmap, which the
/// opener must call before anything else reads or inserts into the state.
pub(super) struct OpenDistinctBits<'a> {
    min: i128,
    bits: &'a mut [u64],
    /// Whether any key was set since the bitmap was opened.
    pub(super) touched: bool,
}

impl OpenDistinctBits<'_> {
    /// The bitmap's size in words: what settling it costs.
    pub(super) fn words(&self) -> usize {
        self.bits.len()
    }

    /// Sets `key`'s bit, or answers `false` with nothing changed for a key
    /// outside the window, which the caller inserts through the state.
    #[inline]
    pub(super) fn set(&mut self, key: i128) -> bool {
        let Ok(offset) = usize::try_from(key - self.min) else {
            return false;
        };
        let Some(word) = self.bits.get_mut(offset / 64) else {
            return false;
        };
        *word |= 1_u64 << (offset % 64);
        self.touched = true;
        true
    }
}

/// A COUNT(DISTINCT) state's text set taking one batch of values: each is
/// staged, and [`Self::finish`] inserts them together and counts the new
/// ones. The state's count is stale until then.
pub(super) struct TextStager<'a> {
    keys: &'a mut TextKeys,
    count: &'a mut u64,
    collation: Collation,
}

impl TextStager<'_> {
    pub(super) fn stage(&mut self, text: &str, memory: &MemoryTracker) -> Result<(), ExecError> {
        self.keys.stage(text, self.collation, memory)
    }

    pub(super) fn finish(self, memory: &MemoryTracker) -> Result<(), ExecError> {
        let added = self.keys.flush(memory)?;
        *self.count = self
            .count
            .checked_add(added)
            .ok_or(ExecError::NumericOverflow)?;
        Ok(())
    }
}

#[derive(Clone)]
pub(super) struct AggregateState {
    value: AggregateValue,
    seen: Option<DistinctSeen>,
    /// Copied from the aggregate this state accumulates, so the distinct set
    /// and the extreme comparison use the collation the plan resolved.
    collation: Collation,
    /// What the distinct set's integer keys stand for, when they are a
    /// DECIMAL or temporal column's packed units: set for a
    /// `COUNT(DISTINCT column)` of such a column, whose merge never reads
    /// a key back as a value.
    units: Option<UnitKind>,
    /// f64 of the current Minimum/Maximum extreme when known (typed path).
    /// Guides comparisons: strict f64 inequality between correctly-rounded
    /// values transfers to the exact ordering (rounding is monotone), so only
    /// f64 ties pay the full text/value comparison. Invalidated on merge.
    extreme_number: Option<f64>,
    /// Scaled integer units of the current extreme when it arrived through
    /// `update_extreme_units` (same column, same scale, so unit ordering IS
    /// the value ordering). Each cache describes the value only while the
    /// path that set it is the last to have replaced it: a per-row update or
    /// a merge drops these units, and a unit update drops the f64 guide.
    /// A batch that is not packed - a memtable row, a row under an older
    /// schema - takes the per-row update between packed batches, and units
    /// left from before it made a later batch compare against a value the
    /// state no longer held.
    extreme_units: Option<i128>,
    /// An integer SUM answered as a DECIMAL: the total accumulates as an
    /// integer and is spelled as a decimal when the group is finished.
    decimal_total: bool,
}

/// Exact decimal units: `i128` while a running total fits one, 512-bit past
/// it, so a SUM or AVG over DECIMAL values nearing 65 digits stays exact
/// rather than overflowing the narrow carrier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ExactUnits {
    Narrow(i128),
    /// Boxed: a total rarely overflows i128, and inline the wide carrier
    /// would grow every aggregate state, charged per group.
    Wide(Box<pintail_types::WideInt>),
}

impl ExactUnits {
    fn wide(&self) -> pintail_types::WideInt {
        match self {
            Self::Narrow(units) => pintail_types::WideInt::from_i128(*units),
            Self::Wide(units) => **units,
        }
    }

    /// `self + other`, widening where `i128` would overflow.
    fn plus(&self, other: &Self) -> Result<Self, ExecError> {
        if let (Self::Narrow(left), Self::Narrow(right)) = (self, other)
            && let Some(sum) = left.checked_add(*right)
        {
            return Ok(Self::Narrow(sum));
        }
        self.wide()
            .checked_add(other.wide())
            .map(|units| Self::Wide(Box::new(units)))
            .ok_or(ExecError::NumericOverflow)
    }

    /// Decimal text in units of `10^-scale`.
    fn parse(text: &str, scale: u8) -> Option<Self> {
        crate::batch::parse_decimal_scaled(text, scale)
            .map(Self::Narrow)
            .or_else(|| {
                pintail_types::parse_decimal_wide(text, scale)
                    .map(|units| Self::Wide(Box::new(units)))
            })
    }

    /// An integer in units of `10^-scale`.
    fn from_int(value: i128, scale: u8) -> Option<Self> {
        decimal_units_from_int(value, scale)
            .map(Self::Narrow)
            .or_else(|| {
                pintail_types::WideInt::from_i128(value)
                    .checked_mul(pintail_types::WideInt::pow10(u32::from(scale))?)
                    .map(|units| Self::Wide(Box::new(units)))
            })
    }

    /// The units as decimal text at `scale`.
    ///
    /// A total is not held to the 65 digits a column may declare: `MySQL`
    /// carries a decimal in nine groups of nine digits, the fraction in as
    /// many groups as its scale needs and the integer part in the rest, and
    /// a sum answers whatever those hold - a DECIMAL(65,30) column sums to
    /// 45 integer digits. Past them the total overflows.
    fn format(&self, scale: u8) -> Result<String, ExecError> {
        match self {
            Self::Narrow(units) => Ok(pintail_types::format_decimal_scaled(*units, scale)),
            Self::Wide(units) => {
                let fraction_groups = usize::from(scale).div_ceil(9);
                let integer_digits = 9 * 9_usize.saturating_sub(fraction_groups);
                if units.digits().saturating_sub(usize::from(scale)) > integer_digits {
                    return Err(ExecError::NumericOverflow);
                }
                Ok(pintail_types::format_decimal_wide(units, scale))
            }
        }
    }

    #[allow(clippy::cast_precision_loss)]
    fn to_f64(&self, scale: u8) -> f64 {
        match self {
            Self::Narrow(units) => *units as f64 / 10_f64.powi(i32::from(scale)),
            Self::Wide(units) => pintail_types::format_decimal_wide(units, scale)
                .parse()
                .unwrap_or(f64::NAN),
        }
    }

    /// The units as a plain integer, for a spill record.
    fn spilled(&self) -> String {
        match self {
            Self::Narrow(units) => units.to_string(),
            Self::Wide(units) => pintail_types::format_decimal_wide(units, 0),
        }
    }
}

#[derive(Clone)]
enum AggregateValue {
    Count(u64),
    Sum(Option<Value>),
    /// Exact decimal SUM carried as scaled integer units — accumulating
    /// i128 units replaces a parse-add-format round trip per row on the
    /// canonical text carrier (2026-08-02 phase-0 profile residue).
    DecimalSum {
        units: ExactUnits,
        scale: u8,
        /// Emit Float64 at finish (the bound aggregate type): the exact
        /// total converts with ONE correct rounding, unlike per-row f64
        /// accumulation (the Q4 canonical mismatch, 2026-08-02).
        float_output: bool,
    },
    /// The total of a SUM typed as a 64-bit integer, while it is outside
    /// that type: more rows may bring it back.
    WideIntegerSum {
        total: i128,
        unsigned: bool,
    },
    Average {
        sum: f64,
        count: u64,
    },
    /// Exact `MySQL` AVG over exact-numeric inputs: the running total is
    /// carried as integer units already widened to the RESULT scale
    /// (input scale + `div_precision_increment`), so `finish` is a single
    /// half-away-from-zero division by the row count.
    DecimalAverage {
        units: ExactUnits,
        scale: u8,
        count: u64,
    },
    Minimum(Option<Value>),
    Maximum(Option<Value>),
    /// `ANY_VALUE`: the first non-NULL value the group sees. `MySQL` does not
    /// define which row wins; clients emit this only for columns they know
    /// are functionally dependent on the grouping key.
    AnyValue(Option<Value>),
    /// Welford moments for `STDDEV`/`VARIANCE`. Summing squares and
    /// subtracting the mean at the end is one operation cheaper per row and
    /// catastrophically worse: on values far from zero the subtraction
    /// cancels away most of the significand. Welford costs an extra subtract
    /// and keeps full precision, which matters when the result lands in a
    /// dashboard beside the same column read from `MySQL`.
    Moments {
        count: u64,
        mean: f64,
        m2: f64,
        sample: bool,
        stddev: bool,
    },
    /// `JSON_OBJECTAGG`: each row contributes a one-member object, merged
    /// left to right. A repeated key keeps the last value, as `MySQL` does.
    JsonObjectAgg {
        members: serde_json::Map<String, serde_json::Value>,
    },
    /// `BIT_AND`/`BIT_OR`/`BIT_XOR`. `seen` exists because `MySQL` folds an
    /// empty group to the operation's identity rather than to NULL, so
    /// `BIT_AND` over no rows is all ones.
    BitFold {
        accumulator: u64,
        seen: bool,
    },
    BinaryBitFold {
        accumulator: Option<Vec<u8>>,
        width: u32,
        identity: u8,
    },
    GroupConcat {
        /// The collected rows, in arrival order.
        items: Vec<ConcatItem>,
        /// Join separator resolved at state creation.
        separator: String,
        /// Per-key `(ascending, value kind)` sort spec.
        order: Vec<(bool, pintail_sql::OrderValueKind)>,
    },
    JsonArrayAgg {
        /// Pre-rendered JSON fragments in input order (NULLs included).
        items: Vec<String>,
    },
}

/// The ORDER BY keys `GROUP_CONCAT` evaluated for one row. One key, the
/// usual count, is held in place: a vector per row was an allocation per
/// row for a single value.
#[derive(Clone)]
pub(super) enum ConcatKeys {
    None,
    One(Value),
    Many(Vec<Value>),
}

impl ConcatKeys {
    pub(super) fn from_values(mut keys: Vec<Value>) -> Self {
        match keys.len() {
            0 => Self::None,
            1 => Self::One(keys.pop().expect("one key")),
            _ => Self::Many(keys),
        }
    }

    fn get(&self, position: usize) -> &Value {
        match (self, position) {
            (Self::One(key), 0) => key,
            (Self::Many(keys), _) => keys.get(position).unwrap_or(&Value::Null),
            _ => &Value::Null,
        }
    }

    fn into_values(self) -> Vec<Value> {
        match self {
            Self::None => Vec::new(),
            Self::One(key) => vec![key],
            Self::Many(keys) => keys,
        }
    }

    /// Bytes the keys hold outside the item they sit in.
    fn held_bytes(&self) -> usize {
        match self {
            Self::None => 0,
            Self::One(key) => key.heap_bytes(),
            Self::Many(keys) => estimated_row_payload_bytes(keys),
        }
    }
}

/// One row a `GROUP_CONCAT` collected. The value is kept as it arrived,
/// which is what DISTINCT compares when two runs of a group merge; a text
/// value joins as itself, so only a number or a binary string carries a
/// rendering beside it. Holding every row's text twice, and reserving room
/// for sixty-four rows in every group, made a statement of many small
/// groups spill under a ceiling thousands of times its answer.
#[derive(Clone)]
struct ConcatItem {
    keys: ConcatKeys,
    value: Value,
    rendered: Option<Box<str>>,
}

impl ConcatItem {
    fn new(value: Value, keys: ConcatKeys) -> Result<Self, ExecError> {
        let rendered = match &value {
            Value::Utf8(_) | Value::Enum { .. } | Value::DecimalAverage(_) => None,
            other => Some(aggregate_string(other)?.into_boxed_str()),
        };
        Ok(Self {
            keys,
            value,
            rendered,
        })
    }

    /// The text the row joins as.
    fn text(&self) -> &str {
        match (&self.rendered, &self.value) {
            (Some(rendered), _) => rendered,
            (None, Value::Utf8(text) | Value::Enum { label: text, .. }) => text,
            (None, Value::DecimalAverage(average)) => &average.label,
            (None, _) => "",
        }
    }

    /// Bytes the item holds outside the vector it sits in.
    fn held_bytes(&self) -> usize {
        self.keys
            .held_bytes()
            .saturating_add(self.value.heap_bytes())
            .saturating_add(self.rendered.as_ref().map_or(0, |text| text.len()))
    }
}

impl AggregateState {
    pub(super) fn new(aggregate: &CompiledAggregate) -> Self {
        let value = match aggregate.function {
            AggregateFunction::Count => AggregateValue::Count(0),
            AggregateFunction::Sum => AggregateValue::Sum(None),
            AggregateFunction::Average => match decimal_average_scale(aggregate) {
                Some(scale) => AggregateValue::DecimalAverage {
                    units: ExactUnits::Narrow(0),
                    scale,
                    count: 0,
                },
                None => AggregateValue::Average { sum: 0.0, count: 0 },
            },
            AggregateFunction::Minimum => AggregateValue::Minimum(None),
            AggregateFunction::Maximum => AggregateValue::Maximum(None),
            AggregateFunction::GroupConcat => AggregateValue::GroupConcat {
                items: Vec::new(),
                separator: aggregate.separator.clone(),
                order: aggregate
                    .order_within
                    .iter()
                    .map(|(_, ascending, kind)| (*ascending, *kind))
                    .collect(),
            },
            AggregateFunction::JsonArrayAgg => AggregateValue::JsonArrayAgg { items: Vec::new() },
            AggregateFunction::JsonObjectAgg => AggregateValue::JsonObjectAgg {
                members: serde_json::Map::new(),
            },
            AggregateFunction::AnyValue => AggregateValue::AnyValue(None),
            AggregateFunction::StdDev { sample } => AggregateValue::Moments {
                count: 0,
                mean: 0.0,
                m2: 0.0,
                sample,
                stddev: true,
            },
            AggregateFunction::Variance { sample } => AggregateValue::Moments {
                count: 0,
                mean: 0.0,
                m2: 0.0,
                sample,
                stddev: false,
            },
            AggregateFunction::BitAnd | AggregateFunction::BitOr | AggregateFunction::BitXor
                if aggregate.data_type == Some(DataType::Binary) =>
            {
                AggregateValue::BinaryBitFold {
                    accumulator: None,
                    width: aggregate.binary_width.unwrap_or(u32::MAX),
                    identity: if aggregate.function == AggregateFunction::BitAnd {
                        0xff
                    } else {
                        0
                    },
                }
            }
            AggregateFunction::BitAnd => AggregateValue::BitFold {
                accumulator: u64::MAX,
                seen: false,
            },
            AggregateFunction::BitOr | AggregateFunction::BitXor => AggregateValue::BitFold {
                accumulator: 0,
                seen: false,
            },
        };
        Self {
            collation: aggregate.collation,
            units: distinct_unit_kind(aggregate),
            value,
            seen: aggregate.distinct.then(DistinctSeen::empty),
            extreme_number: None,
            extreme_units: None,
            decimal_total: decimal_integer_total(aggregate),
        }
    }

    pub(super) fn update(
        &mut self,
        aggregate: &CompiledAggregate,
        value: &Value,
        memory: &MemoryTracker,
    ) -> Result<(), ExecError> {
        self.update_with_number(aggregate, value, None, memory)
    }

    /// Takes one key from another state's distinct set, counting it once
    /// if this state has not seen it. The key is already normalized, so it
    /// bypasses the distinct check that would normalize it again; a merge
    /// that replayed keys through [`Self::update`] counted every text value
    /// a second time whenever a group met itself across two spill runs or
    /// two parallel partials.
    fn absorb_distinct(
        &mut self,
        aggregate: &CompiledAggregate,
        key: &Value,
        memory: &MemoryTracker,
    ) -> Result<(), ExecError> {
        let Some(seen) = &mut self.seen else {
            return self.update(aggregate, key, memory);
        };
        // A replayed key is the value itself, and takes the same path a
        // row's value does. A unit key is not the value, and is spelled
        // below.
        if self.units.is_none() && replays_keys(aggregate) {
            return self.update(aggregate, key, memory);
        }
        let domain = KeyDomain {
            collation: self.collation,
            units: self.units,
            replays: false,
        };
        if !seen.absorb(key.clone(), memory, domain)? {
            return Ok(());
        }
        // A unit key is not the value: a SUM or an AVG adds the canonical
        // text the key stands for, as it adds a row that arrives as text.
        let spelled = match (self.units, int_distinct_key(key)) {
            (Some(kind), Some(units)) if aggregate.function != AggregateFunction::Count => {
                Some(Value::Utf8(kind.text_of_key(units).ok_or(
                    ExecError::InvalidBatch("a distinct unit key outside its column's type"),
                )?))
            }
            _ => None,
        };
        let key = spelled.as_ref().unwrap_or(key);
        let seen = self.seen.take();
        let result = self.update(aggregate, key, memory);
        self.seen = seen;
        result
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn update_with_number(
        &mut self,
        aggregate: &CompiledAggregate,
        value: &Value,
        number: Option<f64>,
        memory: &MemoryTracker,
    ) -> Result<(), ExecError> {
        // JSON_ARRAYAGG collects NULLs as JSON nulls, so it intercepts
        // ahead of the NULL skip every other aggregate relies on.
        // Like JSON_ARRAYAGG, this runs ahead of the NULL skip: MySQL keeps a
        // NULL value in the object rather than dropping the member.
        if let AggregateValue::JsonObjectAgg { members } = &mut self.value {
            // The bound expression already rendered JSON_OBJECT(k, v), so
            // this text IS the object. Running it back through
            // json_value_of would wrap it as a JSON *string*, the object
            // parse would fail, and every group answered {}.
            let fragment = match value {
                Value::Utf8(text) => text.clone(),
                Value::DecimalAverage(average) => {
                    let text = &average.label;
                    text.clone()
                }
                other => {
                    crate::expression::mysql_json_text(&crate::expression::json_value_of(other))
                }
            };
            if let Ok(serde_json::Value::Object(pair)) =
                serde_json::from_str::<serde_json::Value>(&fragment)
            {
                for (key, entry) in pair {
                    memory.reserve(key.len().saturating_add(16))?;
                    members.insert(key, entry);
                }
            }
            return Ok(());
        }
        if let AggregateValue::JsonArrayAgg { items } = &mut self.value {
            let fragment = crate::expression::json_scalar_text(
                &crate::expression::json_value_of_typed(value, aggregate.input_type)?,
            );
            reserve_vec_elements(items, 1, 64, memory)?;
            memory.reserve(fragment.len())?;
            items.push(fragment);
            return Ok(());
        }
        if matches!(value, Value::Null) {
            return Ok(());
        }
        if let Some(seen) = &mut self.seen
            && !seen.insert_value(
                value,
                memory,
                KeyDomain {
                    collation: self.collation,
                    units: self.units,
                    // A set keyed by units reads each key back as the
                    // text it stands for, so it never keeps spellings.
                    replays: self.units.is_none() && replays_keys(aggregate),
                },
            )?
        {
            return Ok(());
        }
        // Decimal-typed SUM accumulates scaled units exactly: morph into the
        // unit state on the first value instead of parsing and reformatting
        // canonical text per row.
        if aggregate.function == AggregateFunction::Sum
            && aggregate.sum_carrier.is_none()
            && let Some(DataType::Decimal { scale, .. }) = aggregate.data_type
        {
            let units = match value {
                Value::Utf8(text) => ExactUnits::parse(text, scale),
                Value::DecimalAverage(average) => ExactUnits::parse(&average.label, scale),
                Value::Boolean(flag) => ExactUnits::from_int(i128::from(*flag), scale),
                Value::Int64(signed) => ExactUnits::from_int(i128::from(*signed), scale),
                Value::UInt64(unsigned) => ExactUnits::from_int(i128::from(*unsigned), scale),
                // The binder types a SUM as DECIMAL only over exact numbers,
                // and each of those arrives as one of the kinds above. Any
                // other kind is a typing defect, named as one instead of
                // being reported to the reader as an overflow of their data.
                Value::Null | Value::Float64(_) | Value::Binary(_) | Value::Enum { .. } => {
                    return Err(ExecError::InvalidBatch(
                        "a DECIMAL sum met a value that is not an exact number",
                    ));
                }
            }
            .ok_or(ExecError::NumericOverflow)?;
            return self.update_decimal_sum_exact(units, scale, false);
        }
        // An integer-typed SUM keeps its exact total: see `add_integer_exact`.
        if aggregate.function == AggregateFunction::Sum
            && let Some(unsigned) = integer_sum_carrier(aggregate)
            && (self.decimal_total
                || matches!(
                    self.value,
                    AggregateValue::Sum(_) | AggregateValue::WideIntegerSum { .. }
                ))
        {
            let amount = if unsigned {
                i128::from(mysql_u64(value)?)
            } else {
                i128::from(mysql_i64(value)?)
            };
            return self.add_integer_exact(amount, unsigned);
        }
        match &mut self.value {
            // Handled by the early return above, before the NULL skip.
            AggregateValue::JsonObjectAgg { .. } => {}
            AggregateValue::Count(count) => {
                *count = count.checked_add(1).ok_or(ExecError::NumericOverflow)?;
            }
            AggregateValue::AnyValue(slot) => {
                if slot.is_none() {
                    replace_retained_value(slot, value.clone(), memory)?;
                }
            }
            AggregateValue::Moments {
                count, mean, m2, ..
            } => {
                let observation = number.map_or_else(|| mysql_f64(value), Ok)?;
                *count = count.checked_add(1).ok_or(ExecError::NumericOverflow)?;
                #[allow(clippy::cast_precision_loss)]
                let n = *count as f64;
                (*mean, *m2) = variance_step(n, *mean, *m2, observation);
                // Values near the f64 ceiling drive delta to infinity and m2
                // to -infinity, which would surface as a negative variance
                // or a NaN standard deviation. Average and Sum already
                // reject non-finite intermediates; so does this.
                if !mean.is_finite() || !m2.is_finite() {
                    return Err(ExecError::NumericOverflow);
                }
            }
            AggregateValue::BinaryBitFold {
                accumulator, width, ..
            } => {
                if *width > 511 {
                    return Err(ExecError::BinaryBitwiseAggregateWidth);
                }
                let Value::Binary(bytes) = value else {
                    return Err(ExecError::InvalidExpressionType);
                };
                update_binary_bit_fold(accumulator, bytes, aggregate.function, memory)?;
            }
            AggregateValue::BitFold { accumulator, seen } => {
                // MySQL coerces the argument to BIGINT UNSIGNED before
                // folding, so a signed or textual input reinterprets rather
                // than erroring.
                let bits = mysql_u64(value).unwrap_or_else(|_| {
                    mysql_i64(value).map_or(0, |signed| u64::from_ne_bytes(signed.to_ne_bytes()))
                });
                *accumulator = match aggregate.function {
                    AggregateFunction::BitAnd => *accumulator & bits,
                    AggregateFunction::BitXor => *accumulator ^ bits,
                    _ => *accumulator | bits,
                };
                *seen = true;
            }
            // Taken by the integer SUM branch above.
            AggregateValue::WideIntegerSum { .. } => {
                return Err(ExecError::InvalidPhysicalPlan(
                    "integer sum updated outside its exact path",
                ));
            }
            AggregateValue::DecimalSum { units, scale, .. } => {
                let text = match value {
                    Value::Utf8(text) => text.as_str(),
                    Value::DecimalAverage(average) => {
                        let text = &average.label;
                        text.as_str()
                    }
                    _ => {
                        return Err(ExecError::InvalidPhysicalPlan(
                            "decimal sum updated with a non-text value",
                        ));
                    }
                };
                let scaled = ExactUnits::parse(text, *scale).ok_or(ExecError::NumericOverflow)?;
                *units = units.plus(&scaled)?;
            }
            AggregateValue::Sum(sum) => {
                *sum = Some(if let Some(number) = number {
                    let result = sum.take().map_or(Ok(0.0), |value| mysql_f64(&value))? + number;
                    if !result.is_finite() {
                        return Err(ExecError::NumericOverflow);
                    }
                    Value::float64(result)
                } else {
                    add_aggregate_value(sum.take(), value, aggregate.data_type)?
                });
            }
            AggregateValue::Average { sum, count } => {
                *sum += number.map_or_else(|| mysql_f64(value), Ok)?;
                if !sum.is_finite() {
                    return Err(ExecError::NumericOverflow);
                }
                *count = count.checked_add(1).ok_or(ExecError::NumericOverflow)?;
            }
            AggregateValue::DecimalAverage {
                units,
                scale,
                count,
            } => {
                // Typed lanes deliver the row through `number` with a
                // sentinel value; everything else arrives as the real Value.
                let scaled = if let Some(number) = number {
                    exact_decimal_units_from_f64(number, *scale).map(ExactUnits::Narrow)
                } else {
                    match value {
                        Value::Utf8(text) => ExactUnits::parse(text, *scale),
                        Value::DecimalAverage(average) => ExactUnits::parse(&average.label, *scale),
                        Value::Boolean(flag) => ExactUnits::from_int(i128::from(*flag), *scale),
                        Value::Int64(signed) => ExactUnits::from_int(i128::from(*signed), *scale),
                        Value::UInt64(unsigned) => {
                            ExactUnits::from_int(i128::from(*unsigned), *scale)
                        }
                        _ => None,
                    }
                };
                let scaled = scaled.ok_or(ExecError::NumericOverflow)?;
                *units = units.plus(&scaled)?;
                *count = count.checked_add(1).ok_or(ExecError::NumericOverflow)?;
            }
            AggregateValue::Minimum(minimum) => {
                let replace = match minimum.as_ref() {
                    Some(current) => match (number, self.extreme_number) {
                        (Some(candidate), Some(extreme)) if candidate < extreme => true,
                        (Some(candidate), Some(extreme)) if candidate > extreme => false,
                        _ => {
                            compare_aggregate_values(
                                value,
                                current,
                                aggregate.data_type,
                                self.collation,
                            )? == Ordering::Less
                        }
                    },
                    None => true,
                };
                if replace {
                    replace_retained_value(minimum, value.clone(), memory)?;
                    self.extreme_number = number;
                    self.extreme_units = None;
                }
            }
            AggregateValue::Maximum(maximum) => {
                let replace = match maximum.as_ref() {
                    Some(current) => match (number, self.extreme_number) {
                        (Some(candidate), Some(extreme)) if candidate > extreme => true,
                        (Some(candidate), Some(extreme)) if candidate < extreme => false,
                        _ => {
                            compare_aggregate_values(
                                value,
                                current,
                                aggregate.data_type,
                                self.collation,
                            )? == Ordering::Greater
                        }
                    },
                    None => true,
                };
                if replace {
                    replace_retained_value(maximum, value.clone(), memory)?;
                    self.extreme_number = number;
                    self.extreme_units = None;
                }
            }
            AggregateValue::GroupConcat { items, .. } => {
                let item = ConcatItem::new(value.clone(), ConcatKeys::None)?;
                reserve_vec_elements(items, 1, 0, memory)?;
                memory.reserve(item.held_bytes())?;
                items.push(item);
            }
            // Handled by the intercept above the NULL skip.
            AggregateValue::JsonArrayAgg { .. } => {
                return Err(ExecError::InvalidPhysicalPlan(
                    "json-array-agg update bypassed its intercept",
                ));
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn merge(
        &mut self,
        aggregate: &CompiledAggregate,
        mut other: Self,
        memory: &MemoryTracker,
    ) -> Result<(), ExecError> {
        // Merging may replace the extreme through the Value path; the cached
        // f64 guide is conservative-invalidated rather than tracked.
        self.extreme_number = None;
        self.extreme_units = None;
        if let AggregateValue::GroupConcat { items, .. } = other.value {
            for item in items {
                self.update_group_concat(item.value, item.keys, memory)?;
            }
            return Ok(());
        }
        if aggregate.distinct {
            if let Some(mut seen) = other.seen.take() {
                // COUNT(DISTINCT) over integer sets: each key new to this
                // set counts once, which is what absorbing it did.
                if let (AggregateValue::Count(count), Some(mine)) =
                    (&mut self.value, &mut self.seen)
                {
                    let domain = KeyDomain {
                        collation: self.collation,
                        units: self.units,
                        replays: false,
                    };
                    match mine.union_ints(seen, memory, domain)? {
                        Ok(added) => {
                            *count = count.checked_add(added).ok_or(ExecError::NumericOverflow)?;
                            return Ok(());
                        }
                        Err(returned) => seen = returned,
                    }
                }
                let domain = KeyDomain {
                    collation: self.collation,
                    units: self.units,
                    replays: false,
                };
                for key in seen.drain_values(domain) {
                    self.absorb_distinct(aggregate, &key, memory)?;
                }
            }
            return Ok(());
        }
        // Two integer-typed SUMs add exactly, whichever of them has left
        // 64 bits on the way.
        let other_value = match (integer_sum_carrier(aggregate), other.value) {
            (Some(unsigned), AggregateValue::WideIntegerSum { total, .. })
                if aggregate.function == AggregateFunction::Sum =>
            {
                return self.add_integer_exact(total, unsigned);
            }
            (Some(unsigned), AggregateValue::Sum(Some(right)))
                if aggregate.function == AggregateFunction::Sum
                    && (self.decimal_total
                        || matches!(
                            self.value,
                            AggregateValue::Sum(_) | AggregateValue::WideIntegerSum { .. }
                        )) =>
            {
                let amount = if unsigned {
                    i128::from(mysql_u64(&right)?)
                } else {
                    i128::from(mysql_i64(&right)?)
                };
                return self.add_integer_exact(amount, unsigned);
            }
            (_, value) => value,
        };
        match (&mut self.value, other_value) {
            (
                AggregateValue::JsonArrayAgg { items: left },
                AggregateValue::JsonArrayAgg { items: right },
            ) => {
                reserve_vec_elements(left, right.len(), 0, memory)?;
                left.extend(right);
            }

            (AggregateValue::Count(left), AggregateValue::Count(right)) => {
                *left = left.checked_add(right).ok_or(ExecError::NumericOverflow)?;
            }
            (AggregateValue::Sum(left), AggregateValue::Sum(Some(right))) => {
                *left = Some(add_aggregate_value(
                    left.take(),
                    &right,
                    aggregate.data_type,
                )?);
            }
            (
                AggregateValue::Sum(_)
                | AggregateValue::DecimalSum { .. }
                | AggregateValue::WideIntegerSum { .. },
                AggregateValue::Sum(None),
            )
            | (AggregateValue::Minimum(_), AggregateValue::Minimum(None))
            | (AggregateValue::Maximum(_), AggregateValue::Maximum(None)) => {}
            (
                AggregateValue::DecimalSum { units: left, .. },
                AggregateValue::DecimalSum { units: right, .. },
            ) => {
                *left = left.plus(&right)?;
            }
            (
                value @ AggregateValue::Sum(None),
                AggregateValue::DecimalSum {
                    units,
                    scale,
                    float_output,
                },
            ) => {
                *value = AggregateValue::DecimalSum {
                    units,
                    scale,
                    float_output,
                };
            }
            (AggregateValue::DecimalSum { units, scale, .. }, AggregateValue::Sum(Some(right))) => {
                let scaled = ExactUnits::parse(
                    match &right {
                        Value::Utf8(text) => text,
                        Value::DecimalAverage(average) => &average.label,
                        _ => {
                            return Err(ExecError::InvalidPhysicalPlan(
                                "decimal sum merged with a non-text sum",
                            ));
                        }
                    },
                    *scale,
                )
                .ok_or(ExecError::NumericOverflow)?;
                *units = units.plus(&scaled)?;
            }
            (
                AggregateValue::DecimalAverage {
                    units: left_units,
                    scale: left_scale,
                    count: left_count,
                },
                AggregateValue::DecimalAverage {
                    units: right_units,
                    scale: right_scale,
                    count: right_count,
                },
            ) => {
                if left_scale != &right_scale {
                    return Err(ExecError::InvalidPhysicalPlan(
                        "decimal average merged across scales",
                    ));
                }
                *left_units = left_units.plus(&right_units)?;
                *left_count = left_count
                    .checked_add(right_count)
                    .ok_or(ExecError::NumericOverflow)?;
            }
            (
                AggregateValue::Average {
                    sum: left_sum,
                    count: left_count,
                },
                AggregateValue::Average {
                    sum: right_sum,
                    count: right_count,
                },
            ) => {
                *left_sum += right_sum;
                if !left_sum.is_finite() {
                    return Err(ExecError::NumericOverflow);
                }
                *left_count = left_count
                    .checked_add(right_count)
                    .ok_or(ExecError::NumericOverflow)?;
            }
            (AggregateValue::Minimum(left), AggregateValue::Minimum(Some(right))) => {
                let replace = match left.as_ref() {
                    Some(current) => {
                        compare_aggregate_values(
                            &right,
                            current,
                            aggregate.data_type,
                            self.collation,
                        )? == Ordering::Less
                    }
                    None => true,
                };
                if replace {
                    replace_retained_value(left, right, memory)?;
                }
            }
            (AggregateValue::Maximum(left), AggregateValue::Maximum(Some(right))) => {
                let replace = match left.as_ref() {
                    Some(current) => {
                        compare_aggregate_values(
                            &right,
                            current,
                            aggregate.data_type,
                            self.collation,
                        )? == Ordering::Greater
                    }
                    None => true,
                };
                if replace {
                    replace_retained_value(left, right, memory)?;
                }
            }
            (AggregateValue::AnyValue(left), AggregateValue::AnyValue(right)) => {
                // Any one value satisfies ANY_VALUE, so an existing one wins
                // and an empty side takes the other's.
                if left.is_none()
                    && let Some(value) = right
                {
                    replace_retained_value(left, value, memory)?;
                }
            }
            (
                AggregateValue::BinaryBitFold {
                    accumulator, width, ..
                },
                AggregateValue::BinaryBitFold {
                    accumulator: other, ..
                },
            ) => {
                if *width > 511 {
                    return Err(ExecError::BinaryBitwiseAggregateWidth);
                }
                if let Some(other) = other {
                    update_binary_bit_fold(accumulator, &other, aggregate.function, memory)?;
                }
            }
            (
                AggregateValue::BitFold { accumulator, seen },
                AggregateValue::BitFold {
                    accumulator: other,
                    seen: other_seen,
                },
            ) => {
                // The identity of an unseen side would corrupt the fold —
                // all-ones for BIT_AND — so an empty side is skipped rather
                // than combined.
                if other_seen {
                    if *seen {
                        *accumulator = match aggregate.function {
                            AggregateFunction::BitAnd => *accumulator & other,
                            AggregateFunction::BitXor => *accumulator ^ other,
                            _ => *accumulator | other,
                        };
                    } else {
                        *accumulator = other;
                        *seen = true;
                    }
                }
            }
            (
                AggregateValue::Moments {
                    count, mean, m2, ..
                },
                AggregateValue::Moments {
                    count: other_count,
                    mean: other_mean,
                    m2: other_m2,
                    ..
                },
            ) => {
                // Chan's parallel form. Adding m2 directly would be wrong:
                // the combined spread includes the distance between the two
                // means, which neither partial state carries.
                if other_count > 0 {
                    let total = count
                        .checked_add(other_count)
                        .ok_or(ExecError::NumericOverflow)?;
                    #[allow(clippy::cast_precision_loss)]
                    let (left_n, right_n, total_n) =
                        (*count as f64, other_count as f64, total as f64);
                    let delta = other_mean - *mean;
                    *mean = (left_n * *mean + right_n * other_mean) / total_n;
                    *m2 += other_m2 + delta * delta * left_n * right_n / total_n;
                    *count = total;
                    if !mean.is_finite() || !m2.is_finite() {
                        return Err(ExecError::NumericOverflow);
                    }
                }
            }
            _ => {
                return Err(ExecError::InvalidPhysicalPlan(
                    "aggregate states have incompatible merge shapes",
                ));
            }
        }
        Ok(())
    }

    /// The dense count lane already resolved its aggregate once per batch.
    pub(super) fn add_dense_count(&mut self, amount: u64) -> Result<(), ExecError> {
        let AggregateValue::Count(count) = &mut self.value else {
            return Err(ExecError::InvalidPhysicalPlan(
                "dense count requires a count state",
            ));
        };
        *count = count
            .checked_add(amount)
            .ok_or(ExecError::NumericOverflow)?;
        Ok(())
    }

    /// Folds `observations`, in row order, into a double SUM, AVG,
    /// `STDDEV`/`VARIANCE` or an integer `BIT_*`, with exactly the
    /// operations the per-row update performs one row at a time: the same
    /// additions in the same order, so the result is the same to the bit.
    /// `Ok(false)`, with nothing applied, for any other state.
    ///
    /// A non-finite running value is an overflow there as soon as it
    /// appears; here it is caught once the batch is folded, which errors
    /// the same query, since a non-finite double never returns to finite
    /// by adding finite values to it or by Welford's update.
    pub(super) fn fold_observations(
        &mut self,
        observations: impl Iterator<Item = f64>,
    ) -> Result<bool, ExecError> {
        if self.seen.is_some() {
            return Ok(false);
        }
        match &mut self.value {
            AggregateValue::Sum(sum) => {
                let mut total = match sum.as_ref() {
                    Some(value) => mysql_f64(value)?,
                    None => 0.0,
                };
                let mut any = false;
                for observation in observations {
                    total += observation;
                    any = true;
                }
                if any {
                    if !total.is_finite() {
                        return Err(ExecError::NumericOverflow);
                    }
                    *sum = Some(Value::float64(total));
                }
            }
            AggregateValue::Average { sum, count } => {
                let mut total = *sum;
                let mut rows = *count;
                for observation in observations {
                    total += observation;
                    rows += 1;
                }
                if !total.is_finite() {
                    return Err(ExecError::NumericOverflow);
                }
                *sum = total;
                *count = rows;
            }
            AggregateValue::Moments {
                count, mean, m2, ..
            } => {
                let (mut rows, mut running_mean, mut running_m2) = (*count, *mean, *m2);
                for observation in observations {
                    rows += 1;
                    #[allow(clippy::cast_precision_loss)]
                    let n = rows as f64;
                    (running_mean, running_m2) =
                        variance_step(n, running_mean, running_m2, observation);
                }
                if !running_mean.is_finite() || !running_m2.is_finite() {
                    return Err(ExecError::NumericOverflow);
                }
                (*count, *mean, *m2) = (rows, running_mean, running_m2);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Folds integer bit patterns into a `BIT_AND`/`BIT_OR`/`BIT_XOR`, as
    /// the per-row update does with each row's `BIGINT UNSIGNED` reading.
    /// `Ok(false)`, with nothing applied, for any other state.
    pub(super) fn fold_bits(
        &mut self,
        function: AggregateFunction,
        bits: impl Iterator<Item = u64>,
    ) -> bool {
        if self.seen.is_some() {
            return false;
        }
        let AggregateValue::BitFold { accumulator, seen } = &mut self.value else {
            return false;
        };
        for value in bits {
            *accumulator = match function {
                AggregateFunction::BitAnd => *accumulator & value,
                AggregateFunction::BitXor => *accumulator ^ value,
                _ => *accumulator | value,
            };
            *seen = true;
        }
        true
    }

    /// Packed signed SUM keeps the per-row update's total and NULL state.
    pub(super) fn add_dense_signed(&mut self, amount: i64) -> Result<(), ExecError> {
        if self.decimal_total {
            return self.add_decimal_total(i128::from(amount));
        }
        match &mut self.value {
            AggregateValue::Sum(Some(Value::Int64(total))) => {
                if let Some(sum) = total.checked_add(amount) {
                    *total = sum;
                    return Ok(());
                }
            }
            value @ AggregateValue::Sum(None) => {
                *value = AggregateValue::Sum(Some(Value::Int64(amount)));
                return Ok(());
            }
            _ => {}
        }
        self.add_integer_exact(i128::from(amount), false)
    }

    /// Packed unsigned SUM keeps the per-row update's total and NULL state.
    pub(super) fn add_dense_unsigned(&mut self, amount: u64) -> Result<(), ExecError> {
        if self.decimal_total {
            return self.add_decimal_total(i128::from(amount));
        }
        match &mut self.value {
            AggregateValue::Sum(Some(Value::UInt64(total))) => {
                if let Some(sum) = total.checked_add(amount) {
                    *total = sum;
                    return Ok(());
                }
            }
            value @ AggregateValue::Sum(None) => {
                *value = AggregateValue::Sum(Some(Value::UInt64(amount)));
                return Ok(());
            }
            _ => {}
        }
        self.add_integer_exact(i128::from(amount), true)
    }

    /// Adds `amount` to a SUM typed as a 64-bit integer, keeping the exact
    /// total.
    ///
    /// `MySQL` sums integers into a DECIMAL, so a running total that leaves
    /// 64 bits and comes back - the largest value, then 1, then -1 - is an
    /// ordinary answer there. Checking every addition against the carrier
    /// refused such a total, and refused or answered it depending on which
    /// rows a batch, a morsel or a segment happened to add first. The total
    /// is kept in 128 bits once it leaves the carrier and judged once, when
    /// the group is finished.
    pub(super) fn add_integer_exact(
        &mut self,
        amount: i128,
        unsigned: bool,
    ) -> Result<(), ExecError> {
        if self.decimal_total {
            return self.add_decimal_total(amount);
        }
        let held = match &self.value {
            AggregateValue::Sum(None) => 0,
            AggregateValue::Sum(Some(Value::Int64(total))) => i128::from(*total),
            AggregateValue::Sum(Some(Value::UInt64(total))) => i128::from(*total),
            AggregateValue::WideIntegerSum { total, .. } => *total,
            _ => {
                return Err(ExecError::InvalidPhysicalPlan(
                    "integer sum requires a matching integer state",
                ));
            }
        };
        let total = held.checked_add(amount).ok_or(ExecError::NumericOverflow)?;
        self.value = match integer_sum_value(total, unsigned) {
            Some(value) => AggregateValue::Sum(Some(value)),
            None => AggregateValue::WideIntegerSum { total, unsigned },
        };
        Ok(())
    }

    /// The total so far of an integer SUM answered as a DECIMAL, where 64
    /// bits hold it. `None` for every other state, an empty one included.
    pub(super) fn whole_total(&self) -> Option<i64> {
        match &self.value {
            AggregateValue::DecimalSum {
                units: ExactUnits::Narrow(total),
                scale: 0,
                ..
            } if self.decimal_total => i64::try_from(*total).ok(),
            _ => None,
        }
    }

    /// The `GROUP_CONCAT` of the rows folded so far, read without consuming
    /// the state: a running window asks after every peer group, and
    /// cloning the collected items to finish them cost each row the whole
    /// frame. Joining stops once the session's byte ceiling is passed, so a
    /// row pays at most that ceiling. `None` for every other state, and for
    /// a `GROUP_CONCAT` that sorts its items or has a distinct set, which
    /// finish as usual.
    pub(super) fn running_concat(
        &self,
        memory: &MemoryTracker,
    ) -> Option<Result<Value, ExecError>> {
        let AggregateValue::GroupConcat {
            items, separator, ..
        } = &self.value
        else {
            return None;
        };
        if !matches!(&self.value, AggregateValue::GroupConcat { order, .. } if order.is_empty())
            || self.seen.is_some()
        {
            return None;
        }
        if items.is_empty() {
            return Some(Ok(Value::Null));
        }
        let limit = SESSION_GROUP_CONCAT_MAX_LEN.get();
        // Measured, and reserved, before the string is built.
        let mut bytes = 0_usize;
        let mut taken = 0;
        for (position, item) in items.iter().enumerate() {
            if position > 0 {
                bytes = bytes.saturating_add(separator.len());
            }
            bytes = bytes.saturating_add(item.text().len());
            taken = position + 1;
            if bytes > limit {
                break;
            }
        }
        count_concat_items(taken);
        if let Err(error) = memory.reserve(bytes) {
            return Some(Err(error));
        }
        let mut joined = String::with_capacity(bytes);
        for (position, item) in items.iter().take(taken).enumerate() {
            if position > 0 {
                joined.push_str(separator);
            }
            joined.push_str(item.text());
        }
        // MySQL truncates at the session's byte ceiling and raises warning
        // 1260 for each group that was cut.
        if joined.len() > limit {
            let mut cut = limit;
            while !joined.is_char_boundary(cut) {
                cut -= 1;
            }
            joined.truncate(cut);
            SESSION_GROUP_CONCAT_WARNINGS
                .set(SESSION_GROUP_CONCAT_WARNINGS.get().saturating_add(1));
        }
        Some(Ok(Value::Utf8(joined)))
    }

    /// Adds `amount` to an integer SUM answered as a DECIMAL: its total is
    /// the scale-0 units of that decimal, the state a decimal column's SUM
    /// keeps, so every fold and finish that reads units reads this one too.
    #[inline]
    fn add_decimal_total(&mut self, amount: i128) -> Result<(), ExecError> {
        if let AggregateValue::DecimalSum {
            units: ExactUnits::Narrow(total),
            scale: 0,
            ..
        } = &mut self.value
            && let Some(sum) = total.checked_add(amount)
        {
            *total = sum;
            return Ok(());
        }
        self.update_decimal_sum_units(amount, 0, false)
    }

    /// Exact decimal SUM on scaled integer units: no text parse, no text
    /// format until `finish`. The state lazily morphs from `Sum(None)` on
    /// the first unit-borne update.
    pub(super) fn update_decimal_sum_units(
        &mut self,
        units: i128,
        scale: u8,
        float_output: bool,
    ) -> Result<(), ExecError> {
        self.update_decimal_sum_exact(ExactUnits::Narrow(units), scale, float_output)
    }

    fn update_decimal_sum_exact(
        &mut self,
        units: ExactUnits,
        scale: u8,
        float_output: bool,
    ) -> Result<(), ExecError> {
        match &mut self.value {
            AggregateValue::DecimalSum {
                units: total,
                scale: existing,
                ..
            } if *existing == scale => {
                *total = total.plus(&units)?;
                Ok(())
            }
            value @ AggregateValue::Sum(None) => {
                *value = AggregateValue::DecimalSum {
                    units,
                    scale,
                    float_output,
                };
                Ok(())
            }
            _ => Err(ExecError::InvalidPhysicalPlan(
                "decimal unit sum applied to an incompatible aggregate state",
            )),
        }
    }

    /// `GROUP_CONCAT` update carrying the aggregate-local ORDER BY keys
    /// evaluated for this row.
    pub(super) fn update_group_concat(
        &mut self,
        value: Value,
        keys: ConcatKeys,
        memory: &MemoryTracker,
    ) -> Result<(), ExecError> {
        if matches!(value, Value::Null) {
            return Ok(());
        }
        if let Some(seen) = &mut self.seen
            && !seen.insert_value(
                &value,
                memory,
                KeyDomain {
                    collation: self.collation,
                    units: self.units,
                    replays: false,
                },
            )?
        {
            return Ok(());
        }
        let AggregateValue::GroupConcat { items, .. } = &mut self.value else {
            return Err(ExecError::InvalidPhysicalPlan(
                "group-concat update applied to an incompatible aggregate state",
            ));
        };
        let item = ConcatItem::new(value, keys)?;
        reserve_vec_elements(items, 1, 0, memory)?;
        memory.reserve(item.held_bytes())?;
        items.push(item);
        Ok(())
    }

    /// Exact decimal AVG on scaled integer units already widened to the
    /// result scale.
    pub(super) fn update_decimal_average_units(
        &mut self,
        units: i128,
        scale: u8,
    ) -> Result<(), ExecError> {
        match &mut self.value {
            AggregateValue::DecimalAverage {
                units: total,
                scale: existing,
                count,
            } if *existing == scale => {
                *total = total.plus(&ExactUnits::Narrow(units))?;
                *count = count.checked_add(1).ok_or(ExecError::NumericOverflow)?;
                Ok(())
            }
            _ => Err(ExecError::InvalidPhysicalPlan(
                "decimal unit average applied to an incompatible aggregate state",
            )),
        }
    }

    /// Exact decimal AVG on a partial total of `rows` values, each in units
    /// `digits` places short of the result scale. Widening the total once
    /// gives the same exact number as widening every value and adding them.
    pub(super) fn add_decimal_average_partial(
        &mut self,
        units: i128,
        digits: u8,
        scale: u8,
        rows: u64,
    ) -> Result<(), ExecError> {
        match &mut self.value {
            AggregateValue::DecimalAverage {
                units: total,
                scale: existing,
                count,
            } if *existing == scale => {
                let widened =
                    ExactUnits::from_int(units, digits).ok_or(ExecError::NumericOverflow)?;
                *total = total.plus(&widened)?;
                *count = count.checked_add(rows).ok_or(ExecError::NumericOverflow)?;
                Ok(())
            }
            _ => Err(ExecError::InvalidPhysicalPlan(
                "decimal unit average applied to an incompatible aggregate state",
            )),
        }
    }

    /// This COUNT(DISTINCT) state's bitmap, opened for unchecked inserts
    /// (see [`OpenDistinctBits`]), while its distinct set is a bitmap.
    pub(super) fn open_distinct_bits(&mut self) -> Option<OpenDistinctBits<'_>> {
        let (Some(DistinctSeen::Bitmap(bitmap)), AggregateValue::Count(_)) =
            (&mut self.seen, &self.value)
        else {
            return None;
        };
        Some(OpenDistinctBits {
            min: bitmap.min,
            bits: &mut bitmap.bits,
            touched: false,
        })
    }

    /// Recounts a bitmap that took unchecked inserts, and adds the keys it
    /// gained to the count: the state then stands where inserting the same
    /// keys one at a time would have left it.
    pub(super) fn settle_distinct_bits(&mut self) -> Result<(), ExecError> {
        let (Some(DistinctSeen::Bitmap(bitmap)), AggregateValue::Count(count)) =
            (&mut self.seen, &mut self.value)
        else {
            return Ok(());
        };
        let members = bitmap
            .bits
            .iter()
            .map(|word| word.count_ones() as usize)
            .sum::<usize>();
        let added = members
            .checked_sub(bitmap.count)
            .expect("an unchecked insert never clears a bit");
        bitmap.count = members;
        *count = count
            .checked_add(u64::try_from(added).expect("count fits u64"))
            .ok_or(ExecError::NumericOverflow)?;
        Ok(())
    }

    /// COUNT(DISTINCT) on a raw integer key: dedup in the i128 set and
    /// bump the count only for new keys — no Value cell is built.
    pub(super) fn update_distinct_count_int(
        &mut self,
        key: i128,
        memory: &MemoryTracker,
    ) -> Result<(), ExecError> {
        let domain = KeyDomain {
            collation: self.collation,
            units: self.units,
            replays: false,
        };
        let Some(seen) = &mut self.seen else {
            return Err(ExecError::InvalidPhysicalPlan(
                "distinct update on a non-distinct aggregate state",
            ));
        };
        if !seen.insert_int(key, memory, domain)? {
            return Ok(());
        }
        match &mut self.value {
            AggregateValue::Count(count) => {
                *count = count.checked_add(1).ok_or(ExecError::NumericOverflow)?;
                Ok(())
            }
            _ => Err(ExecError::InvalidPhysicalPlan(
                "distinct int count applied to a non-count aggregate",
            )),
        }
    }

    /// Inserts a packed-unit key into this state's distinct set, answering
    /// whether it is new: the caller then adds the value the key stands
    /// for, which the set never reads.
    pub(super) fn insert_distinct_unit_key(
        &mut self,
        key: i128,
        memory: &MemoryTracker,
    ) -> Result<bool, ExecError> {
        let domain = KeyDomain {
            collation: self.collation,
            units: self.units,
            replays: false,
        };
        let Some(seen) = &mut self.seen else {
            return Err(ExecError::InvalidPhysicalPlan(
                "distinct update on a non-distinct aggregate state",
            ));
        };
        seen.insert_int(key, memory, domain)
    }

    /// SUM(DISTINCT) of a decimal's packed `units` under `key`: added when
    /// the set has not held the key.
    fn sum_distinct_units(
        &mut self,
        key: i128,
        units: i128,
        scale: u8,
        memory: &MemoryTracker,
    ) -> Result<(), ExecError> {
        if self.insert_distinct_unit_key(key, memory)? {
            self.update_decimal_sum_units(units, scale, false)?;
        }
        crate::counters::count(|counters| {
            counters.distinct_units_summed = counters.distinct_units_summed.saturating_add(1);
        });
        Ok(())
    }

    /// COUNT(DISTINCT) over a batch of raw integer keys, which come back
    /// reordered: each new key counts once, as inserting them one at a
    /// time through [`Self::update_distinct_count_int`] would count them.
    pub(super) fn update_distinct_count_ints(
        &mut self,
        keys: &mut Vec<i128>,
        scratch: &mut Vec<i128>,
        memory: &MemoryTracker,
    ) -> Result<(), ExecError> {
        let domain = KeyDomain {
            collation: self.collation,
            units: self.units,
            replays: false,
        };
        let (Some(seen), AggregateValue::Count(count)) = (&mut self.seen, &mut self.value) else {
            return Err(ExecError::InvalidPhysicalPlan(
                "distinct int count applied to a non-count aggregate",
            ));
        };
        let added = seen.insert_ints(keys, scratch, memory, domain)?;
        *count = count.checked_add(added).ok_or(ExecError::NumericOverflow)?;
        Ok(())
    }

    /// This COUNT(DISTINCT) state's set opened for a batch of text values,
    /// while it keys text by collation weight: `None` when it holds
    /// integers, units or normalized values.
    pub(super) fn stage_distinct_texts(&mut self) -> Option<TextStager<'_>> {
        if self.units.is_some() {
            return None;
        }
        let (Some(seen), AggregateValue::Count(count)) = (&mut self.seen, &mut self.value) else {
            return None;
        };
        if seen.holds_no_integers() {
            *seen = DistinctSeen::Texts(Box::new(TextKeys::new(self.collation)));
        }
        let DistinctSeen::Texts(keys) = seen else {
            return None;
        };
        Some(TextStager {
            keys,
            count,
            collation: self.collation,
        })
    }

    /// What this COUNT(DISTINCT) state's integer keys stand for, when they
    /// are a column's packed units: a caller holding units of this kind
    /// inserts `kind.key_of_units(units)` through
    /// [`Self::update_distinct_count_int`].
    pub(super) const fn distinct_units(&self) -> Option<UnitKind> {
        self.units
    }

    /// COUNT(DISTINCT) on a text value: keyed by its collation weight with
    /// no `Value` built, while the set holds text keys; through the general
    /// update otherwise.
    pub(super) fn update_distinct_count_text(
        &mut self,
        aggregate: &CompiledAggregate,
        text: &str,
        memory: &MemoryTracker,
    ) -> Result<(), ExecError> {
        if self.units.is_none()
            && let (Some(seen), AggregateValue::Count(count)) = (&mut self.seen, &mut self.value)
            && let Some(new) = seen.insert_text(text, memory, self.collation)?
        {
            if new {
                *count = count.checked_add(1).ok_or(ExecError::NumericOverflow)?;
            }
            return Ok(());
        }
        self.update_with_number(aggregate, &Value::Utf8(text.to_owned()), None, memory)
    }

    /// MIN/MAX on packed units: comparisons run on the integer units and
    /// the canonical text is formatted only when the extreme is replaced.
    /// A retained extreme without known units (state arrived via merge or a
    /// mixed path) pays one text comparison and then re-anchors the units.
    pub(super) fn update_extreme_units(
        &mut self,
        aggregate: &CompiledAggregate,
        units: i128,
        format: impl Fn() -> Option<String>,
        memory: &MemoryTracker,
    ) -> Result<(), ExecError> {
        let keep_less = match self.value {
            AggregateValue::Minimum(_) => true,
            AggregateValue::Maximum(_) => false,
            _ => {
                return Err(ExecError::InvalidPhysicalPlan(
                    "unit extreme applied to a non-extreme aggregate state",
                ));
            }
        };
        let current_retained = match &self.value {
            AggregateValue::Minimum(slot) | AggregateValue::Maximum(slot) => slot.as_ref(),
            _ => unreachable!(),
        };
        let (replace, preformatted) = match (self.extreme_units, current_retained) {
            (_, None) => (true, None),
            (Some(current), Some(_)) => (
                if keep_less {
                    units < current
                } else {
                    units > current
                },
                None,
            ),
            (None, Some(current)) => {
                let candidate = Value::Utf8(format().ok_or(ExecError::NumericOverflow)?);
                let ordering = compare_aggregate_values(
                    &candidate,
                    current,
                    aggregate.data_type,
                    self.collation,
                )?;
                let replace = if keep_less {
                    ordering == Ordering::Less
                } else {
                    ordering == Ordering::Greater
                };
                (replace, Some(candidate))
            }
        };
        if replace {
            let value = match preformatted {
                Some(value) => value,
                None => Value::Utf8(format().ok_or(ExecError::NumericOverflow)?),
            };
            let (AggregateValue::Minimum(slot) | AggregateValue::Maximum(slot)) = &mut self.value
            else {
                unreachable!()
            };
            replace_retained_value(slot, value, memory)?;
            self.extreme_units = Some(units);
            self.extreme_number = None;
        }
        Ok(())
    }

    #[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
    pub(super) fn finish(self, memory: &MemoryTracker) -> Result<Value, ExecError> {
        // A DISTINCT sum or average of doubles adds the distinct values in
        // ascending order, whatever order the rows met them in: a double
        // sum depends on its order, and this is the one `MySQL` adds in.
        if let Some(DistinctSeen::Values(distinct)) = &self.seen
            && matches!(
                self.value,
                AggregateValue::Sum(Some(Value::Float64(_))) | AggregateValue::Average { .. }
            )
        {
            memory.reserve(distinct.len().saturating_mul(std::mem::size_of::<f64>()))?;
            let mut ascending = distinct
                .iter()
                .map(|value| match value {
                    Value::Float64(number) => Some(number.get()),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>();
            if let Some(ascending) = &mut ascending
                && !ascending.is_empty()
            {
                ascending.sort_unstable_by(f64::total_cmp);
                let total = ascending.iter().sum::<f64>();
                if !total.is_finite() {
                    return Err(ExecError::NumericOverflow);
                }
                #[allow(clippy::cast_precision_loss)]
                return Ok(match self.value {
                    AggregateValue::Average { .. } => {
                        Value::float64(total / ascending.len() as f64)
                    }
                    _ => Value::float64(total),
                });
            }
        }
        Ok(match self.value {
            AggregateValue::Count(count) => count_value(count)?,
            AggregateValue::JsonObjectAgg { members } if members.is_empty() => Value::Null,
            AggregateValue::JsonObjectAgg { members } => Value::Utf8(
                crate::expression::mysql_json_text(&serde_json::Value::Object(members)),
            ),
            AggregateValue::BitFold { accumulator, .. } => Value::UInt64(accumulator),
            AggregateValue::BinaryBitFold {
                accumulator,
                width,
                identity,
            } => {
                if width > 511 {
                    return Err(ExecError::BinaryBitwiseAggregateWidth);
                }
                Value::Binary(if let Some(bytes) = accumulator {
                    bytes
                } else {
                    memory.reserve(width as usize)?;
                    vec![identity; width as usize]
                })
            }
            AggregateValue::Moments {
                count,
                m2,
                sample,
                stddev,
                ..
            } => {
                // MySQL returns NULL for an empty or all-NULL group, and for
                // the sample forms at n = 1 the divisor is zero, which is
                // also NULL rather than an error. The population forms report
                // 0 for a single row.
                let divisor = if sample {
                    count.saturating_sub(1)
                } else {
                    count
                };
                if count == 0 || divisor == 0 {
                    Value::Null
                } else {
                    #[allow(clippy::cast_precision_loss)]
                    let variance = m2 / divisor as f64;
                    Value::float64(if stddev { variance.sqrt() } else { variance })
                }
            }
            AggregateValue::DecimalSum {
                units,
                scale,
                float_output,
            } => {
                if float_output {
                    #[allow(clippy::cast_precision_loss)]
                    Value::float64(units.to_f64(scale))
                } else {
                    Value::Utf8(units.format(scale)?)
                }
            }
            // A total that ends outside its 64-bit type has no value of
            // that type to answer with.
            AggregateValue::WideIntegerSum { total, unsigned } => {
                integer_sum_value(total, unsigned).ok_or(ExecError::NumericOverflow)?
            }
            AggregateValue::Sum(value)
            | AggregateValue::Minimum(value)
            | AggregateValue::Maximum(value)
            | AggregateValue::AnyValue(value) => value.unwrap_or(Value::Null),
            AggregateValue::Average { sum: _, count: 0 }
            | AggregateValue::DecimalAverage { count: 0, .. } => Value::Null,
            AggregateValue::Average { sum, count } => Value::float64(sum / count as f64),
            AggregateValue::DecimalAverage {
                units,
                scale,
                count,
            } => match units {
                ExactUnits::Narrow(units) => {
                    let average =
                        pintail_types::div_decimal_round_half_up(units, i128::from(count))
                            .ok_or(ExecError::NumericOverflow)?;
                    Value::DecimalAverage(Box::new(pintail_types::DecimalQuotient {
                        label: pintail_types::format_decimal_scaled(average, scale),
                        units,
                        count,
                        scale,
                    }))
                }
                // A total past i128 renders its average as plain decimal
                // text: the quotient carrier keeps its total in i128.
                ExactUnits::Wide(total) => Value::Utf8(
                    ExactUnits::Wide(Box::new(
                        total
                            .div_round_half_up(pintail_types::WideInt::from_i128(i128::from(count)))
                            .ok_or(ExecError::NumericOverflow)?,
                    ))
                    .format(scale)?,
                ),
            },
            AggregateValue::JsonArrayAgg { items } if items.is_empty() => Value::Null,
            AggregateValue::JsonArrayAgg { items } => {
                let joined_bytes = items.iter().map(String::len).fold(
                    items.len().saturating_mul(2).saturating_add(2),
                    usize::saturating_add,
                );
                memory.reserve(joined_bytes)?;
                Value::Utf8(format!("[{}]", items.join(", ")))
            }
            AggregateValue::GroupConcat { items, .. } if items.is_empty() => Value::Null,
            AggregateValue::GroupConcat {
                mut items,
                separator,
                order,
            } => {
                count_concat_items(items.len());
                if !order.is_empty() {
                    // Equal explicit order keys put the most recently seen
                    // item first, independently of ascending/descending keys.
                    items.reverse();
                    items.sort_by(|left, right| {
                        for (position, (ascending, kind)) in order.iter().enumerate() {
                            let ordering = compare_sort_values(
                                left.keys.get(position),
                                right.keys.get(position),
                                BoundOrderKey {
                                    value_kind: *kind,
                                    index: 0,
                                    ascending: *ascending,
                                    // MySQL sorts NULL keys first ascending.
                                    nulls_first: *ascending,
                                    collation: None,
                                },
                                self.collation,
                            );
                            if ordering != Ordering::Equal {
                                return ordering;
                            }
                        }
                        Ordering::Equal
                    });
                }
                let joined_bytes = items.iter().map(|item| item.text().len()).fold(
                    items
                        .len()
                        .saturating_sub(1)
                        .saturating_mul(separator.len()),
                    usize::saturating_add,
                );
                memory.reserve(joined_bytes)?;
                let mut joined = items
                    .iter()
                    .map(ConcatItem::text)
                    .collect::<Vec<_>>()
                    .join(&separator);
                // MySQL truncates at the session's byte ceiling and raises
                // warning 1260 for each group that was cut.
                let limit = SESSION_GROUP_CONCAT_MAX_LEN.get();
                if joined.len() > limit {
                    let mut cut = limit;
                    while !joined.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    joined.truncate(cut);
                    SESSION_GROUP_CONCAT_WARNINGS
                        .set(SESSION_GROUP_CONCAT_WARNINGS.get().saturating_add(1));
                }
                Value::Utf8(joined)
            }
        })
    }
}

fn count_concat_items(items: usize) {
    crate::counters::count(|counters| {
        counters.concat_items_read = counters
            .concat_items_read
            .saturating_add(u64::try_from(items).unwrap_or(u64::MAX));
    });
}

fn replace_retained_value(
    current: &mut Option<Value>,
    replacement: Value,
    memory: &MemoryTracker,
) -> Result<(), ExecError> {
    let current_bytes = current.as_ref().map_or(0, Value::heap_bytes);
    let replacement_bytes = replacement.heap_bytes();
    if replacement_bytes > current_bytes {
        memory.reserve(replacement_bytes - current_bytes)?;
    } else {
        memory.release(current_bytes - replacement_bytes);
    }
    *current = Some(replacement);
    Ok(())
}

#[allow(clippy::too_many_lines)]
/// Settled aggregate memo (e18's product lever, exactness-first form):
/// bare full-table aggregates over a settled snapshot are pure functions
/// of `(table, manifest generation, plan signature)`. The memo stores the
/// engine's own exact result and is unreachable the moment any ingest
/// makes the snapshot unsettled, so served rows are provably fresh —
/// unlike TTL query caches. Persistent per-block SMAs remain follow-up.
pub(super) type SettledMemoKey = (std::path::PathBuf, u64, String);

/// The memo's entries, each with the tick it was last used at.
#[derive(Default)]
pub(super) struct SettledMemo {
    entries: HashMap<SettledMemoKey, (std::sync::Arc<super::two_pass::SettledRows>, u64)>,
    tick: u64,
}

impl SettledMemo {
    /// The entry at `key`, marked used.
    pub(super) fn get(
        &mut self,
        key: &SettledMemoKey,
    ) -> Option<std::sync::Arc<super::two_pass::SettledRows>> {
        self.tick += 1;
        let tick = self.tick;
        self.entries.get_mut(key).map(|(entry, used)| {
            *used = tick;
            std::sync::Arc::clone(entry)
        })
    }

    /// Keeps `rows` at `key`, making room by letting go of the entry used
    /// longest ago.
    ///
    /// The memo used to empty itself whenever it filled. That was harmless
    /// while an entry named only a table with an empty memtable. Once an
    /// entry can name a memtable too, every change to a replicated table
    /// leaves the answers over its previous memtable behind, never to be
    /// asked for again, and clearing on overflow threw the answers of the
    /// unchanged tables out with them every few changes. The stale entries
    /// are the ones nobody uses, so they are the ones that go.
    pub(super) fn insert(&mut self, key: SettledMemoKey, rows: super::two_pass::SettledRows) {
        if self.entries.len() >= SETTLED_MEMO_MAX_ENTRIES
            && !self.entries.contains_key(&key)
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(key, _)| key.clone())
        {
            self.entries.remove(&oldest);
        }
        self.tick += 1;
        self.entries
            .insert(key, (std::sync::Arc::new(rows), self.tick));
        SETTLED_MEMO_STORES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

pub(super) static SETTLED_AGGREGATE_MEMO: std::sync::LazyLock<std::sync::Mutex<SettledMemo>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(SettledMemo::default()));

const SETTLED_MEMO_MAX_ENTRIES: usize = 32;

static SETTLED_MEMO_HITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static SETTLED_MEMO_MISSES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static SETTLED_MEMO_STORES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static SETTLED_MEMO_DELTA_MERGES: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Process-wide settled-memo activity since start, for `/metrics`.
///
/// A replayed answer and an executed one look identical to a client, so a
/// benchmark that claims to time cache hits has to be able to prove it did.
/// `ExecCounters` cannot: it is thread-local and the HTTP and wire paths run
/// queries on worker threads.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SettledMemoStats {
    /// Aggregates answered from a memo entry without reading a row, and
    /// limited sorts over one answered from the rows they kept.
    pub hits: u64,
    /// Memo-eligible aggregates (a settled plan with a deterministic
    /// signature) that found no entry and executed.
    pub misses: u64,
    /// Entries written after an execution.
    pub stores: u64,
    /// Answers built from a memo entry plus insert-only memtable rows.
    pub delta_merges: u64,
}

/// Records a limited sort answered from the memo: a hit like any other,
/// and on this thread's counters, so a test can tell it from a replay the
/// sort ordered again.
pub(super) fn count_settled_top_k_hit() {
    SETTLED_MEMO_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    crate::counters::count(|counters| {
        counters.settled_top_k_hits = counters.settled_top_k_hits.saturating_add(1);
    });
}

#[must_use]
pub fn settled_memo_stats() -> SettledMemoStats {
    use std::sync::atomic::Ordering::Relaxed;
    SettledMemoStats {
        hits: SETTLED_MEMO_HITS.load(Relaxed),
        misses: SETTLED_MEMO_MISSES.load(Relaxed),
        stores: SETTLED_MEMO_STORES.load(Relaxed),
        delta_merges: SETTLED_MEMO_DELTA_MERGES.load(Relaxed),
    }
}

/// Whether a memo answer of `payload` bytes may be served to the query
/// `memory` charges.
///
/// The memo is a shortcut, never a requirement: whatever it serves, the
/// query could have computed, and computing it spills where holding it
/// whole would not fit. A replay holds every row in memory, so it is only
/// taken where the computation would have held them too - within the half
/// of the ceiling a grouped fold keeps its groups in before it spills.
/// Past that line the query executes and spills as it would without an
/// entry, rather than failing its limit on rows it did not need to hold.
pub(super) fn settled_answer_fits(memory: &MemoryTracker, payload: usize) -> bool {
    memory.used().saturating_add(payload) <= memory.limit() / 2
}

/// Keeps `rows` under `key` when a query at this one's ceiling could be
/// served from them; an entry no replay at this ceiling may take is not
/// worth its copy, so it is skipped rather than kept.
pub(super) fn store_settled(key: SettledMemoKey, rows: &[Vec<Value>], memory: &MemoryTracker) {
    let payload = super::two_pass::SettledRows::payload_of(rows);
    if payload > memory.limit() / 2 {
        return;
    }
    let entry = super::two_pass::SettledRows::with_payload(rows.to_vec(), payload);
    SETTLED_AGGREGATE_MEMO
        .lock()
        .expect("settled memo lock")
        .insert(key, entry);
}
const SETTLED_MEMO_MAX_ROWS: usize = 1 << 17;

/// Deterministic plan signature, or `None` when any expression could
/// evaluate differently on identical data (volatile functions).
fn settled_signature(
    group_by: &[CompiledExpr],
    aggregates: &[CompiledAggregate],
) -> Option<String> {
    use std::fmt::Write;
    // The memo is process-wide, so anything outside the plan that changes
    // the ANSWER has to be part of the key. `div_precision_increment` is
    // exactly that: it sets how many fraction digits AVG and division add,
    // so two sessions running the same text over the same settled data
    // want different scales, and without this one of them is served the
    // other's.
    let mut signature = format!("d:{};", pintail_sql::session_div_precision_increment());
    for expr in group_by {
        write!(signature, "g:{};", expr.deterministic_signature()?).ok()?;
    }
    for aggregate in aggregates {
        // GROUP_CONCAT's answer also depends on its separator, its own ORDER
        // BY and the session's `group_concat_max_len`, and truncating to that
        // length raises a warning a replayed answer would not repeat. Two
        // spellings that differ only in those were served one cached answer.
        if aggregate.function == AggregateFunction::GroupConcat {
            return None;
        }
        let expr = match &aggregate.expr {
            Some(expr) => expr.deterministic_signature()?,
            None => "*".to_owned(),
        };
        write!(
            signature,
            "a:{:?}:{}:{:?}:{:?}:{:?}:{};",
            aggregate.function,
            aggregate.distinct,
            aggregate.data_type,
            aggregate.binary_width,
            aggregate.collation,
            expr
        )
        .ok()?;
    }
    Some(signature)
}

#[allow(clippy::too_many_lines)]
/// Merges finished aggregate values of a memoized result with a freshly
/// aggregated insert-only delta, group by group. Only called for shapes
/// whose finished values merge exactly (COUNT/int-float SUM/MIN/MAX).
/// Grouped folds kept per segment file. A segment is never rewritten, so
/// within one opening of a table an entry is stale only when its file
/// leaves the manifest. Across openings the file name is not enough - the
/// counter that names segments restarts with an empty manifest - so the
/// key carries the store instance as well.
type GroupedFoldKey = (std::path::PathBuf, String, String);
static GROUPED_SEGMENT_FOLDS: std::sync::LazyLock<
    std::sync::Mutex<HashMap<GroupedFoldKey, Vec<Vec<Value>>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// Segment folds kept at once.
const GROUPED_FOLD_MAX_ENTRIES: usize = 512;

/// Advanced once per eviction, so consecutive evictions do not all land on
/// whichever entry the map happens to iterate first.
static GROUPED_FOLD_EVICTIONS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Makes room for one entry in a cache bounded to `max`.
///
/// The spans of a fold are visited in order, so the accesses are a cycle.
/// Clearing the whole map on overflow turned that into a cliff: a cycle
/// one entry longer than the bound emptied the cache on its last span of
/// every pass, and every pass after the first re-folded every span. The
/// tables and query signatures sharing this map means no single table has
/// to reach the bound alone.
///
/// Evicting one entry costs at most that entry, which is the whole of the
/// improvement. The victim is an arbitrary one: `HashMap::keys` yields in
/// an order unrelated to when entries were inserted or last read, so
/// indexing into it cannot single out the entry a cyclic pattern is about
/// to ask for next, and does not claim to. What the counter buys is only
/// that a run of evictions spreads across the map rather than repeatedly
/// taking whatever sits at the front of the iteration order. Evicting the
/// least recently used entry would be worse than arbitrary here, because
/// under a cycle longer than the bound that is precisely the entry needed
/// soonest.
fn make_room_for_one<K: Clone + Eq + std::hash::Hash, V>(cache: &mut HashMap<K, V>, max: usize) {
    if cache.len() < max {
        return;
    }
    let position = GROUPED_FOLD_EVICTIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let victim = cache
        .keys()
        .nth(position % cache.len())
        .or_else(|| cache.keys().next())
        .cloned();
    if let Some(victim) = victim {
        cache.remove(&victim);
    }
}

fn update_binary_bit_fold(
    accumulator: &mut Option<Vec<u8>>,
    bytes: &[u8],
    function: AggregateFunction,
    memory: &MemoryTracker,
) -> Result<(), ExecError> {
    if bytes.len() > 511 {
        return Err(ExecError::BinaryBitwiseAggregateWidth);
    }
    if let Some(accumulator) = accumulator {
        if accumulator.len() != bytes.len() {
            return Err(ExecError::BinaryBitwiseLength);
        }
        for (left, right) in accumulator.iter_mut().zip(bytes) {
            *left = match function {
                AggregateFunction::BitAnd => *left & right,
                AggregateFunction::BitXor => *left ^ right,
                _ => *left | right,
            };
        }
    } else {
        memory.reserve(bytes.len())?;
        *accumulator = Some(bytes.to_vec());
    }
    Ok(())
}

/// Whether an aggregate's finished value can be merged with another
/// computed over a disjoint set of rows.
///
/// The same rule the insert-only delta uses. An average cannot: merging
/// two finished averages needs their counts, which the finished value has
/// thrown away. A decimal sum carries its scale in its text and is left
/// out for the same reason the delta leaves it out. A double sum cannot
/// either: the sum of two finished sums is not the sum of their rows in
/// row order (see [`adds_in_row_order`]).
fn mergeable_across_disjoint_rows(aggregate: &CompiledAggregate) -> bool {
    !aggregate.distinct
        && match aggregate.function {
            AggregateFunction::Count
            | AggregateFunction::Minimum
            | AggregateFunction::Maximum
            | AggregateFunction::AnyValue => true,
            AggregateFunction::BitAnd | AggregateFunction::BitOr | AggregateFunction::BitXor => {
                aggregate.data_type != Some(DataType::Binary)
            }
            AggregateFunction::Sum => aggregate.sum_carrier.is_some(),
            AggregateFunction::Average
            | AggregateFunction::GroupConcat
            | AggregateFunction::JsonArrayAgg
            | AggregateFunction::JsonObjectAgg
            | AggregateFunction::StdDev { .. }
            | AggregateFunction::Variance { .. } => false,
        }
}

/// Nanoseconds a span fold spends reading, converting and aggregating,
/// written only when `PINTAIL_AGG_DEBUG` is set.
pub static FOLD_PHASE_NANOS: [std::sync::atomic::AtomicU64; 3] = [
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
];

fn record_fold_phase(phase: usize, started: std::time::Instant) {
    if std::env::var_os("PINTAIL_AGG_DEBUG").is_some() {
        FOLD_PHASE_NANOS[phase].fetch_add(
            u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX),
            std::sync::atomic::Ordering::Relaxed,
        );
    }
}

/// The phase totals since the last call: store read, conversion, aggregate.
#[must_use]
pub fn take_fold_phase_timings() -> [u64; 3] {
    let mut out = [0_u64; 3];
    for (slot, counter) in out.iter_mut().zip(&FOLD_PHASE_NANOS) {
        *slot = counter.swap(0, std::sync::atomic::Ordering::Relaxed);
    }
    out
}

/// One segment span's rows, as batches, so the whole span goes through a
/// single aggregate.
///
/// Aggregating each chunk on its own and merging the results cost four
/// times what the general path spends per row: every chunk paid to set up
/// its own group map and then to merge it away again, and the dense lanes
/// never saw more than a chunk at a time. One stream over the span puts it
/// back on the same footing as an ordinary scan.
struct SpanStream {
    inner: pintail_store::ProjectedScanStream,
    chunks: std::collections::VecDeque<pintail_store::ProjectedColumnChunk>,
    /// Columns the query asked for; any key columns read for the mask sit
    /// after these and are dropped.
    types: Vec<DataType>,
    enum_labels: Vec<Option<std::sync::Arc<Vec<String>>>>,
    set_members: Vec<Option<std::sync::Arc<Vec<String>>>>,
    read_width: usize,
}

impl crate::BatchStream for SpanStream {
    fn next_batch(&mut self, _available_memory: usize) -> Result<Option<RecordBatch>, ExecError> {
        loop {
            if let Some(chunk) = self.chunks.pop_front() {
                let (decoded, row_count) = chunk.take_columns();
                if row_count == 0 {
                    continue;
                }
                let started = std::time::Instant::now();
                let columns = self
                    .types
                    .iter()
                    .copied()
                    .zip(decoded.into_iter().take(self.types.len()))
                    .zip(self.enum_labels.iter().zip(self.set_members.iter()))
                    .map(|((data_type, column), (labels, members))| {
                        crate::storage::column_vector_from_decoded(
                            data_type,
                            column,
                            labels.as_ref(),
                            members.as_ref(),
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let batch = RecordBatch::new(row_count, columns)
                    .map_err(|_| ExecError::InvalidBatch("span chunk does not form a batch"))?;
                record_fold_phase(1, started);
                return Ok(Some(batch));
            }
            let started = std::time::Instant::now();
            let chunks = self
                .inner
                .next_column_chunks(self.read_width, 512 << 20)
                .map_err(|error| ExecError::Source(error.to_string()))?;
            record_fold_phase(0, started);
            if chunks.is_empty() {
                return Ok(None);
            }
            self.chunks.extend(chunks);
        }
    }

    fn retained_bytes(&self) -> usize {
        0
    }

    fn next_batch_memory_upper_bound(&self, _budget: usize) -> usize {
        0
    }
}

/// Folds one span by reading it as packed columns rather than as rows.
///
/// The row-shaped read costs one `Value` per cell - thirty-two bytes to
/// carry eight, with an allocation for every string - which made a fold
/// slower than the scan it was replacing.
#[allow(clippy::too_many_arguments)]
/// Folds one span, or `None` when the span cannot be read this way.
///
/// `None` is not an empty span. A span whose ranged read declines still
/// holds every one of its rows, so contributing nothing for it would drop
/// them from the answer - a `GROUP BY` silently missing whole groups. The
/// caller abandons the fold and lets the general path read the table.
fn fold_span(
    fold: &crate::execution::GroupedFoldInput,
    span: &pintail_store::GroupedFoldSpan,
    group_by: &[CompiledExpr],
    aggregates: &[CompiledAggregate],
    memory: &MemoryTracker,
    collation: Collation,
    key_collations: &[Collation],
) -> Result<Option<Vec<Vec<Value>>>, ExecError> {
    // The overlay masks superseded rows BY the key columns, so they are
    // read even when the query does not select them; without them a span
    // the memtable touches falls onto the row-by-row merge. They are
    // appended, so the query's own columns keep their positions.
    let mut read_ids = fold.column_ids.clone();
    for key in &fold.key_column_ids {
        if !read_ids.contains(key) {
            read_ids.push(*key);
        }
    }
    let Some(mut inner) = fold
        .snapshot
        .scan_projected_range_stream(&span.min_key, &span.max_key, &read_ids)
        .map_err(|error| ExecError::Source(error.to_string()))?
    else {
        return Ok(None);
    };
    inner.enable_memtable_overlay(&fold.key_column_ids);
    let mut stream = SpanStream {
        inner,
        chunks: std::collections::VecDeque::new(),
        types: fold.types.clone(),
        enum_labels: fold.enum_labels.clone(),
        set_members: fold.set_members.clone(),
        read_width: read_ids.len(),
    };
    // The span's chunks are aggregated in parallel and their finished
    // groups merged. A single serial stream through the aggregate measured
    // 37 ns a row where the general path spends under 9: that path gets its
    // parallelism from the scan pool adopting chunks across workers, which
    // a stream built here does not have. Aggregating the chunks themselves
    // in parallel puts it back, and the merge is exact for the same reason
    // it is across segments - the chunks are disjoint sets of rows.
    let started = std::time::Instant::now();
    let mut folded: Option<Vec<Vec<Value>>> = None;
    let wave_width = rayon::current_num_threads().max(1) * 2;
    loop {
        let mut wave = Vec::with_capacity(wave_width);
        while wave.len() < wave_width {
            match stream.next_batch(usize::MAX)? {
                Some(batch) => wave.push(batch),
                None => break,
            }
        }
        if wave.is_empty() {
            break;
        }
        let partials = wave
            .into_par_iter()
            .map(|batch| {
                let mut one_shot = PullOperator::Scan {
                    stream: Box::new(OneShotStream { batch: Some(batch) }),
                    expected_types: fold.types.clone(),
                    charged: 0,
                };
                build_hash_aggregate_scan(
                    &mut one_shot,
                    group_by,
                    aggregates,
                    memory,
                    collation,
                    key_collations,
                )
                .and_then(|groups| groups.into_rows(memory))
            })
            .collect::<Result<Vec<_>, ExecError>>()?;
        for rows in partials {
            folded = Some(match folded {
                None => rows,
                Some(base) => merge_finished_aggregate_rows(
                    base,
                    rows,
                    group_by.len(),
                    aggregates,
                    collation,
                    key_collations,
                )?,
            });
        }
    }
    record_fold_phase(2, started);
    Ok(Some(folded.unwrap_or_default()))
}

/// `PINTAIL_DISABLE_GROUPED_FOLD` puts a grouped query back on the general
/// path, which is how the measurement gets a control arm.
pub(super) fn grouped_fold_disabled() -> bool {
    static DISABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DISABLED.get_or_init(|| std::env::var_os("PINTAIL_DISABLE_GROUPED_FOLD").is_some())
}

/// Folds a grouped aggregate one segment at a time, keeping the folds of
/// the segments the memtable has not touched.
///
/// The settled result memo answers a repeat of a query over an unchanged
/// table, and one ingest throws the whole answer away. This throws away
/// only the spans that changed. Under replication that is the newest
/// segment and the memtable, so a dashboard's grouped query re-reads a
/// fraction of the table instead of all of it.
///
/// The whole folds it makes are left in `keep`, however it ends.
#[allow(clippy::too_many_lines)]
fn try_grouped_segment_fold(
    input: &mut PullOperator,
    group_by: &[CompiledExpr],
    aggregates: &[CompiledAggregate],
    memory: &MemoryTracker,
    collation: Collation,
    key_collations: &[Collation],
    keep: &mut Vec<(GroupedFoldKey, Vec<Vec<Value>>)>,
) -> Result<Option<Vec<Vec<Value>>>, ExecError> {
    if group_by.is_empty() || aggregates.is_empty() {
        return Ok(None);
    }
    if grouped_fold_disabled() {
        return Ok(None);
    }
    if !aggregates.iter().all(mergeable_across_disjoint_rows) {
        return Ok(None);
    }
    let PullOperator::Scan { stream, .. } = super::unprofiled_ref(input) else {
        return Ok(None);
    };
    let Some(fold) = stream.grouped_fold_input() else {
        return Ok(None);
    };
    let Some(signature) = settled_signature(group_by, aggregates) else {
        return Ok(None);
    };
    if fold.spans.is_empty() {
        return Ok(None);
    }
    // Every span dirty means every span is re-read, and the fold is then
    // the general path plus bookkeeping. Updates scattered over a whole
    // table look like this; the clustered ones an ingesting mirror
    // produces leave the older spans alone, which is where the win is.
    if fold.spans.iter().all(|span| span.dirty) {
        return Ok(None);
    }
    // A settled table is the memo's job, not this one. The memo keeps the
    // whole answer and returns it outright, which no per-span fold can
    // beat; folding here would read ten spans where the general path reads
    // the table once in parallel, and measured three times slower for it.
    // This fold earns its keep only while something is being written.
    if !fold.spans.iter().any(|span| span.dirty) && fold.outside.is_empty() {
        return Ok(None);
    }

    // What the parts reserve goes with this tracker when the fold is given
    // up, and is handed to the statement when it is not. It begins at what
    // the statement holds, under the statement's limit: a part spills where
    // it would have without the attempt.
    let scratch = memory.clone();
    // A segment's rows are aggregated a batch at a time and the finished
    // groups merged, because one batch of a whole segment is past the
    // executor's row target. The merge is exact here for the same reason
    // it is across segments: the chunks are disjoint sets of rows.
    let aggregate_over = |rows: &[Vec<Value>]| -> Result<Vec<Vec<Value>>, ExecError> {
        let mut folded: Option<Vec<Vec<Value>>> = None;
        for chunk in rows.chunks(crate::batch::DEFAULT_BATCH_ROWS) {
            let columns = (0..fold.types.len())
                .map(|column| {
                    // An ENUM or SET arrives here as its bare label; the
                    // declaration index has to go back on, or a grouped
                    // fold sorts by text where every other path sorts by
                    // ordinal (the shape of #256).
                    let labels = fold.enum_labels[column].as_ref();
                    let members = fold.set_members[column].as_ref();
                    let values = chunk.iter().map(|row| row[column].clone()).collect();
                    if labels.is_some() || members.is_some() {
                        crate::storage::column_vector_from_values(
                            fold.types[column],
                            values,
                            labels,
                            members,
                        )
                    } else {
                        ColumnVector::new(fold.types[column], values).map_err(ExecError::from)
                    }
                })
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| ExecError::InvalidBatch("fold rows do not match the scan types"))?;
            let batch = RecordBatch::new(chunk.len(), columns)
                .map_err(|_| ExecError::InvalidBatch("fold rows do not form a batch"))?;
            let mut one_shot = PullOperator::Scan {
                stream: Box::new(OneShotStream { batch: Some(batch) }),
                expected_types: fold.types.clone(),
                charged: 0,
            };
            let rows = build_hash_aggregate_scan(
                &mut one_shot,
                group_by,
                aggregates,
                &scratch,
                collation,
                key_collations,
            )?
            .into_rows(&scratch)?;
            folded = Some(match folded {
                None => rows,
                Some(base) => merge_finished_aggregate_rows(
                    base,
                    rows,
                    group_by.len(),
                    aggregates,
                    collation,
                    key_collations,
                )?,
            });
        }
        Ok(folded.unwrap_or_default())
    };

    let mut merged: Option<Vec<Vec<Value>>> = None;
    let mut reused = 0_usize;
    for span in &fold.spans {
        // Everything that decides the answer goes in the key. The span's
        // bounds sit beside the file name, because a name alone would trust
        // that it is never reused for different bytes. The PROJECTION sits
        // beside the signature, because the signature names its columns by
        // their position in the projection - `c0` is whichever column the
        // query selected first - so `SELECT status, COUNT(*)` and `SELECT
        // amount, COUNT(*)` sign identically over the same segment and
        // would otherwise read each other's fold.
        let key = (
            fold.directory.clone(),
            // The opening leads the segment identity. Segment file names
            // come from a counter that restarts with an empty manifest, so
            // a table recreated at this path writes the same names over
            // different bytes, and the directory and file name together do
            // not identify what was folded.
            format!(
                "i{}|{}|{:?}..{:?}",
                fold.snapshot.instance(),
                span.file_name,
                span.min_key,
                span.max_key
            ),
            format!("{:?}|{signature}", fold.column_ids),
        );
        let cached = (!span.dirty)
            .then(|| {
                GROUPED_SEGMENT_FOLDS
                    .lock()
                    .expect("grouped fold cache")
                    .get(&key)
                    .cloned()
            })
            .flatten();
        let rows = if let Some(rows) = cached {
            reused += 1;
            crate::counters::count(|counters| {
                counters.grouped_spans_reused = counters.grouped_spans_reused.saturating_add(1);
            });
            rows
        } else {
            crate::counters::count(|counters| {
                counters.grouped_spans_folded = counters.grouped_spans_folded.saturating_add(1);
            });
            let Some(folded) = fold_span(
                &fold,
                span,
                group_by,
                aggregates,
                &scratch,
                collation,
                key_collations,
            )?
            else {
                // The span holds rows this read cannot deliver. Folding the
                // rest would answer without them, so the whole fold is
                // abandoned and the general path reads the table.
                return Ok(None);
            };
            // A span the memtable holds a key inside is correct now and
            // wrong after the next write, so it is used and not kept.
            if !span.dirty {
                keep.push((key, folded.clone()));
            }
            folded
        };
        merged = Some(match merged {
            None => rows,
            Some(base) => merge_finished_aggregate_rows(
                base,
                rows,
                group_by.len(),
                aggregates,
                collation,
                key_collations,
            )?,
        });
    }
    if !fold.outside.is_empty() {
        let rows = aggregate_over(&fold.outside)?;
        merged = Some(match merged {
            None => rows,
            Some(base) => merge_finished_aggregate_rows(
                base,
                rows,
                group_by.len(),
                aggregates,
                collation,
                key_collations,
            )?,
        });
    }
    let Some(rows) = merged else {
        return Ok(None);
    };
    if std::env::var_os("PINTAIL_AGG_DEBUG").is_some() {
        crate::trace_line(format_args!(
            "[agg] grouped fold: {} spans ({} dirty), {} reused, {} outside rows",
            fold.spans.len(),
            fold.spans.iter().filter(|span| span.dirty).count(),
            reused,
            fold.outside.len()
        ));
    }
    charge_finished(&rows, scratch, memory)?;
    Ok(Some(rows))
}

/// Puts the whole folds an attempt made into the cache, for the next one to
/// go on from where this one ended.
fn keep_segment_folds(folds: Vec<(GroupedFoldKey, Vec<Vec<Value>>)>) {
    if folds.is_empty() {
        return;
    }
    let mut cache = GROUPED_SEGMENT_FOLDS.lock().expect("grouped fold cache");
    for (key, folded) in folds {
        make_room_for_one(&mut cache, GROUPED_FOLD_MAX_ENTRIES);
        cache.insert(key, folded);
    }
}

/// Hands what an attempt's parts reserved in `scratch` over to `memory`, as
/// the charge of `rows`, its answer.
pub(super) fn charge_finished(
    rows: &[Vec<Value>],
    scratch: MemoryTracker,
    memory: &MemoryTracker,
) -> Result<(), ExecError> {
    let payload = super::two_pass::SettledRows::payload_of(rows);
    let held = scratch.reserved_on_top_of(memory);
    if payload > memory.remaining() {
        return Err(ExecError::MemoryLimitExceeded {
            used: memory.used(),
            requested: payload,
            limit: memory.limit(),
            scope: super::MemoryScope::Query,
        });
    }
    scratch.reserve(payload.saturating_sub(held))?;
    memory.adopt(scratch);
    memory.release(held.saturating_sub(payload));
    Ok(())
}

/// What `attempt` puts together from finished parts, or `None` where it is
/// given up for the general path, which reads every row again.
///
/// A part's groups are held whole, so a part that spilled, or finished rows
/// that do not fit the statement's limit, end the attempt; the general path
/// spills and answers. The same goes for a finished integer SUM, which has
/// to fit its type in each part and each merge of two: the table's total can
/// fit where one of those does not. A refusal by the server's budget is the
/// statement's error, as it is on the general path.
fn unless_given_up<T>(
    attempt: impl FnOnce() -> Result<Option<T>, ExecError>,
) -> Result<Option<T>, ExecError> {
    let raised = super::StatementWarnings::held();
    let answer = match attempt() {
        Err(
            error @ (ExecError::NumericOverflow
            | ExecError::MemoryLimitExceeded {
                scope: super::MemoryScope::Query,
                ..
            }),
        ) => {
            crate::counters::count(|counters| {
                counters.partial_folds_given_up = counters.partial_folds_given_up.saturating_add(1);
            });
            if std::env::var_os("PINTAIL_AGG_DEBUG").is_some() {
                crate::trace_line(format_args!("[agg] partial fold given up: {error}"));
            }
            None
        }
        outcome => outcome?,
    };
    if answer.is_none() {
        // The general path warns again over the rows it reads again.
        raised.restore();
    }
    Ok(answer)
}

/// `base`, the finished groups of the settled rows, with the inserted rows
/// of `delta` folded in. The result is charged to `memory`.
fn extend_settled_answer(
    base: Vec<Vec<Value>>,
    delta: &crate::execution::InsertOnlyDelta,
    group_by: &[CompiledExpr],
    aggregates: &[CompiledAggregate],
    memory: &MemoryTracker,
    collation: Collation,
    key_collations: &[Collation],
) -> Result<Vec<Vec<Value>>, ExecError> {
    let columns = (0..delta.types.len())
        .map(|column| {
            ColumnVector::new(
                delta.types[column],
                delta.rows.iter().map(|row| row[column].clone()).collect(),
            )
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| ExecError::InvalidBatch("delta rows do not match the scan types"))?;
    let batch = RecordBatch::new(delta.rows.len(), columns)
        .map_err(|_| ExecError::InvalidBatch("delta rows do not form a batch"))?;
    let mut one_shot = PullOperator::Scan {
        stream: Box::new(OneShotStream { batch: Some(batch) }),
        expected_types: delta.types.clone(),
        charged: 0,
    };
    let scratch = memory.clone();
    let inserted = build_hash_aggregate_scan(
        &mut one_shot,
        group_by,
        aggregates,
        &scratch,
        collation,
        key_collations,
    )?
    .into_rows(&scratch)?;
    let merged = merge_finished_aggregate_rows(
        base,
        inserted,
        group_by.len(),
        aggregates,
        collation,
        key_collations,
    )?;
    charge_finished(&merged, scratch, memory)?;
    Ok(merged)
}

/// Merges two finished aggregations over disjoint rows into one.
///
/// Each key is matched under its own collation, as the aggregations that
/// produced the rows grouped it. Matching every key under the plan's one
/// collation merged groups the query keeps apart: with a case-sensitive key
/// beside a case-insensitive one, `a` and `A` of the first became one group
/// as soon as the rows came from two segments.
fn merge_finished_aggregate_rows(
    mut base: Vec<Vec<Value>>,
    delta: Vec<Vec<Value>>,
    group_len: usize,
    aggregates: &[CompiledAggregate],
    collation: Collation,
    key_collations: &[Collation],
) -> Result<Vec<Vec<Value>>, ExecError> {
    let normalized = |row: &[Value]| {
        row[..group_len]
            .iter()
            .enumerate()
            .map(|(position, value)| {
                normalized_group_value(
                    value.clone(),
                    key_collations.get(position).copied().unwrap_or(collation),
                )
            })
            .collect::<Vec<_>>()
    };
    let mut index = HashMap::<Vec<Value>, usize>::new();
    for (position, row) in base.iter().enumerate() {
        index.insert(normalized(row), position);
    }
    for row in delta {
        let key = normalized(&row);
        if let Some(position) = index.get(&key) {
            for (offset, aggregate) in aggregates.iter().enumerate() {
                let column = group_len + offset;
                let current = std::mem::replace(&mut base[*position][column], Value::Null);
                base[*position][column] = merge_finished_value(aggregate, current, &row[column])?;
            }
        } else {
            index.insert(key, base.len());
            base.push(row);
        }
    }
    Ok(base)
}

fn merge_finished_value(
    aggregate: &CompiledAggregate,
    current: Value,
    delta: &Value,
) -> Result<Value, ExecError> {
    if matches!(delta, Value::Null) {
        return Ok(current);
    }
    if matches!(current, Value::Null) {
        return Ok(delta.clone());
    }
    match aggregate.function {
        // ANY_VALUE is satisfied by whichever side already has a value, and
        // the bit folds are associative, so both merge exactly.
        AggregateFunction::AnyValue => Ok(current),
        AggregateFunction::BitAnd | AggregateFunction::BitOr | AggregateFunction::BitXor => {
            if aggregate.data_type == Some(DataType::Binary) {
                return Err(ExecError::InvalidPhysicalPlan(
                    "binary bit folds require accumulator state when merging",
                ));
            }
            let left = mysql_u64(&current).unwrap_or(0);
            let right = mysql_u64(delta).unwrap_or(0);
            Ok(Value::UInt64(match aggregate.function {
                AggregateFunction::BitAnd => left & right,
                AggregateFunction::BitXor => left ^ right,
                _ => left | right,
            }))
        }
        // Two finished standard deviations cannot be combined — the moments
        // they came from are gone. The eligibility gate keeps these off this
        // path; this arm exists so a future gate change fails loudly rather
        // than inventing a number.
        AggregateFunction::StdDev { .. } | AggregateFunction::Variance { .. } => Err(
            ExecError::InvalidPhysicalPlan("STDDEV/VARIANCE finished values cannot be merged"),
        ),
        // Merging rendered objects would need key-level precedence the
        // finished text no longer carries; the eligibility gate keeps this
        // unreachable.
        AggregateFunction::JsonObjectAgg => Err(ExecError::InvalidPhysicalPlan(
            "JSON_OBJECTAGG finished values cannot be merged",
        )),
        AggregateFunction::Count => {
            add_aggregate_value(Some(current), delta, Some(DataType::Int64))
        }
        // Two finished integer totals spelled as decimals add as integers.
        AggregateFunction::Sum if decimal_integer_total(aggregate) => {
            let total = |value: &Value| {
                value
                    .text()
                    .and_then(|text| text.parse::<i128>().ok())
                    .ok_or(ExecError::InvalidExpressionType)
            };
            total(&current)?
                .checked_add(total(delta)?)
                .map(|sum| Value::Utf8(sum.to_string()))
                .ok_or(ExecError::NumericOverflow)
        }
        AggregateFunction::Sum => add_aggregate_value(Some(current), delta, aggregate.data_type),
        AggregateFunction::Minimum => Ok(
            if compare_aggregate_values(delta, &current, aggregate.data_type, aggregate.collation)?
                == Ordering::Less
            {
                delta.clone()
            } else {
                current
            },
        ),
        AggregateFunction::Maximum => Ok(
            if compare_aggregate_values(delta, &current, aggregate.data_type, aggregate.collation)?
                == Ordering::Greater
            {
                delta.clone()
            } else {
                current
            },
        ),
        AggregateFunction::Average
        | AggregateFunction::GroupConcat
        | AggregateFunction::JsonArrayAgg => Err(ExecError::InvalidPhysicalPlan(
            "unmergeable aggregate reached the delta merge",
        )),
    }
}

/// The settled memo's key for an aggregate over `input`, or `None` when the
/// memo is off or the plan below is not a fixed set of rows.
pub(super) fn settled_aggregate_key(
    input: &PullOperator,
    group_by: &[CompiledExpr],
    aggregates: &[CompiledAggregate],
    collation: Collation,
    key_collations: &[Collation],
) -> Option<SettledMemoKey> {
    /// Data-version identity of a whole settled plan: scans directly,
    /// filters by their own predicate, and fresh inner joins when BOTH
    /// sides are settled — either table's ingest or flush changes its
    /// component of the key.
    ///
    /// Every Filter's predicate joins the key, not only the scan's. A
    /// Filter above a join tests columns no scan signature covers (the
    /// null-extended side of an outer join, say), so walking through it
    /// gave `IS NULL` and `COALESCE(.., 0) = 0` over one join the same key
    /// and served the first one's answer to the second. A Filter repeating
    /// a scan predicate adds nothing but a longer key.
    fn settled_plan_key(operator: &PullOperator) -> Option<(std::path::PathBuf, u64, String)> {
        match operator {
            PullOperator::Scan { stream, .. } => stream.settled_identity(),
            PullOperator::Profiled { input, .. } => settled_plan_key(input),
            PullOperator::Filter {
                input,
                predicate,
                more,
                ..
            } => {
                let (directory, generation, mut signature) = settled_plan_key(input)?;
                // Behind what is below, which is then not copied again.
                for predicate in std::iter::once(predicate).chain(more) {
                    signature.push_str("|F(");
                    signature.push_str(&predicate.deterministic_signature()?);
                    signature.push(')');
                }
                Some((directory, generation, signature))
            }
            // Every part of the join that decides which rows pair up is in
            // the key: the extra key columns of a composite key and the
            // residual ON predicate too, or two joins that differ only there
            // share one entry.
            PullOperator::HashJoin {
                left,
                right,
                kind,
                left_key,
                right_key,
                extra_keys,
                key_mode,
                right_width,
                state,
                residual,
                residual_columns,
                collation,
                ..
            } if state.is_none() => {
                use std::fmt::Write as _;
                let (left_dir, left_gen, left_sig) = settled_plan_key(left)?;
                let (right_dir, right_gen, right_sig) = settled_plan_key(right)?;
                let mut join = format!(
                    "J{kind:?}|{key_mode:?}|{}|{}|{right_width}|{collation:?}",
                    left_key.deterministic_signature()?,
                    right_key.deterministic_signature()?,
                );
                for (left, right, mode) in extra_keys {
                    write!(
                        join,
                        "|x{mode:?}({},{})",
                        left.deterministic_signature()?,
                        right.deterministic_signature()?
                    )
                    .ok()?;
                }
                if let Some(residual) = residual {
                    write!(
                        join,
                        "|on({})[{residual_columns:?}]",
                        residual.deterministic_signature()?
                    )
                    .ok()?;
                }
                Some((
                    left_dir,
                    left_gen,
                    format!(
                        "{join}|L({left_sig})|R({}:{right_gen}:{right_sig})",
                        right_dir.display(),
                    ),
                ))
            }
            _ => None,
        }
    }
    // Profiling escape hatch: with the memo on, every settled re-run is a
    // replay and a sampling profiler only ever sees the first execution.
    if super::switches::settled_memo_disabled() {
        return None;
    }
    let (directory, generation, scan) = settled_plan_key(input)?;
    let signature = settled_signature(group_by, aggregates)?;
    Some((
        directory,
        generation,
        format!("p{scan:?};{signature}k{collation:?}{key_collations:?}"),
    ))
}

#[allow(clippy::too_many_lines)]
pub(super) fn build_hash_aggregate(
    input: &mut PullOperator,
    input_width: usize,
    group_by: &[CompiledExpr],
    aggregates: &[CompiledAggregate],
    memory: &MemoryTracker,
    collation: Collation,
    key_collations: &[Collation],
) -> Result<MaterializedRows, ExecError> {
    // Storage predicates are ALSO compiled into Filter operators above the
    // scan (belt and braces), so a filtered plan is Filter(..(Scan)). Those
    // filters are exactly scan.predicates, which the scan signature already
    // covers — walking through them keeps the key sound.
    fn settled_scan(operator: &PullOperator) -> Option<&PullOperator> {
        match operator {
            PullOperator::Scan { .. } => Some(operator),
            PullOperator::Filter { input, .. } | PullOperator::Profiled { input, .. } => {
                settled_scan(input)
            }
            _ => None,
        }
    }
    let memo_key = settled_aggregate_key(input, group_by, aggregates, collation, key_collations);
    if std::env::var_os("PINTAIL_AGG_DEBUG").is_some() {
        crate::trace_line(format_args!(
            "[agg] memo key: {:?} (scan found: {})",
            memo_key.as_ref().map(|(_, generation, signature)| (
                generation,
                signature.chars().take(60).collect::<String>()
            )),
            settled_scan(input).is_some()
        ));
    }
    if let Some(key) = &memo_key
        && let Some(entry) = SETTLED_AGGREGATE_MEMO
            .lock()
            .expect("settled memo lock")
            .get(key)
        && settled_answer_fits(memory, entry.payload())
    {
        memory.reserve(entry.payload())?;
        SETTLED_MEMO_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        crate::counters::count(|counters| {
            counters.settled_memo_hits = counters.settled_memo_hits.saturating_add(1);
        });
        return Ok(MaterializedRows {
            rows: Vec::new(),
            position: 0,
            spilled: None,
            ready: Some(super::two_pass::ReadyColumns::settled(entry)),
        });
    }
    if memo_key.is_some() {
        SETTLED_MEMO_MISSES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    // A bare scan only: the delta rows are raw inserts, and a Filter above
    // the scan (the delta exists only for a predicate-free scan, so any
    // Filter is residual) would be skipped by the merge. Tried after a miss
    // on the memtable's own entry: the merge is kept under that entry, so
    // the next run over the same memtable is a hit rather than a merge.
    if let PullOperator::Scan { stream, .. } = super::unprofiled_ref(input)
        && let Some(delta) = stream.insert_only_delta()
        && let Some(signature) = settled_signature(group_by, aggregates)
        && aggregates.iter().all(mergeable_across_disjoint_rows)
    {
        // Spelled exactly as the settled entry above spells its own key,
        // or the delta never finds the base it is meant to extend.
        let key = (
            delta.directory.clone(),
            delta.generation,
            format!(
                "p{:?};{signature}k{collation:?}{key_collations:?}",
                delta.scan
            ),
        );
        let base = SETTLED_AGGREGATE_MEMO
            .lock()
            .expect("settled memo lock")
            .get(&key)
            .filter(|entry| settled_answer_fits(memory, entry.payload()));
        let base = base.map(|entry| entry.rows().to_vec());
        if let Some(base) = base
            && let Some(merged) = unless_given_up(|| {
                extend_settled_answer(
                    base,
                    &delta,
                    group_by,
                    aggregates,
                    memory,
                    collation,
                    key_collations,
                )
                .map(Some)
            })?
        {
            crate::counters::count(|counters| {
                counters.settled_delta_merges = counters.settled_delta_merges.saturating_add(1);
            });
            SETTLED_MEMO_DELTA_MERGES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if let Some(key) = memo_key
                && merged.len() <= SETTLED_MEMO_MAX_ROWS
            {
                store_settled(key, &merged, memory);
            }
            return Ok(MaterializedRows {
                rows: merged,
                position: 0,
                spilled: None,
                ready: None,
            });
        }
    }
    if group_by.is_empty()
        && !aggregates.is_empty()
        && !adds_in_row_order(aggregates)
        && let Some(rows) = try_sma_fold(input, aggregates, memory)?
    {
        if let Some(key) = &memo_key {
            store_settled(key.clone(), &rows, memory);
        }
        return Ok(MaterializedRows {
            rows,
            position: 0,
            spilled: None,
            ready: None,
        });
    }
    // A grouped aggregate the segments can be folded one at a time. Tried
    // after the settled memo, which answers an unchanged table outright,
    // and before the general path, which reads every row.
    let segment_fold = unless_given_up(|| {
        let mut keep = Vec::new();
        let folded = try_grouped_segment_fold(
            input,
            group_by,
            aggregates,
            memory,
            collation,
            key_collations,
            &mut keep,
        );
        // A fold that does not fit the statement does not fit the next one
        // either, and its parts would be held for nothing. One that ended
        // at a time limit, say, goes on from them the next time.
        if !matches!(
            folded,
            Err(ExecError::MemoryLimitExceeded {
                scope: super::MemoryScope::Query,
                ..
            })
        ) {
            keep_segment_folds(keep);
        }
        folded
    })?;
    if let Some(rows) = segment_fold {
        if let Some(key) = &memo_key {
            store_settled(key.clone(), &rows, memory);
        }
        return Ok(MaterializedRows {
            rows,
            position: 0,
            spilled: None,
            ready: None,
        });
    }
    let result = match project_computed_arguments(input, input_width, aggregates) {
        Some((mut projected, rewritten)) => {
            let result = build_hash_aggregate_scan(
                &mut projected,
                group_by,
                &rewritten,
                memory,
                collation,
                key_collations,
            );
            if let PullOperator::Project { input: inner, .. } = projected {
                *input = *inner;
            }
            result?
        }
        None => build_hash_aggregate_scan(
            input,
            group_by,
            aggregates,
            memory,
            collation,
            key_collations,
        )?,
    };
    // The memo keeps rows; a result held as columns gives them up here.
    let result = if memo_key.is_some() {
        result.with_rows()
    } else {
        result
    };
    if let Some(key) = memo_key
        && result.spilled.is_none()
        && result.rows.len() <= SETTLED_MEMO_MAX_ROWS
    {
        store_settled(key, &result.rows, memory);
    }
    Ok(result)
}

// Successful SMA folds on this thread: proof of engagement for tests and
// `PINTAIL_AGG_DEBUG` diagnostics. Thread-local because the fold runs
// synchronously on the plan-building thread and the counter's only
// consumers are same-thread test assertions — a process-wide counter made
// those assertions race with folds from concurrently running tests.
thread_local! {
    static SMA_FOLD_HITS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[allow(dead_code)] // test-and-diagnostics accessor; production reads go through PINTAIL_AGG_DEBUG
pub(crate) fn sma_fold_hits() -> u64 {
    SMA_FOLD_HITS.with(std::cell::Cell::get)
}

/// Folds per-segment SMAs into finished bare-aggregate states and merges
/// the residual memtable rows through the normal update path, so the whole
/// table never rescans while it ingests (WS3-B). Returns `None` whenever
/// any aggregate, column, or segment falls outside the provably-exact
/// envelope; the caller then runs the ordinary scan.
#[allow(clippy::too_many_lines)]
fn try_sma_fold(
    input: &mut PullOperator,
    aggregates: &[CompiledAggregate],
    memory: &MemoryTracker,
) -> Result<Option<Vec<Vec<Value>>>, ExecError> {
    // Only a direct bare Scan qualifies: any Filter above it implies
    // residual predicates, and the stream then carries no SMA input. A
    // profile recorder around the scan is not a Filter.
    let PullOperator::Scan { stream, .. } = super::unprofiled_ref(input) else {
        return Ok(None);
    };
    let Some(sma) = stream.sma_fold_input() else {
        return Ok(None);
    };
    let live_rows: u64 = sma.segments.iter().map(|segment| segment.live_rows).sum();
    let mut states = Vec::with_capacity(aggregates.len());
    let mut columns = Vec::with_capacity(aggregates.len());
    for aggregate in aggregates {
        if aggregate.distinct {
            return Ok(None);
        }
        let column = match &aggregate.expr {
            None => {
                if aggregate.function != AggregateFunction::Count {
                    return Ok(None);
                }
                None
            }
            Some(expr) => match expr.column_index() {
                Some(index) => Some(index),
                None => return Ok(None),
            },
        };
        // Every segment must carry an SMA entry for the queried column;
        // a schema-evolved segment written before the column existed
        // declines the fold rather than guessing.
        let entries = match column {
            None => Vec::new(),
            Some(index) => {
                let Some(id) = sma.column_ids.get(index).copied() else {
                    return Ok(None);
                };
                let mut entries = Vec::with_capacity(sma.segments.len());
                for segment in &sma.segments {
                    let Some(entry) = segment.columns.iter().find(|entry| entry.column_id == id)
                    else {
                        return Ok(None);
                    };
                    entries.push(entry);
                }
                entries
            }
        };
        let mut state = AggregateState::new(aggregate);
        let synthetic = match aggregate.function {
            // Segment summaries carry count/sum/min/max only, so none of
            // these can be folded without reading rows. Declining the whole
            // optimization is the point: returning None here would only mean
            // "no synthetic value", and the fold would go on to answer from
            // an empty state — NULL for a variance, all-ones for BIT_AND.
            AggregateFunction::AnyValue
            | AggregateFunction::StdDev { .. }
            | AggregateFunction::Variance { .. }
            | AggregateFunction::BitAnd
            | AggregateFunction::BitOr
            | AggregateFunction::BitXor
            | AggregateFunction::JsonObjectAgg => return Ok(None),
            AggregateFunction::Count => {
                let total = match column {
                    None => live_rows,
                    Some(_) => entries.iter().map(|entry| entry.non_null).sum(),
                };
                Some(AggregateValue::Count(total))
            }
            AggregateFunction::Sum | AggregateFunction::Average => {
                let mut total: Option<pintail_store::SmaSum> = None;
                let mut count = 0_u64;
                let mut foldable = true;
                for entry in &entries {
                    if entry.non_null == 0 {
                        continue;
                    }
                    count += entry.non_null;
                    let Some(sum) = entry.sum else {
                        foldable = false;
                        break;
                    };
                    total = Some(match (total, sum) {
                        (None, sum) => sum,
                        (
                            Some(pintail_store::SmaSum::Int(left)),
                            pintail_store::SmaSum::Int(right),
                        ) => pintail_store::SmaSum::Int(
                            left.checked_add(right).ok_or(ExecError::NumericOverflow)?,
                        ),
                        (
                            Some(pintail_store::SmaSum::Float(left)),
                            pintail_store::SmaSum::Float(right),
                        ) => pintail_store::SmaSum::Float(left + right),
                        (
                            Some(pintail_store::SmaSum::DecimalUnits { units, scale }),
                            pintail_store::SmaSum::DecimalUnits {
                                units: right,
                                scale: right_scale,
                            },
                        ) if scale == right_scale => pintail_store::SmaSum::DecimalUnits {
                            units: units.checked_add(right).ok_or(ExecError::NumericOverflow)?,
                            scale,
                        },
                        _ => {
                            foldable = false;
                            break;
                        }
                    });
                }
                if !foldable {
                    return Ok(None);
                }
                match (aggregate.function, total) {
                    (_, None) => None,
                    (AggregateFunction::Sum, Some(total)) => match total {
                        pintail_store::SmaSum::Int(total) => {
                            let value = match aggregate.sum_carrier {
                                Some(DataType::UInt64) => {
                                    Value::UInt64(match u64::try_from(total) {
                                        Ok(total) => total,
                                        Err(_) => return Ok(None),
                                    })
                                }
                                Some(DataType::Int64) => Value::Int64(match i64::try_from(total) {
                                    Ok(total) => total,
                                    Err(_) => return Ok(None),
                                }),
                                _ => return Ok(None),
                            };
                            Some(AggregateValue::Sum(Some(value)))
                        }
                        pintail_store::SmaSum::Float(total) => {
                            if !total.is_finite() {
                                return Ok(None);
                            }
                            Some(AggregateValue::Sum(Some(Value::float64(total))))
                        }
                        pintail_store::SmaSum::DecimalUnits { units, scale } => {
                            Some(AggregateValue::DecimalSum {
                                units: ExactUnits::Narrow(units),
                                scale,
                                float_output: aggregate_uses_float(aggregate),
                            })
                        }
                    },
                    (AggregateFunction::Average, Some(total)) => {
                        if let Some(result_scale) = decimal_average_scale(aggregate) {
                            // Exact decimal AVG: rescale the fold's exact
                            // totals to the widened result scale; decline
                            // the fold rather than round through f64.
                            let units = match total {
                                pintail_store::SmaSum::Int(total) => {
                                    decimal_units_from_int(total, result_scale)
                                }
                                pintail_store::SmaSum::DecimalUnits { units, scale }
                                    if scale <= result_scale =>
                                {
                                    decimal_units_from_int(units, result_scale - scale)
                                }
                                _ => None,
                            };
                            let Some(units) = units else {
                                return Ok(None);
                            };
                            Some(AggregateValue::DecimalAverage {
                                units: ExactUnits::Narrow(units),
                                scale: result_scale,
                                count,
                            })
                        } else {
                            #[allow(clippy::cast_precision_loss)]
                            let sum = match total {
                                pintail_store::SmaSum::Int(total) => total as f64,
                                pintail_store::SmaSum::Float(total) => total,
                                pintail_store::SmaSum::DecimalUnits { units, scale } => {
                                    units as f64 / 10_f64.powi(i32::from(scale))
                                }
                            };
                            if !sum.is_finite() {
                                return Ok(None);
                            }
                            Some(AggregateValue::Average { sum, count })
                        }
                    }
                    _ => unreachable!("outer match covers Sum and Average"),
                }
            }
            AggregateFunction::Minimum | AggregateFunction::Maximum => {
                let mut folded: Option<pintail_store::SmaExtremes> = None;
                for entry in &entries {
                    if entry.non_null == 0 {
                        continue;
                    }
                    let Some(extremes) = entry.extremes else {
                        return Ok(None);
                    };
                    folded = Some(match (folded, extremes) {
                        (None, extremes) => extremes,
                        (
                            Some(pintail_store::SmaExtremes::Int { min, max }),
                            pintail_store::SmaExtremes::Int {
                                min: right_min,
                                max: right_max,
                            },
                        ) => pintail_store::SmaExtremes::Int {
                            min: min.min(right_min),
                            max: max.max(right_max),
                        },
                        (
                            Some(pintail_store::SmaExtremes::UInt { min, max }),
                            pintail_store::SmaExtremes::UInt {
                                min: right_min,
                                max: right_max,
                            },
                        ) => pintail_store::SmaExtremes::UInt {
                            min: min.min(right_min),
                            max: max.max(right_max),
                        },
                        (
                            Some(pintail_store::SmaExtremes::Float { min, max }),
                            pintail_store::SmaExtremes::Float {
                                min: right_min,
                                max: right_max,
                            },
                        ) => pintail_store::SmaExtremes::Float {
                            min: min.min(right_min),
                            max: max.max(right_max),
                        },
                        (
                            Some(pintail_store::SmaExtremes::DecimalUnits { min, max, scale }),
                            pintail_store::SmaExtremes::DecimalUnits {
                                min: right_min,
                                max: right_max,
                                scale: right_scale,
                            },
                        ) if scale == right_scale => pintail_store::SmaExtremes::DecimalUnits {
                            min: min.min(right_min),
                            max: max.max(right_max),
                            scale,
                        },
                        (
                            Some(pintail_store::SmaExtremes::Temporal { min, max, units }),
                            pintail_store::SmaExtremes::Temporal {
                                min: right_min,
                                max: right_max,
                                units: right_units,
                            },
                        ) if units == right_units => pintail_store::SmaExtremes::Temporal {
                            min: min.min(right_min),
                            max: max.max(right_max),
                            units,
                        },
                        _ => return Ok(None),
                    });
                }
                match folded {
                    None => None,
                    Some(extremes) => {
                        let minimum = aggregate.function == AggregateFunction::Minimum;
                        let value = match extremes {
                            pintail_store::SmaExtremes::Int { min, max } => {
                                Value::Int64(if minimum { min } else { max })
                            }
                            pintail_store::SmaExtremes::UInt { min, max } => {
                                Value::UInt64(if minimum { min } else { max })
                            }
                            pintail_store::SmaExtremes::Float { min, max } => {
                                Value::float64(if minimum { min } else { max })
                            }
                            pintail_store::SmaExtremes::DecimalUnits { min, max, scale } => {
                                Value::Utf8(pintail_types::format_decimal_scaled(
                                    if minimum { min } else { max },
                                    scale,
                                ))
                            }
                            pintail_store::SmaExtremes::Temporal { min, max, units } => {
                                match units.format(if minimum { min } else { max }) {
                                    Some(text) => Value::Utf8(text),
                                    None => return Ok(None),
                                }
                            }
                        };
                        Some(if minimum {
                            AggregateValue::Minimum(Some(value))
                        } else {
                            AggregateValue::Maximum(Some(value))
                        })
                    }
                }
            }
            AggregateFunction::GroupConcat | AggregateFunction::JsonArrayAgg => {
                return Ok(None);
            }
        };
        if let Some(value) = synthetic {
            state.merge(
                aggregate,
                AggregateState {
                    value,
                    seen: None,
                    collation: aggregate.collation,
                    units: None,
                    extreme_number: None,
                    extreme_units: None,
                    decimal_total: false,
                },
                memory,
            )?;
        }
        states.push(state);
        columns.push(column);
    }
    for row in &sma.rows {
        for ((state, aggregate), column) in states.iter_mut().zip(aggregates).zip(&columns) {
            match column {
                None => state.update(aggregate, &Value::UInt64(1), memory)?,
                Some(index) => {
                    let Some(value) = row.get(*index) else {
                        return Err(ExecError::InvalidBatch(
                            "SMA residual row does not match the scan projection",
                        ));
                    };
                    state.update(aggregate, value, memory)?;
                }
            }
        }
    }
    let row = states
        .into_iter()
        .map(|state| state.finish(memory))
        .collect::<Result<Vec<_>, _>>()?;
    memory.reserve(estimated_row_payload_bytes(&row))?;
    SMA_FOLD_HITS.with(|hits| hits.set(hits.get() + 1));
    if std::env::var_os("PINTAIL_AGG_DEBUG").is_some() {
        crate::trace_line(format_args!(
            "[agg] SMA fold: {} segments, {} residual rows",
            sma.segments.len(),
            sma.rows.len()
        ));
    }
    Ok(Some(vec![row]))
}

/// Batches gathered before a parallel round runs.
///
/// The round is pulled serially, cut into row-range morsels for the pool,
/// and merged serially. Its width no longer depends on how many batches it
/// holds - a round of one batch still runs on every thread - so this only
/// bounds the rows in flight per round. The per-round memory ceiling below
/// bounds it further, and a round cut short by that ceiling keeps its full
/// width.
/// Fewest rows a wave of the general aggregate path is sized for.
const WAVE_ROWS_FLOOR: usize = 1_024;
/// Bytes a wave leaves free below the ceiling for the merge that follows it.
const WAVE_RESERVE_FLOOR: usize = 256 * 1024;
/// Fewest bytes the group map holds before pressure alone writes it out as
/// a run.
const MIN_PRESSED_RUN: usize = 64 * 1024;

fn aggregate_round_batches() -> usize {
    rayon::current_num_threads().clamp(8, 64)
}

/// Reads up to about `max_batches` batches of `input` in one fused round
/// into `queue`, in the order [`PullOperator::next_batch`] would have
/// returned them, and answers whether the input reads in fused rounds at
/// all: `false` sends the caller back to pulling.
///
/// The general path's rounds were pulled a batch at a time, so the scan's
/// decoding, its filters and a projection of computed arguments ran on the
/// query's thread while the pool waited for the round's morsels. A fused
/// round does that work on the workers, each on the slice it decoded.
///
/// A batch a worker took keeps its reservation in `queue`; one the ceiling
/// refused there, or an operator below handed back, is queued with none,
/// and the caller reserves it as it reserves a pulled batch, spilling
/// groups to make room. `drained` is set once the input has nothing left.
pub(super) fn read_ahead_round(
    input: &mut PullOperator,
    memory: &MemoryTracker,
    max_batches: usize,
    queue: &mut std::collections::VecDeque<(RecordBatch, usize)>,
    drained: &mut bool,
) -> Result<bool, ExecError> {
    let taken = std::sync::Mutex::new(Vec::new());
    let round = input.fold_round(memory, max_batches.max(1), &|batch, order| {
        let bytes = batch.estimated_bytes();
        if memory.reserve(bytes).is_err() {
            return Ok(Some(batch));
        }
        taken
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((order, batch, bytes));
        Ok(None)
    });
    let mut batches = taken
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let round = match round {
        Ok(round) => round,
        Err(error) => {
            for (_, _, bytes) in batches {
                memory.release(bytes);
            }
            return Err(error);
        }
    };
    match round {
        FoldedRound::Unavailable => return Ok(false),
        FoldedRound::Done => *drained = true,
        FoldedRound::Round { returned } => {
            crate::counters::count(|counters| counters.fused_rounds += 1);
            batches.extend(returned.into_iter().map(|(order, batch)| (order, batch, 0)));
        }
    }
    batches.sort_by_key(|(order, _, _)| *order);
    queue.extend(batches.into_iter().map(|(_, batch, bytes)| (batch, bytes)));
    Ok(true)
}

/// Evaluates computed aggregate arguments a batch at a time, ahead of the
/// aggregation, and points those aggregates at the columns that result.
///
/// The fast aggregation paths accept a bare column as an argument and
/// nothing else, so `SUM(CASE WHEN ... END)` or `SUM(price * quantity)`
/// took the general path: one row at a time, a `Value` per row, on one
/// thread. Projected first, the same argument is one packed column the
/// batch kernels compute (or the projection evaluates row by row, exactly
/// as the aggregate would have), and the aggregate reads it like any other
/// column. `None` when no argument is computed, leaving the plan unchanged.
///
/// `input` is moved into the projection; the caller puts it back.
fn project_computed_arguments(
    input: &mut PullOperator,
    input_width: usize,
    aggregates: &[CompiledAggregate],
) -> Option<(PullOperator, Vec<CompiledAggregate>)> {
    let computed = |aggregate: &CompiledAggregate| {
        aggregate
            .expr
            .as_ref()
            .is_some_and(|expression| expression.column_index().is_none())
            && aggregate.order_within.is_empty()
            && matches!(
                aggregate.function,
                AggregateFunction::Count
                    | AggregateFunction::Sum
                    | AggregateFunction::Average
                    | AggregateFunction::Minimum
                    | AggregateFunction::Maximum
            )
    };
    if super::switches::argument_projection_disabled() || !aggregates.iter().any(computed) {
        return None;
    }
    let mut expressions = (0..input_width)
        .map(|index| (CompiledExpr::Column(index), None))
        .collect::<Vec<_>>();
    let rewritten = aggregates
        .iter()
        .map(|aggregate| {
            if !computed(aggregate) {
                return aggregate.clone();
            }
            let position = expressions.len();
            expressions.push((
                aggregate.expr.clone().expect("computed arguments exist"),
                aggregate.input_type,
            ));
            CompiledAggregate {
                expr: Some(CompiledExpr::Column(position)),
                ..aggregate.clone()
            }
        })
        .collect();
    let input = std::mem::replace(input, PullOperator::Empty);
    Some((
        PullOperator::Project {
            input: Box::new(input),
            expressions,
        },
        rewritten,
    ))
}

/// Whether an aggregate here is a double SUM or AVG, or a STDDEV or
/// VARIANCE, whose answer is the rows' doubles folded one at a time in row
/// order.
///
/// Double addition is not associative: `(1e16 + 1) + -1e16` is 0 and
/// `(1e16 + -1e16) + 1` is 1. A path that sums a morsel, a segment or a
/// block apart from the rest and adds the partial sums afterwards adds the
/// same values in a different grouping, and the last digits of its answer
/// move with wherever the cuts fell - with the thread count, with the
/// segment layout. A variance's running mean and spread depend on the
/// order the same way, and two partial ones combine by a formula no row
/// order produces. Such a query takes a path that keeps each group's one
/// running state and updates it a row at a time.
fn adds_in_row_order(aggregates: &[CompiledAggregate]) -> bool {
    aggregates.iter().any(|aggregate| {
        !aggregate.distinct
            && (aggregate_uses_float(aggregate)
                || matches!(
                    aggregate.function,
                    AggregateFunction::StdDev { .. } | AggregateFunction::Variance { .. }
                ))
    })
}

/// One row of a variance: the mean and the spread after `observation`,
/// the `count`-th value, from the two before it.
///
/// `MySQL`'s recurrence, operation for operation: the mean moves by the
/// row's distance from it over the count, and the spread grows by that
/// distance times the distance from the moved mean - a product rounded on
/// its own, then a sum rounded on its own. A fused multiply-add rounds the
/// two once, and over a few hundred thousand rows that is another last
/// digit: `VAR_SAMP` answered `2.7453351521139196e31` where `MySQL`
/// answers `2.745335152113919e31`.
#[inline]
#[allow(clippy::suboptimal_flops)] // the fused form is the defect
fn variance_step(count: f64, mean: f64, spread: f64, observation: f64) -> (f64, f64) {
    let delta = observation - mean;
    let moved = mean + delta / count;
    (moved, spread + delta * (observation - moved))
}

/// Build rows a counted join reads at most before it decides: the rows are
/// held until then, to hand back to the join when it keeps its own path.
const COUNTED_JOIN_BUILD_ROWS: u64 = 1 << 20;

/// Build rows per distinct key from which a join is counted by key: below
/// it the join's pairs are few enough to produce, on the paths that
/// produce them in parallel.
const COUNTED_JOIN_ROWS_PER_KEY: u64 = 16;

/// Batches already read from an operator, handed back as its input.
struct ReplayStream {
    batches: std::collections::VecDeque<RecordBatch>,
}

impl crate::BatchStream for ReplayStream {
    fn next_batch(&mut self, _available_memory: usize) -> Result<Option<RecordBatch>, ExecError> {
        Ok(self.batches.pop_front())
    }

    fn retained_bytes(&self) -> usize {
        0
    }

    fn next_batch_memory_upper_bound(&self, _budget: usize) -> usize {
        0
    }
}

/// One row's join key on `side`, `None` when a component is NULL under a
/// key that NULL never matches.
fn counted_join_key(
    batch: &RecordBatch,
    row: usize,
    primary: &CompiledExpr,
    key_mode: JoinKeyMode,
    extra_keys: &[(CompiledExpr, CompiledExpr, JoinKeyMode)],
    side: super::join::JoinSide,
) -> Result<Option<super::join::JoinHashKey>, ExecError> {
    let Some(key) = normalized_join_key(primary.evaluate(batch, row)?, key_mode)? else {
        return Ok(None);
    };
    super::join::composite_join_key(key, batch, row, extra_keys, side)
}

/// `COUNT(*)` over an inner join on equalities alone, without producing a
/// pair: each probe row joins as many rows as the build holds under its
/// key, so the count is those numbers added up.
///
/// A self-join on a column of a few values pairs every row with every row
/// of its value: a quarter of a million rows over twenty-six values are
/// two and a half billion pairs, and four hundred thousand numbers to add.
/// The keys are the join's own (`normalized_join_key`), so two rows pair
/// here exactly when the join pairs them.
///
/// `None`, with `input` left as it would have been, for any other
/// operator, a join that has started, a build whose size is unknown or
/// large, and a build of few rows per key - a join on a unique key
/// produces no more pairs than it probes, and keeps the paths that probe
/// in parallel.
fn count_join_pairs(
    input: &mut PullOperator,
    memory: &MemoryTracker,
) -> Result<Option<u64>, ExecError> {
    let PullOperator::HashJoin {
        left,
        right,
        kind: BoundJoinKind::Inner,
        left_key,
        right_key,
        extra_keys,
        key_mode,
        state: None,
        residual: None,
        build_estimate: Some(build_rows),
        ..
    } = input
    else {
        return Ok(None);
    };
    if *build_rows > COUNTED_JOIN_BUILD_ROWS {
        return Ok(None);
    }
    let entry_bytes = size_of::<super::join::JoinHashKey>()
        .saturating_add(size_of::<u64>())
        .saturating_add(HASH_ENTRY_OVERHEAD);
    let mut counts: HashMap<super::join::JoinHashKey, u64> = HashMap::new();
    let mut held = std::collections::VecDeque::new();
    let mut reserved = 0_usize;
    let mut rows = 0_u64;
    while let Some(batch) = right.next_batch(memory)? {
        memory.check_interruption()?;
        for row in batch.selection().selected_rows() {
            let Some(key) = counted_join_key(
                &batch,
                row,
                right_key,
                *key_mode,
                extra_keys,
                super::join::JoinSide::Build,
            )?
            else {
                continue;
            };
            rows += 1;
            match counts.entry(key) {
                Entry::Occupied(mut entry) => *entry.get_mut() += 1,
                Entry::Vacant(entry) => {
                    memory.reserve(entry_bytes)?;
                    reserved = reserved.saturating_add(entry_bytes);
                    entry.insert(1);
                }
            }
        }
        held.push_back(batch);
    }
    if rows < COUNTED_JOIN_ROWS_PER_KEY.saturating_mul(counts.len() as u64) || rows == 0 {
        memory.release(reserved);
        let expected_types = held.front().map_or_else(Vec::new, |batch: &RecordBatch| {
            batch
                .columns()
                .iter()
                .map(ColumnVector::data_type)
                .collect()
        });
        right.release_reservations(memory);
        **right = PullOperator::Scan {
            stream: Box::new(ReplayStream { batches: held }),
            expected_types,
            charged: 0,
        };
        return Ok(None);
    }
    drop(held);
    let mut pairs = 0_u64;
    while let Some(batch) = left.next_batch(memory)? {
        memory.check_interruption()?;
        for row in batch.selection().selected_rows() {
            if let Some(key) = counted_join_key(
                &batch,
                row,
                left_key,
                *key_mode,
                extra_keys,
                super::join::JoinSide::Probe,
            )? && let Some(count) = counts.get(&key)
            {
                pairs = pairs
                    .checked_add(*count)
                    .ok_or(ExecError::NumericOverflow)?;
            }
        }
    }
    memory.release(reserved);
    crate::counters::count(|counters| {
        counters.join_pairs_counted = counters.join_pairs_counted.saturating_add(pairs);
    });
    Ok(Some(pairs))
}

#[allow(clippy::too_many_lines)]
fn build_hash_aggregate_scan(
    input: &mut PullOperator,
    group_by: &[CompiledExpr],
    aggregates: &[CompiledAggregate],
    memory: &MemoryTracker,
    collation: Collation,
    key_collations: &[Collation],
) -> Result<MaterializedRows, ExecError> {
    if group_by.is_empty()
        && !aggregates.is_empty()
        && aggregates.iter().all(|aggregate| {
            aggregate.function == AggregateFunction::Count
                && aggregate.expr.is_none()
                && !aggregate.distinct
        })
    {
        if let Some(pairs) = count_join_pairs(input, memory)? {
            let row = vec![count_value(pairs)?; aggregates.len()];
            memory.reserve(estimated_row_payload_bytes(&row))?;
            return Ok(MaterializedRows {
                rows: vec![row],
                position: 0,
                spilled: None,
                ready: None,
            });
        }
        let mut count = 0_u64;
        let mut add = |rows: usize| {
            count = count
                .checked_add(u64::try_from(rows).map_err(|_| ExecError::NumericOverflow)?)
                .ok_or(ExecError::NumericOverflow)?;
            Ok::<(), ExecError>(())
        };
        // Counted where each slice is decoded: no batch is queued for this
        // thread to look at.
        let mut drained = false;
        while !drained && !super::switches::fused_fold_disabled() {
            let counted = std::sync::atomic::AtomicUsize::new(0);
            let round = input.fold_round(memory, usize::MAX, &|batch, _| {
                counted.fetch_add(
                    batch.visible_row_count(),
                    std::sync::atomic::Ordering::Relaxed,
                );
                Ok(None)
            })?;
            add(counted.into_inner())?;
            match round {
                FoldedRound::Unavailable => break,
                FoldedRound::Done => drained = true,
                FoldedRound::Round { returned } => {
                    crate::counters::count(|counters| counters.fused_rounds += 1);
                    for (_, batch) in returned {
                        add(batch.visible_row_count())?;
                    }
                }
            }
        }
        while !drained && let Some(batch) = input.next_batch(memory)? {
            add(batch.visible_row_count())?;
        }
        let row = vec![count_value(count)?; aggregates.len()];
        memory.reserve(estimated_row_payload_bytes(&row))?;
        return Ok(MaterializedRows {
            rows: vec![row],
            position: 0,
            spilled: None,
            ready: None,
        });
    }
    if group_by.is_empty() && super::ungrouped_fold::eligible(aggregates) {
        return build_ungrouped_fold(input, aggregates, memory);
    }
    // The first batch of an order-bound aggregate, read to choose its path
    // and handed to the row loop below when that is the path.
    let mut held = None;
    if !group_by.is_empty() && adds_in_row_order(aggregates) {
        let Some(first) = input.next_batch(memory)? else {
            return Ok(MaterializedRows {
                rows: Vec::new(),
                position: 0,
                spilled: None,
                ready: None,
            });
        };
        // Plain column keys. Few groups fold a column at a time, and that
        // fold keeps these aggregates serial: each group's rows in row
        // order, one state. More groups, or a fold whose keys outgrew it,
        // take the sequential direct loop, which finds a row's group from
        // its key columns without building a key per row and declines its
        // own two-pass for these.
        if let Some(group_columns) = group_by
            .iter()
            .map(CompiledExpr::column_index)
            .collect::<Option<Vec<_>>>()
        {
            let mut resumed = Resumed::default();
            if super::small_group_fold::suits(group_by, aggregates, &first).is_ok() {
                match super::small_group_fold::build_small_group_fold(
                    input,
                    first,
                    &group_by[0],
                    aggregates,
                    memory,
                    key_collations.first().copied().unwrap_or(collation),
                )? {
                    super::small_group_fold::Folded::Finished(rows) => return Ok(rows),
                    super::small_group_fold::Folded::HandedOver { runs, pending } => {
                        resumed = Resumed { pending, runs };
                    }
                }
            } else {
                resumed.pending.push_back(first);
            }
            return build_direct_column_aggregate(
                input,
                resumed,
                &group_columns,
                aggregates,
                memory,
                collation,
                key_collations,
            );
        }
        // A computed key: the row loop below, from this batch on.
        held = Some(first);
    }
    if !group_by.is_empty() && !adds_in_row_order(aggregates) {
        let direct_columns = group_by
            .iter()
            .map(CompiledExpr::column_index)
            .collect::<Option<Vec<_>>>();
        // The fused join path keys ONE shared table for the whole key
        // tuple, so it stays on uniform-collation keys; mixed keys take the
        // general per-key path below.
        if key_collations.windows(2).all(|pair| pair[0] == pair[1])
            && let Some(group_columns) = direct_columns.as_deref()
            && let Some(rows) = build_fused_inner_join_aggregate(
                input,
                group_columns,
                aggregates,
                memory,
                collation,
                // Uniform by the gate above; the KEY's collation is what the
                // group fold must use - the plan collation folded a
                // general_ci key under 0900 rules and split its PAD-equal
                // spellings into separate groups (#258).
                key_collations.first().copied().unwrap_or(collation),
            )?
        {
            return Ok(rows);
        }
        if aggregates.iter().all(|aggregate| {
            !matches!(
                aggregate.function,
                AggregateFunction::GroupConcat | AggregateFunction::JsonArrayAgg
            )
        }) {
            return build_buffered_hash_aggregate(
                input,
                group_by,
                direct_columns.as_deref(),
                aggregates,
                memory,
                collation,
                key_collations,
            );
        }
        if let Some(group_columns) = direct_columns {
            return build_direct_column_aggregate(
                input,
                Resumed::default(),
                &group_columns,
                aggregates,
                memory,
                collation,
                key_collations,
            );
        }
    }

    // Bytes the group map itself holds. Measured as deltas around the work
    // that touches it, not as the whole tracker's growth: the scan retains
    // and charges its own prefetched batches to the same tracker, and
    // refunding those on a spill would hand back memory the scan still owns
    // and release a second time when it drops them.
    let mut groups_reserved = 0_usize;
    let mut spill_runs = Vec::new();
    let mut groups = HashMap::<Vec<Value>, AggregateGroup>::new();
    if group_by.is_empty() {
        reserve_hash_map_entries(
            &mut groups,
            1,
            size_of::<Vec<Value>>()
                .saturating_add(size_of::<AggregateGroup>())
                .saturating_add(HASH_ENTRY_OVERHEAD),
            0,
            memory,
        )?;
        memory.reserve(aggregates.len().saturating_mul(size_of::<AggregateState>()))?;
        groups.insert(
            Vec::new(),
            AggregateGroup {
                values: Vec::new(),
                states: aggregates.iter().map(AggregateState::new).collect(),
            },
        );
    }

    loop {
        let batch = match held.take() {
            Some(batch) => batch,
            None => match input.next_batch(memory)? {
                Some(batch) => batch,
                None => break,
            },
        };
        let batch_bytes = batch.estimated_bytes();
        // The batch and everything the scan retained for it are already
        // charged; what grows past here is the map's own.
        let mut before_groups = memory.used();
        reserve_hash_map_entries(
            &mut groups,
            batch.visible_row_count().min(64),
            size_of::<Vec<Value>>()
                .saturating_add(size_of::<AggregateGroup>())
                .saturating_add(HASH_ENTRY_OVERHEAD),
            batch_bytes,
            memory,
        )?;
        for row in batch.selection().selected_rows() {
            let held = groups_reserved.saturating_add(memory.used().saturating_sub(before_groups));
            // Spill on the map's own share, and also when anything else has
            // filled the budget, which is what leaves the scan no room to
            // pull the next batch.
            if (held > memory.limit() / 4 || memory.used() > memory.limit().saturating_mul(3) / 4)
                && !groups.is_empty()
                && aggregates
                    .iter()
                    .all(|aggregate| aggregate.function != AggregateFunction::JsonObjectAgg)
            {
                spill_runs.push(write_aggregate_spill_run(&mut groups, memory)?);
                groups = HashMap::new();
                memory.release(held);
                groups_reserved = 0;
                before_groups = memory.used();
            }

            let group_expression_memory = group_by
                .iter()
                .map(|expression| expression.allocation_upper_bound(&batch, row))
                .fold(0_usize, usize::saturating_add);
            let group_memory = group_expression_memory
                .saturating_mul(13)
                .saturating_add(
                    group_by
                        .len()
                        .saturating_mul(size_of::<Value>())
                        .saturating_mul(2),
                )
                .saturating_add(size_of::<AggregateGroup>())
                .saturating_add(aggregates.len().saturating_mul(size_of::<AggregateState>()))
                .saturating_add(HASH_ENTRY_OVERHEAD);
            memory.ensure_transient(batch_bytes.saturating_add(group_memory))?;
            let values = group_by
                .iter()
                .map(|expression| expression.evaluate(&batch, row))
                .collect::<Result<Vec<_>, _>>()?;
            let key = values
                .iter()
                .cloned()
                .zip(key_collations)
                .map(|(value, collation)| {
                    normalized_group_hash_key(value, *collation).unwrap_or(Value::Null)
                })
                .collect::<Vec<_>>();
            if groups.len() == groups.capacity() {
                let growth = groups.capacity().max(1);
                reserve_hash_map_entries(
                    &mut groups,
                    growth,
                    size_of::<Vec<Value>>()
                        .saturating_add(size_of::<AggregateGroup>())
                        .saturating_add(HASH_ENTRY_OVERHEAD),
                    batch_bytes,
                    memory,
                )?;
            }
            let group = match groups.entry(key) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => {
                    let bytes = estimated_row_payload_bytes(&values)
                        .saturating_add(estimated_row_payload_bytes(entry.key()))
                        .saturating_add(
                            aggregates.len().saturating_mul(size_of::<AggregateState>()),
                        );
                    memory.ensure_transient(batch_bytes.saturating_add(bytes))?;
                    memory.reserve(bytes)?;
                    entry.insert(AggregateGroup {
                        values,
                        states: aggregates.iter().map(AggregateState::new).collect(),
                    })
                }
            };
            update_aggregate_states(
                &batch,
                row,
                batch_bytes,
                aggregates,
                &mut group.states,
                memory,
            )?;
        }
        groups_reserved =
            groups_reserved.saturating_add(memory.used().saturating_sub(before_groups));
    }

    if !spill_runs.is_empty() {
        spill_runs.push(write_aggregate_spill_run(&mut groups, memory)?);
        memory.release(groups_reserved);
        return merge_spilled_aggregate_groups(spill_runs, HashMap::new(), memory);
    }

    memory.reserve(groups.len().saturating_mul(size_of::<Vec<Value>>()))?;
    let mut rows = Vec::with_capacity(groups.len());
    for (_, group) in groups {
        let mut row = group.values;
        reserve_vec_elements(&mut row, group.states.len(), 0, memory)?;
        for state in group.states {
            row.push(state.finish(memory)?);
        }
        memory.reserve(estimated_row_payload_bytes(&row))?;
        rows.push(row);
    }
    Ok(MaterializedRows {
        rows,
        position: 0,
        spilled: None,
        ready: None,
    })
}

/// An aggregate with no GROUP BY, folded a column at a time per batch (see
/// `ungrouped_fold`). The profile records on the input how many aggregate
/// passes folded by column and how many fell back to the per-row update.
fn build_ungrouped_fold(
    input: &mut PullOperator,
    aggregates: &[CompiledAggregate],
    memory: &MemoryTracker,
) -> Result<MaterializedRows, ExecError> {
    use super::ungrouped_fold::{FoldTally, fold_batch};
    memory.reserve(aggregates.len().saturating_mul(size_of::<AggregateState>()))?;
    let mut states: Vec<AggregateState> = aggregates.iter().map(AggregateState::new).collect();
    let mut rows_buffer = Vec::new();
    let mut tally = FoldTally::default();
    let mut drained = fold_ungrouped_in_place(input, aggregates, &mut states, &mut tally, memory)?;
    // What the column fold declined is folded here, in the input's order.
    // The batches are still read a round ahead, so the scan, its filters
    // and a projection of computed arguments run on the workers; only the
    // fold is this thread's.
    let mut read_ahead = std::collections::VecDeque::new();
    let mut fuse = !super::switches::fused_fold_disabled();
    loop {
        if read_ahead.is_empty() && fuse && !drained {
            fuse = read_ahead_round(
                input,
                memory,
                rayon::current_num_threads().max(1),
                &mut read_ahead,
                &mut drained,
            )?;
        }
        let (batch, reserved) = match read_ahead.pop_front() {
            Some(entry) => entry,
            None if drained => break,
            None => match input.next_batch(memory)? {
                Some(batch) => (batch, 0),
                None => break,
            },
        };
        memory.check_interruption()?;
        let folded = fold_batch(
            &batch,
            aggregates,
            &mut states,
            &mut rows_buffer,
            &mut tally,
            memory,
        );
        drop(batch);
        memory.release(reserved);
        folded?;
    }
    super::ProfileNote::of(input).set(&format!(
        "ungrouped column fold: {} aggregate-batches by column, {} per row",
        tally.folded, tally.per_row
    ));
    let mut row = Vec::with_capacity(states.len());
    for state in states {
        row.push(state.finish(memory)?);
    }
    memory.reserve(estimated_row_payload_bytes(&row))?;
    Ok(MaterializedRows {
        rows: vec![row],
        position: 0,
        spilled: None,
        ready: None,
    })
}

/// Folds an ungrouped aggregate's input in fused rounds: each worker
/// decodes a slice of the table and folds it by column into states of its
/// own, and the workers' states merge into `states` when the rounds stop.
/// Answers whether the input is exhausted.
///
/// Only aggregates whose answer cannot depend on the order their rows are
/// folded in. A batch is folded into states of its own first and those
/// merged into the worker's, so a batch one of whose aggregates has no
/// column fold is left whole: it is folded here, on the calling thread,
/// which evaluates an argument row by row with the session's settings.
fn fold_ungrouped_in_place(
    input: &mut PullOperator,
    aggregates: &[CompiledAggregate],
    states: &mut [AggregateState],
    tally: &mut super::ungrouped_fold::FoldTally,
    memory: &MemoryTracker,
) -> Result<bool, ExecError> {
    use super::ungrouped_fold::{fold_batch, fold_batch_by_column};
    // Nor a distinct aggregate: every worker would keep a set of its own,
    // and a query whose one set fits the ceiling must not fail on several.
    if super::switches::fused_fold_disabled()
        || aggregates.iter().any(|aggregate| {
            aggregate.distinct || super::fused_join_fold::order_sensitive(aggregate).is_some()
        })
    {
        return Ok(false);
    }
    let workers = rayon::current_num_threads().max(1);
    let seat_bytes = aggregates.len().saturating_mul(size_of::<AggregateState>());
    if memory
        .reserve(seat_bytes.saturating_mul(workers + 1))
        .is_err()
    {
        return Ok(false);
    }
    let seats: Vec<std::sync::Mutex<Option<Vec<AggregateState>>>> =
        (0..=workers).map(|_| std::sync::Mutex::new(None)).collect();
    let poisoned = || ExecError::InvalidBatch("ungrouped fold seat poisoned");
    let folded = std::sync::atomic::AtomicUsize::new(0);
    let mut rows_buffer = Vec::new();
    let mut drained = false;
    let mut outcome = Ok(());
    while memory.used() <= memory.limit() / 2 {
        let round = input.fold_round(memory, usize::MAX, &|batch, _| {
            // What a batch's own states hold is gone with them; what the
            // worker's states grow by in the merge is charged to the query.
            let scratch = memory.unbounded_worker();
            let mut own: Vec<AggregateState> = aggregates.iter().map(AggregateState::new).collect();
            let mut rows = Vec::new();
            if !fold_batch_by_column(&batch, aggregates, &mut own, &mut rows, &scratch)? {
                return Ok(Some(batch));
            }
            let seat = rayon::current_thread_index().map_or(workers, |index| index.min(workers));
            let mut seat = seats[seat].lock().map_err(|_| poisoned())?;
            let kept =
                seat.get_or_insert_with(|| aggregates.iter().map(AggregateState::new).collect());
            for ((state, other), aggregate) in kept.iter_mut().zip(own).zip(aggregates) {
                state.merge(aggregate, other, memory)?;
            }
            folded.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(None)
        });
        match round {
            Err(error) => {
                outcome = Err(error);
                break;
            }
            Ok(FoldedRound::Unavailable) => break,
            Ok(FoldedRound::Done) => {
                drained = true;
                break;
            }
            Ok(FoldedRound::Round { returned }) => {
                crate::counters::count(|counters| counters.fused_rounds += 1);
                let declined = returned.len();
                for (_, batch) in returned {
                    fold_batch(&batch, aggregates, states, &mut rows_buffer, tally, memory)?;
                }
                // Batches that keep coming back have no column fold: the
                // pulled path folds them without the detour.
                if declined > folded.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
            }
        }
    }
    let folded = folded.into_inner();
    crate::counters::count(|counters| counters.fused_batches += folded as u64);
    tally.folded += folded.saturating_mul(aggregates.len());
    for seat in seats {
        let Some(kept) = seat
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        else {
            continue;
        };
        for ((state, other), aggregate) in states.iter_mut().zip(kept).zip(aggregates) {
            state.merge(aggregate, other, memory)?;
        }
    }
    memory.release(seat_bytes.saturating_mul(workers + 1));
    outcome.map(|()| drained)
}

#[allow(clippy::too_many_lines)]
/// One or two `DATEPART(column)` group expressions over packed temporal
/// columns, when every part is bounded enough for 20-bit packing.
fn date_part_key_source(
    group_by: &[CompiledExpr],
    batch: &RecordBatch,
) -> Option<TwoPassKeySource> {
    let part_of = |expr: &CompiledExpr| -> Option<(DatePart, usize)> {
        let CompiledExpr::Scalar {
            function: ScalarFunction::DatePart(part),
            args,
            ..
        } = expr
        else {
            return None;
        };
        // Only the parts the scatter can read straight off packed units. A
        // calendar-topology part (DAYOFWEEK, WEEK, QUARTER, ...) has no
        // units reading, so admitting it here failed every non-empty input
        // with "lost its packed units" instead of taking the general path.
        if !matches!(
            part,
            DatePart::Year
                | DatePart::Month
                | DatePart::Day
                | DatePart::Hour
                | DatePart::Minute
                | DatePart::Second
        ) {
            return None;
        }
        let [CompiledExpr::Column(column)] = args.as_slice() else {
            return None;
        };
        let vector = batch.column(*column)?;
        if !matches!(
            vector.data_type(),
            DataType::Date32 | DataType::DateTime64 { .. }
        ) {
            return None;
        }
        let (typed, _) = vector.typed()?;
        matches!(typed, crate::batch::TypedValues::Temporal { .. }).then_some((*part, *column))
    };
    match group_by {
        [only] => Some(TwoPassKeySource::DateParts {
            parts: [Some(part_of(only)?), None],
        }),
        [first, second] => Some(TwoPassKeySource::DateParts {
            parts: [Some(part_of(first)?), Some(part_of(second)?)],
        }),
        _ => None,
    }
}

/// Where a grouped aggregate picks up: batches already pulled from the
/// input, in order, and groups an earlier path closed into runs.
#[derive(Default)]
struct Resumed {
    pending: std::collections::VecDeque<RecordBatch>,
    runs: Vec<spill::ClosedRun>,
}

#[allow(clippy::too_many_lines)]
#[allow(clippy::too_many_arguments)]
fn build_buffered_hash_aggregate(
    input: &mut PullOperator,
    group_by: &[CompiledExpr],
    direct_columns: Option<&[usize]>,
    aggregates: &[CompiledAggregate],
    memory: &MemoryTracker,
    collation: Collation,
    key_collations: &[Collation],
) -> Result<MaterializedRows, ExecError> {
    let Some(first_batch) = input.next_batch(memory)? else {
        return Ok(MaterializedRows {
            rows: Vec::new(),
            position: 0,
            spilled: None,
            ready: None,
        });
    };
    // GROUP BY over date-part expressions (the Q5 shape): bounded int
    // domains ride the streaming two-pass without Value keys.
    if direct_columns.is_none()
        && let Some(keys) = date_part_key_source(group_by, &first_batch)
        && let Some(lanes) = two_pass_lanes(aggregates, &first_batch)
    {
        // The expressions go along: a later batch whose column carries no
        // units (one holding a zero date) evaluates them row by row.
        return super::two_pass::build_unit_key_two_pass_aggregate(
            input,
            first_batch,
            keys,
            group_by,
            &lanes,
            aggregates,
            memory,
            collation,
        );
    }
    // Few groups and no streaming two-pass for them: an expression key, or
    // an aggregate without a lane (a temporal MIN/MAX). Their rows fold by
    // column per group instead of through the general row loop.
    // The lane check goes first: it is cheap, and a query the two-pass
    // takes never pays for counting its first batch's keys.
    let small_group = (direct_columns.is_none()
        || two_pass_lanes(aggregates, &first_batch).is_none())
    .then(|| super::small_group_fold::suits(group_by, aggregates, &first_batch));
    if let Some(Err(reason)) = small_group {
        // Why a grouped aggregate went down the per-row path is otherwise
        // invisible: the profile shows only that it was slow.
        super::ProfileNote::of(input).set(&format!("small-group column fold declined: {reason}"));
    }
    let utf8_column = |column: &usize| {
        first_batch
            .column(*column)
            .is_some_and(|values| values.data_type() == DataType::Utf8)
    };
    let direct_eligible = match direct_columns {
        Some([column]) => first_batch.column(*column).is_some_and(|values| {
            matches!(
                values.data_type().storage_type(),
                DataType::Boolean | DataType::Int64 | DataType::UInt64 | DataType::Float64
            ) || (values.data_type() == DataType::Utf8
                && two_pass_lanes(aggregates, &first_batch).is_some())
        }),
        Some([first, second]) => {
            utf8_column(first)
                && utf8_column(second)
                && key_collations.windows(2).all(|pair| pair[0] == pair[1])
                && two_pass_lanes(aggregates, &first_batch).is_some()
        }
        _ => false,
    };
    // What the fold left when its keys outgrew it: its groups as closed
    // runs, and the batches it pulled without folding. The path below takes
    // both, so the answer is the one it would have given from the first row.
    let mut resumed = Resumed::default();
    if let Some(Ok(())) = small_group {
        match super::small_group_fold::build_small_group_fold(
            input,
            first_batch,
            &group_by[0],
            aggregates,
            memory,
            key_collations.first().copied().unwrap_or(collation),
        )? {
            super::small_group_fold::Folded::Finished(rows) => return Ok(rows),
            super::small_group_fold::Folded::HandedOver { runs, pending } => {
                resumed = Resumed { pending, runs };
            }
        }
    } else {
        // Too many groups for that fold, and a key whose packed units identify
        // it - a DATE or DATETIME column, or an expression with a packed kernel
        // such as `DATE(occurred_at)`: the units are the key of the streaming
        // two-pass, a day number or a count as dense as the days the rows
        // cover, in place of a value built, normalized and hashed per row.
        if let [key] = group_by
            && let Some(group_type) = super::two_pass::unit_key_type(key, &first_batch)
            && let Some(lanes) = two_pass_lanes(aggregates, &first_batch)
        {
            super::ProfileNote::of(input).set("two-pass over the key's packed units");
            let column = key
                .column_index()
                .unwrap_or_else(|| first_batch.columns().len());
            return super::two_pass::build_unit_key_two_pass_aggregate(
                input,
                first_batch,
                TwoPassKeySource::Int { column, group_type },
                std::slice::from_ref(key),
                &lanes,
                aggregates,
                memory,
                key_collations.first().copied().unwrap_or(collation),
            );
        }
        // A composite key, or one sparse integer key, whose aggregates all
        // reduce to exact totals: the key packs into fixed-width cells and
        // the rows fold into per-partition tables with no merge after.
        if let Some(columns) = direct_columns {
            match super::packed_group::PackedGroupPlan::of(
                columns,
                aggregates,
                &first_batch,
                key_collations,
            ) {
                Ok(plan) => {
                    return super::packed_group::build_packed_group_aggregate(
                        input,
                        first_batch,
                        &plan,
                        aggregates,
                        memory,
                        key_collations,
                    );
                }
                Err(reason) => {
                    super::ProfileNote::of(input)
                        .set(&format!("packed-key fold declined: {reason}"));
                }
            }
        }
        resumed.pending.push_back(first_batch);
    }
    if direct_eligible {
        // Single int-typed group columns take the sequential direct path:
        // its scalar index avoids the per-row Vec<Value> keys and the
        // per-round global merges that the buffered parallel path pays.
        // Routing them through the parallel path regressed Q6 (2M groups
        // over 20M rows) from seconds to minutes — e02's parallel win used
        // dense arrays at low cardinality and does not transfer to sparse
        // high-cardinality keys. Parallel high-cardinality aggregation
        // needs a partitioned design and its own experiment first.
        return build_direct_column_aggregate(
            input,
            resumed,
            direct_columns.expect("matched direct columns"),
            aggregates,
            memory,
            collation,
            key_collations,
        );
    }

    let mut groups = HashMap::<Vec<Value>, AggregateGroup>::new();
    // Bytes reserved for the live group map (entries plus state growth),
    // measured through used() snapshots around the sequential merge section
    // so state-internal reserves (distinct sets) are included.
    let mut groups_reserved = 0_usize;
    let Resumed {
        pending: mut first_batches,
        runs: mut spill_runs,
    } = resumed;
    let mut waves_debug = (0_usize, 0_usize);
    // Batches a fused round read ahead, in the input's order, each with
    // the bytes already reserved for it.
    let mut read_ahead = std::collections::VecDeque::<(RecordBatch, usize)>::new();
    let mut fuse = !super::switches::fused_fold_disabled();
    let mut drained = false;
    let per_row_upper = group_by
        .len()
        .saturating_mul(size_of::<Value>())
        .saturating_mul(2)
        .saturating_add(aggregates.len().saturating_mul(size_of::<AggregateState>()))
        .saturating_add(size_of::<AggregateGroup>())
        .saturating_add(HASH_ENTRY_OVERHEAD)
        .saturating_add(256);
    loop {
        let round = aggregate_round_batches();
        let mut batches = Vec::with_capacity(round);
        let mut batch_reserved = 0_usize;
        let mut selected_rows = 0_usize;
        // What the query already holds when the round opens - the map, and
        // whatever the operators below keep, such as a join's resident
        // build - is not this round's to spend.
        let held_before = memory.used();
        let room = memory.limit().saturating_sub(held_before);
        // The share of the ceiling the aggregate's own state can use: the
        // ceiling less what the operators below hold. The spill and wave
        // thresholds are fractions of it - as fractions of the whole
        // ceiling they spilled this map at every round once a join below
        // held three quarters, freeing almost nothing each time.
        let outside = held_before.saturating_sub(groups_reserved);
        let own_limit = memory.limit().saturating_sub(outside);
        let pressed = |used: usize| used.saturating_sub(outside) > own_limit.saturating_mul(3) / 4;
        // Pressure alone does not make a run worth writing: the batches a
        // round holds and the bound a wave reserves are the aggregate's own
        // too, and under a ceiling of a few megabytes they pass the line by
        // themselves. The map was then written out before every group it
        // merged - ninety thousand runs of a group or two for thirty
        // thousand groups - freeing nothing each time. A run is written
        // under pressure once the map holds a real share of what a spill
        // can free; a reservation the ceiling refuses still spills whatever
        // the map holds.
        let worth_a_run = |map_bytes: usize| map_bytes >= (own_limit / 16).max(MIN_PRESSED_RUN);
        while batches.len() < round {
            if first_batches.is_empty() && read_ahead.is_empty() && fuse && !drained {
                fuse = read_ahead_round(
                    input,
                    memory,
                    round - batches.len(),
                    &mut read_ahead,
                    &mut drained,
                )?;
            }
            let (batch, reserved) = match first_batches.pop_front() {
                Some(batch) => (Some(batch), 0),
                None => match read_ahead.pop_front() {
                    Some((batch, reserved)) => (Some(batch), reserved),
                    None if drained => (None, 0),
                    None => (input.next_batch(memory)?, 0),
                },
            };
            let Some(batch) = batch else {
                break;
            };
            let bytes = batch.estimated_bytes();
            match if reserved > 0 {
                Ok(())
            } else {
                reserve_or_spill_groups(
                    bytes,
                    &mut groups,
                    &mut groups_reserved,
                    &mut spill_runs,
                    memory,
                )
            } {
                Ok(()) => {}
                Err(ExecError::MemoryLimitExceeded { .. }) if !batches.is_empty() => {
                    // Nothing left to spill and the round already holds
                    // batches: the round is as large as this ceiling allows.
                    // Merge what is buffered and let this batch open the
                    // next round, rather than failing a query whose map was
                    // just spilled to make room for exactly this.
                    first_batches.push_front(batch);
                    break;
                }
                Err(error) => return Err(error),
            }
            batch_reserved = batch_reserved.saturating_add(bytes);
            selected_rows = selected_rows.saturating_add(batch.visible_row_count());
            batches.push(batch);
            // Tight ceilings cap the round instead of reserving a
            // conservative upper bound larger than the whole budget; the
            // default ceiling keeps full 8-batch rounds. The round also
            // stops once it has taken half the room it opened with:
            // gathering to the brim left the first group nothing to reserve
            // against, and an empty map has nothing to spill for it. Room,
            // not the ceiling: measured against the ceiling, a query whose
            // joins below hold half of it cut every round to one batch, and
            // the aggregate ran one morsel at a time on a pool of eight.
            if selected_rows.saturating_mul(per_row_upper) > room / 4
                || memory.used().saturating_sub(held_before) > room / 2
            {
                break;
            }
        }
        if batches.is_empty() {
            break;
        }
        // The round's rows are cut into morsels, and the morsels run in
        // WAVES: each wave reserves the pessimistic every-row-is-a-group
        // bound for its own rows only, sized to the room below the spill
        // pressure line. A round used to reserve that bound for all of its
        // rows at once, so a 64 MiB query whose scan already held 21 MB of
        // ready batches asked 55 MB for one round and failed where it should
        // have run the round in smaller pieces; and a wave sized to the
        // whole remainder pushed the tracker over the pressure line every
        // time, spilling a fifty-group map once per wave. A wave still runs
        // on the whole pool whenever memory allows it; only the rows in
        // flight shrink.
        let morsels = split_into_morsels(&batches);
        let mut next_morsel = 0;
        // Physical rows of `morsels[next_morsel]` already run by an earlier
        // wave, when a morsel had to be cut to fit the budget.
        let mut morsel_offset = 0;
        while next_morsel < morsels.len() {
            // Fill to half the ceiling, not to the spill pressure line: the
            // partial builds reserve on top of the wave's bound, and a wave
            // that lands exactly on the line makes the first merge spill.
            // Never below a thousand rows' worth, so a ceiling the scan has
            // mostly filled still moves the query forward in real steps;
            // `reserve_or_spill_groups` spills the map to fit that.
            let wave_budget = match (outside + own_limit / 2).saturating_sub(memory.used()) {
                0 => memory.remaining() / 4,
                headroom => headroom,
            }
            .max(per_row_upper.saturating_mul(WAVE_ROWS_FLOOR))
            // ...and never to the brim: the merge that follows reserves its
            // first entries against what is left, and an empty map has
            // nothing to spill to make room for them.
            .min(memory.remaining().saturating_sub(WAVE_RESERVE_FLOOR));
            let mut wave: Vec<Morsel<'_>> = Vec::new();
            let mut wave_upper = 0_usize;
            while next_morsel < morsels.len() {
                let morsel = &morsels[next_morsel];
                let rest = Morsel {
                    batch: morsel.batch,
                    rows: morsel.rows.start + morsel_offset..morsel.rows.end,
                };
                let upper = rest.selected_count().saturating_mul(per_row_upper);
                if wave_upper.saturating_add(upper) <= wave_budget {
                    wave_upper = wave_upper.saturating_add(upper);
                    wave.push(rest);
                    next_morsel += 1;
                    morsel_offset = 0;
                    continue;
                }
                if wave.is_empty() {
                    // Too large for the budget whole: run the prefix that
                    // fits and leave the remainder for the next wave.
                    let rows = wave_budget
                        .checked_div(per_row_upper)
                        .unwrap_or(rest.rows.len())
                        .clamp(1, rest.rows.len());
                    let prefix = Morsel {
                        batch: rest.batch,
                        rows: rest.rows.start..rest.rows.start + rows,
                    };
                    wave_upper = prefix.selected_count().saturating_mul(per_row_upper);
                    wave.push(prefix);
                    morsel_offset += rows;
                    if morsel_offset >= morsel.rows.len() {
                        next_morsel += 1;
                        morsel_offset = 0;
                    }
                }
                break;
            }
            waves_debug.0 += 1;
            waves_debug.1 += wave.len();
            let wave = wave.as_slice();
            reserve_or_spill_groups(
                wave_upper,
                &mut groups,
                &mut groups_reserved,
                &mut spill_runs,
                memory,
            )?;
            let mut used_before_merge = memory.used();
            // The batch and its upper bound were reserved through the spill-on-
            // failure path, but building the partial groups reserves again, in
            // small pieces, and can land on a budget already filled to within a
            // hundred bytes: a 136-byte key with nothing left fails the query
            // where it should have spilled. So spill BEFORE the build when the
            // ceiling is close, and if the build still runs out while the map
            // holds groups, spill, hand back what the failed build took, and
            // build once more.
            if pressed(memory.used()) && worth_a_run(groups_reserved) && !groups.is_empty() {
                spill_runs.push(write_aggregate_spill_run(&mut groups, memory)?);
                memory.release(groups_reserved);
                groups_reserved = 0;
                used_before_merge = memory.used();
            }
            // The partial groups are charged to one scratch tracker the
            // wave's workers share: it holds at most what the query has left
            // and charges the server's budget, so a wave whose groups outgrow
            // the room fails here and the map spills, and dropping the
            // scratch once the partials are merged hands their charge back.
            // A tracker without a limit let a wave of distinct sets or long
            // keys grow past both ceilings unseen.
            let build_partials = |scratch: &MemoryTracker| {
                wave.par_iter()
                    .map(|morsel| {
                        direct_columns.map_or_else(
                            || {
                                build_local_expression_groups(
                                    morsel,
                                    group_by,
                                    aggregates,
                                    scratch,
                                    key_collations,
                                )
                            },
                            |columns| {
                                build_local_direct_groups(
                                    morsel,
                                    columns,
                                    aggregates,
                                    scratch,
                                    key_collations,
                                )
                            },
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()
            };
            let mut scratch = memory.bounded_worker();
            let partials = match build_partials(&scratch) {
                Ok(partials) => partials,
                Err(ExecError::MemoryLimitExceeded { .. }) if !groups.is_empty() => {
                    // The failed build's partials are gone; their scratch
                    // goes too, before the spill, so the run being written
                    // has the room their charge held.
                    drop(scratch);
                    spill_runs.push(write_aggregate_spill_run(&mut groups, memory)?);
                    memory.release(groups_reserved);
                    groups_reserved = 0;
                    used_before_merge = memory.used();
                    scratch = memory.bounded_worker();
                    build_partials(&scratch)?
                }
                Err(error) => return Err(error),
            };
            // What the map has grown by since the partials were built: its
            // new entries and what their states took.
            let mut merge_began = memory.used();
            for partial in partials {
                for entry in partial {
                    let mut pending = Some(entry);
                    while let Some((key, partial_group)) = pending.take() {
                        // Spill BEFORE merging when the ceiling is close, not
                        // after a merge has failed. A merge that runs out
                        // part-way cannot be retried: the group has already
                        // been partially updated, so the entry cannot be handed
                        // back and the error escapes instead of spilling. A
                        // group's COUNT(DISTINCT) sets grow through exactly that
                        // path, which is why this query failed where it should
                        // have spilled once anything else held a large share of
                        // the budget.
                        let map_bytes = groups_reserved
                            .saturating_add(memory.used().saturating_sub(merge_began));
                        if pressed(memory.used()) && worth_a_run(map_bytes) && !groups.is_empty() {
                            groups_reserved = groups_reserved
                                .saturating_add(memory.used().saturating_sub(used_before_merge));
                            spill_runs.push(write_aggregate_spill_run(&mut groups, memory)?);
                            memory.release(groups_reserved);
                            groups_reserved = 0;
                            used_before_merge = memory.used();
                            merge_began = used_before_merge;
                        }
                        match merge_partial_group(
                            &mut groups,
                            key,
                            partial_group,
                            aggregates,
                            batch_reserved,
                            memory,
                        ) {
                            Ok(()) => {}
                            // The entry was handed back untouched, so spilling
                            // the map here and retrying it is safe.
                            Err((ExecError::MemoryLimitExceeded { .. }, Some(returned)))
                                if !groups.is_empty() =>
                            {
                                groups_reserved = groups_reserved.saturating_add(
                                    memory.used().saturating_sub(used_before_merge),
                                );
                                spill_runs.push(write_aggregate_spill_run(&mut groups, memory)?);
                                memory.release(groups_reserved);
                                groups_reserved = 0;
                                used_before_merge = memory.used();
                                merge_began = used_before_merge;
                                pending = Some(returned);
                            }
                            Err((error, _)) => return Err(error),
                        }
                    }
                }
            }
            // Every partial is merged and gone; so is its charge.
            drop(scratch);
            groups_reserved =
                groups_reserved.saturating_add(memory.used().saturating_sub(used_before_merge));
            memory.release(wave_upper);
        }
        memory.release(batch_reserved);
        // Proactive spill at half the ceiling, mirroring the sort spill:
        // upstream scans size their working sets from the remaining
        // headroom, so a group map that hoards the budget until hard
        // failure starves them.
        //
        // Total pressure counts as well as the map's own share. Watching only
        // `groups_reserved` assumes the map is what fills the budget, and it
        // usually is - but a group's COUNT(DISTINCT) sets grow through a path
        // this retry does not cover, so when anything else holds a large part
        // of the ceiling those sets hit it first and the query fails where it
        // should have spilled. Larger batches make that ordinary rather than
        // rare, since a batch in flight is then a real share of the budget.
        let under_pressure = pressed(memory.used()) && worth_a_run(groups_reserved);
        if (groups_reserved > own_limit / 2 || under_pressure) && !groups.is_empty() {
            spill_runs.push(write_aggregate_spill_run(&mut groups, memory)?);
            memory.release(groups_reserved);
            groups_reserved = 0;
        }
    }
    if std::env::var_os("PINTAIL_AGG_DEBUG").is_some() {
        crate::trace_line(format_args!(
            "[agg] general path: {} groups, {} waves over {} morsels, {} spill runs",
            groups.len(),
            waves_debug.0,
            waves_debug.1,
            spill_runs.len()
        ));
    }
    if spill_runs.is_empty() {
        return finish_aggregate_groups(groups.into_values(), memory);
    }
    memory.release(groups_reserved);
    merge_spilled_aggregate_groups(spill_runs, groups, memory)
}

/// The error and, when the failure struck *before* the entry touched the
/// map, the entry itself so the caller can spill and retry it; `None`
/// means a mid-merge failure that cannot be replayed.
pub(super) type MergeGroupFailure = (ExecError, Option<(Vec<Value>, AggregateGroup)>);

/// Merges one partial group into the live map. A memory failure *before*
/// the entry touches the map hands the entry back (`Some`) so the caller
/// can spill and retry it; a failure while merging states cannot be
/// replayed and returns `None`.
pub(super) fn merge_partial_group(
    groups: &mut HashMap<Vec<Value>, AggregateGroup>,
    key: Vec<Value>,
    partial_group: AggregateGroup,
    aggregates: &[CompiledAggregate],
    batch_reserved: usize,
    memory: &MemoryTracker,
) -> Result<(), MergeGroupFailure> {
    if groups.len() == groups.capacity() {
        let growth = groups.capacity().max(64);
        // No transient headroom for the batches: the round already holds
        // them as a persistent reservation, and asking for them again here
        // made a 64 MiB ceiling refuse a 10 MiB batch it had already paid
        // for, on the first round, with an empty map and nothing to spill.
        let _ = batch_reserved;
        if let Err(error) = reserve_hash_map_entries(
            groups,
            growth,
            size_of::<Vec<Value>>()
                .saturating_add(size_of::<AggregateGroup>())
                .saturating_add(HASH_ENTRY_OVERHEAD),
            0,
            memory,
        ) {
            return Err((error, Some((key, partial_group))));
        }
    }
    let group = match groups.entry(key) {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => {
            let bytes = estimated_row_payload_bytes(&partial_group.values)
                .saturating_add(estimated_row_payload_bytes(entry.key()))
                .saturating_add(aggregates.len().saturating_mul(size_of::<AggregateState>()));
            if let Err(error) = memory.reserve(bytes) {
                return Err((error, Some((entry.into_key(), partial_group))));
            }
            entry.insert(AggregateGroup {
                values: partial_group.values,
                states: aggregates.iter().map(AggregateState::new).collect(),
            })
        }
    };
    for ((state, partial_state), aggregate) in group
        .states
        .iter_mut()
        .zip(partial_group.states)
        .zip(aggregates)
    {
        state
            .merge(aggregate, partial_state, memory)
            .map_err(|error| (error, None))?;
    }
    Ok(())
}

/// Reserves `bytes`, spilling the live group map as an on-disk run and
/// retrying once when the first attempt exceeds the memory ceiling. Only
/// reserves made *between* merge sections are safe to retry this way; a
/// failure mid-merge propagates because the interrupted group state cannot
/// be replayed.
fn reserve_or_spill_groups(
    bytes: usize,
    groups: &mut HashMap<Vec<Value>, AggregateGroup>,
    groups_reserved: &mut usize,
    spill_runs: &mut Vec<spill::ClosedRun>,
    memory: &MemoryTracker,
) -> Result<(), ExecError> {
    match memory.reserve(bytes) {
        Ok(()) => Ok(()),
        Err(ExecError::MemoryLimitExceeded { .. }) if !groups.is_empty() => {
            spill_runs.push(write_aggregate_spill_run(groups, memory)?);
            memory.release(*groups_reserved);
            *groups_reserved = 0;
            memory.reserve(bytes)
        }
        Err(error) => Err(error),
    }
}

struct SpilledGroupEntry {
    /// The group key, encoded once at spill time; the k-way merge orders
    /// and matches entries on these exact bytes.
    key: Vec<u8>,
    values: Vec<Value>,
    states: Vec<SpilledAggregateState>,
}

struct SpilledAggregateState {
    value: SpilledAggregateValue,
    /// Drained DISTINCT keys; revival replays them through the regular
    /// update path, which rebuilds the int-set/value-set split.
    seen: Option<Vec<Value>>,
}

/// Spillable mirror of [`AggregateValue`]. `i128` units travel as decimal
/// strings so the encoding stays independent of integer width.
enum SpilledAggregateValue {
    GroupConcat(Vec<(Vec<Value>, Value)>),
    JsonArrayAgg(Vec<String>),

    Count(u64),
    Sum(Option<Value>),
    DecimalSum {
        units: String,
        scale: u8,
        float_output: bool,
    },
    WideIntegerSum {
        total: String,
        unsigned: bool,
    },
    Average {
        sum: f64,
        count: u64,
    },
    DecimalAverage {
        units: String,
        scale: u8,
        count: u64,
    },
    Minimum(Option<Value>),
    Maximum(Option<Value>),
    AnyValue(Option<Value>),
    Moments {
        count: u64,
        mean: f64,
        m2: f64,
        sample: bool,
        stddev: bool,
    },
    BitFold {
        accumulator: u64,
        seen: bool,
    },
    BinaryBitFold {
        accumulator: Option<Vec<u8>>,
        width: u32,
        identity: u8,
    },
}

fn spill_aggregate_state(state: AggregateState) -> Result<SpilledAggregateState, ExecError> {
    let AggregateState {
        value,
        seen,
        collation,
        units,
        ..
    } = state;
    let value = match value {
        AggregateValue::Count(count) => SpilledAggregateValue::Count(count),
        AggregateValue::Sum(sum) => SpilledAggregateValue::Sum(sum),
        AggregateValue::DecimalSum {
            units,
            scale,
            float_output,
        } => SpilledAggregateValue::DecimalSum {
            units: units.spilled(),
            scale,
            float_output,
        },
        AggregateValue::WideIntegerSum { total, unsigned } => {
            SpilledAggregateValue::WideIntegerSum {
                total: total.to_string(),
                unsigned,
            }
        }
        AggregateValue::Average { sum, count } => SpilledAggregateValue::Average { sum, count },
        AggregateValue::DecimalAverage {
            units,
            scale,
            count,
        } => SpilledAggregateValue::DecimalAverage {
            units: units.spilled(),
            scale,
            count,
        },
        AggregateValue::Minimum(value) => SpilledAggregateValue::Minimum(value),
        AggregateValue::Maximum(value) => SpilledAggregateValue::Maximum(value),
        AggregateValue::AnyValue(value) => SpilledAggregateValue::AnyValue(value),
        AggregateValue::Moments {
            count,
            mean,
            m2,
            sample,
            stddev,
        } => SpilledAggregateValue::Moments {
            count,
            mean,
            m2,
            sample,
            stddev,
        },
        AggregateValue::BitFold { accumulator, seen } => {
            SpilledAggregateValue::BitFold { accumulator, seen }
        }
        AggregateValue::BinaryBitFold {
            accumulator,
            width,
            identity,
        } => SpilledAggregateValue::BinaryBitFold {
            accumulator,
            width,
            identity,
        },
        AggregateValue::GroupConcat { items, .. } => SpilledAggregateValue::GroupConcat(
            items
                .into_iter()
                .map(|item| (item.keys.into_values(), item.value))
                .collect(),
        ),
        AggregateValue::JsonArrayAgg { items } => SpilledAggregateValue::JsonArrayAgg(items),
        AggregateValue::JsonObjectAgg { .. } => {
            return Err(ExecError::InvalidPhysicalPlan(
                "aggregation spill reached a non-spillable aggregate state",
            ));
        }
    };
    Ok(SpilledAggregateState {
        value,
        seen: seen.map(|seen| {
            seen.drain_values(KeyDomain {
                collation,
                units,
                replays: false,
            })
        }),
    })
}

fn spilled_units(units: &str) -> Result<ExactUnits, ExecError> {
    units
        .parse::<i128>()
        .map(ExactUnits::Narrow)
        .ok()
        .or_else(|| {
            pintail_types::parse_decimal_wide(units, 0)
                .map(|units| ExactUnits::Wide(Box::new(units)))
        })
        .ok_or_else(|| ExecError::Source("aggregate spill decode: bad decimal units".to_owned()))
}

/// Rebuilds a live aggregate state from its spilled form. DISTINCT states
/// replay their seen keys through the regular update path; everything else
/// restores the accumulator directly (the extreme caches stay invalidated,
/// exactly as after a merge).
fn revive_aggregate_state(
    spilled: SpilledAggregateState,
    aggregate: &CompiledAggregate,
    memory: &MemoryTracker,
) -> Result<AggregateState, ExecError> {
    let mut state = AggregateState::new(aggregate);
    if let SpilledAggregateValue::GroupConcat(items) = spilled.value {
        for (keys, value) in items {
            state.update_group_concat(value, ConcatKeys::from_values(keys), memory)?;
        }
        return Ok(state);
    }
    if let Some(keys) = spilled.seen {
        for key in keys {
            state.absorb_distinct(aggregate, &key, memory)?;
        }
        return Ok(state);
    }
    state.value = match spilled.value {
        SpilledAggregateValue::GroupConcat(_) => unreachable!("restored above"),
        SpilledAggregateValue::JsonArrayAgg(items) => {
            memory.reserve(
                items
                    .len()
                    .saturating_mul(size_of::<String>())
                    .saturating_add(items.iter().map(String::len).sum::<usize>()),
            )?;
            AggregateValue::JsonArrayAgg { items }
        }

        SpilledAggregateValue::Count(count) => AggregateValue::Count(count),
        SpilledAggregateValue::AnyValue(value) => AggregateValue::AnyValue(value),
        SpilledAggregateValue::Moments {
            count,
            mean,
            m2,
            sample,
            stddev,
        } => AggregateValue::Moments {
            count,
            mean,
            m2,
            sample,
            stddev,
        },
        SpilledAggregateValue::BitFold { accumulator, seen } => {
            AggregateValue::BitFold { accumulator, seen }
        }
        SpilledAggregateValue::BinaryBitFold {
            accumulator,
            width,
            identity,
        } => {
            memory.reserve(accumulator.as_ref().map_or(0, Vec::len))?;
            AggregateValue::BinaryBitFold {
                accumulator,
                width,
                identity,
            }
        }
        SpilledAggregateValue::Sum(sum) => AggregateValue::Sum(sum),
        SpilledAggregateValue::DecimalSum {
            units,
            scale,
            float_output,
        } => AggregateValue::DecimalSum {
            units: spilled_units(&units)?,
            scale,
            float_output,
        },
        SpilledAggregateValue::WideIntegerSum { total, unsigned } => {
            AggregateValue::WideIntegerSum {
                total: total.parse().map_err(|_| ExecError::NumericOverflow)?,
                unsigned,
            }
        }
        SpilledAggregateValue::Average { sum, count } => AggregateValue::Average { sum, count },
        SpilledAggregateValue::DecimalAverage {
            units,
            scale,
            count,
        } => AggregateValue::DecimalAverage {
            units: spilled_units(&units)?,
            scale,
            count,
        },
        SpilledAggregateValue::Minimum(value) => AggregateValue::Minimum(value),
        SpilledAggregateValue::Maximum(value) => AggregateValue::Maximum(value),
    };
    Ok(state)
}

/// Drains the live group map into one closed, sorted on-disk run: entries
/// ordered by their encoded group key, one length-framed record each.
pub(super) fn write_aggregate_spill_run(
    groups: &mut HashMap<Vec<Value>, AggregateGroup>,
    memory: &MemoryTracker,
) -> Result<spill::ClosedRun, ExecError> {
    let mut entries = groups
        .drain()
        .map(|(key, group)| {
            let mut encoder = spill::Encoder::with_capacity(32);
            encoder.values(&key);
            Ok(SpilledGroupEntry {
                key: encoder.finish(),
                values: group.values,
                states: group
                    .states
                    .into_iter()
                    .map(spill_aggregate_state)
                    .collect::<Result<_, _>>()?,
            })
        })
        .collect::<Result<Vec<_>, ExecError>>()?;
    entries.sort_unstable_by(|left, right| left.key.cmp(&right.key));
    let mut writer = spill::RunWriter::create("pintail-aggregate-spill-", memory.spill())
        .map_err(|error| ExecError::Source(format!("aggregate spill create: {error}")))?;
    for entry in entries {
        let mut encoder = spill::Encoder::with_capacity(entry.key.len() + 64);
        encoder.bytes(&entry.key);
        encoder.values(&entry.values);
        encoder.count(entry.states.len());
        for state in &entry.states {
            encode_aggregate_state(&mut encoder, state);
        }
        writer
            .write(&encoder.finish())
            .map_err(|error| ExecError::Source(format!("aggregate spill write: {error}")))?;
    }
    writer
        .finish()
        .map_err(|error| ExecError::Source(format!("aggregate spill flush: {error}")))
}

/// The encoded group key, which leads every spilled record so a merge
/// pass can order records without decoding their states.
fn decode_group_key(payload: &[u8]) -> Result<Vec<u8>, String> {
    spill::Decoder::new(payload).bytes().map(<[u8]>::to_vec)
}

fn decode_group_entry(payload: &[u8]) -> Result<SpilledGroupEntry, ExecError> {
    let mut decoder = spill::Decoder::new(payload);
    (|| {
        let key = decoder.bytes()?.to_vec();
        let values = decoder.values()?;
        let count = decoder.count()?;
        let mut states = Vec::with_capacity(count.min(64));
        for _ in 0..count {
            states.push(decode_aggregate_state(&mut decoder)?);
        }
        Ok::<_, String>(SpilledGroupEntry {
            key,
            values,
            states,
        })
    })()
    .map_err(|error| ExecError::Source(format!("aggregate spill decode: {error}")))
}

const AGGREGATE_COUNT: u8 = 0;
const AGGREGATE_SUM: u8 = 1;
const AGGREGATE_DECIMAL_SUM: u8 = 2;
const AGGREGATE_AVERAGE: u8 = 3;
const AGGREGATE_DECIMAL_AVERAGE: u8 = 4;
const AGGREGATE_MINIMUM: u8 = 5;
const AGGREGATE_MAXIMUM: u8 = 6;
const AGGREGATE_ANY_VALUE: u8 = 7;
const AGGREGATE_MOMENTS: u8 = 8;
const AGGREGATE_BIT_FOLD: u8 = 9;
const AGGREGATE_GROUP_CONCAT: u8 = 10;
const AGGREGATE_JSON_ARRAY: u8 = 11;
const AGGREGATE_BINARY_BIT_FOLD: u8 = 12;
const AGGREGATE_WIDE_INTEGER_SUM: u8 = 13;

// Keep each spill tag beside its payload layout.
#[allow(clippy::too_many_lines)]
fn encode_aggregate_state(encoder: &mut spill::Encoder, state: &SpilledAggregateState) {
    match &state.value {
        SpilledAggregateValue::GroupConcat(items) => {
            encoder.u8(AGGREGATE_GROUP_CONCAT);
            encoder.count(items.len());
            for (keys, value) in items {
                encoder.values(keys);
                encoder.value(value);
            }
        }
        SpilledAggregateValue::JsonArrayAgg(items) => {
            encoder.u8(AGGREGATE_JSON_ARRAY);
            encoder.count(items.len());
            for item in items {
                encoder.str(item);
            }
        }

        SpilledAggregateValue::AnyValue(value) => {
            encoder.u8(AGGREGATE_ANY_VALUE);
            encoder.optional_value(value.as_ref());
        }
        SpilledAggregateValue::Moments {
            count,
            mean,
            m2,
            sample,
            stddev,
        } => {
            encoder.u8(AGGREGATE_MOMENTS);
            encoder.u64(*count);
            encoder.f64(*mean);
            encoder.f64(*m2);
            encoder.bool(*sample);
            encoder.bool(*stddev);
        }
        SpilledAggregateValue::BinaryBitFold {
            accumulator,
            width,
            identity,
        } => {
            encoder.u8(AGGREGATE_BINARY_BIT_FOLD);
            encoder.u32(*width);
            encoder.u8(*identity);
            encoder.bool(accumulator.is_some());
            if let Some(bytes) = accumulator {
                encoder.bytes(bytes);
            }
        }
        SpilledAggregateValue::BitFold { accumulator, seen } => {
            encoder.u8(AGGREGATE_BIT_FOLD);
            encoder.u64(*accumulator);
            encoder.bool(*seen);
        }
        SpilledAggregateValue::Count(count) => {
            encoder.u8(AGGREGATE_COUNT);
            encoder.u64(*count);
        }
        SpilledAggregateValue::Sum(sum) => {
            encoder.u8(AGGREGATE_SUM);
            encoder.optional_value(sum.as_ref());
        }
        SpilledAggregateValue::DecimalSum {
            units,
            scale,
            float_output,
        } => {
            encoder.u8(AGGREGATE_DECIMAL_SUM);
            encoder.str(units);
            encoder.u8(*scale);
            encoder.bool(*float_output);
        }
        SpilledAggregateValue::WideIntegerSum { total, unsigned } => {
            encoder.u8(AGGREGATE_WIDE_INTEGER_SUM);
            encoder.str(total);
            encoder.bool(*unsigned);
        }
        SpilledAggregateValue::Average { sum, count } => {
            encoder.u8(AGGREGATE_AVERAGE);
            encoder.f64(*sum);
            encoder.u64(*count);
        }
        SpilledAggregateValue::DecimalAverage {
            units,
            scale,
            count,
        } => {
            encoder.u8(AGGREGATE_DECIMAL_AVERAGE);
            encoder.str(units);
            encoder.u8(*scale);
            encoder.u64(*count);
        }
        SpilledAggregateValue::Minimum(value) => {
            encoder.u8(AGGREGATE_MINIMUM);
            encoder.optional_value(value.as_ref());
        }
        SpilledAggregateValue::Maximum(value) => {
            encoder.u8(AGGREGATE_MAXIMUM);
            encoder.optional_value(value.as_ref());
        }
    }
    match &state.seen {
        None => encoder.bool(false),
        Some(seen) => {
            encoder.bool(true);
            encoder.values(seen);
        }
    }
}

fn decode_aggregate_state(
    decoder: &mut spill::Decoder<'_>,
) -> Result<SpilledAggregateState, String> {
    let value = match decoder.u8()? {
        AGGREGATE_GROUP_CONCAT => {
            let count = decoder.count()?;
            let items = (0..count)
                .map(|_| Ok((decoder.values()?, decoder.value()?)))
                .collect::<Result<Vec<_>, String>>()?;
            SpilledAggregateValue::GroupConcat(items)
        }
        AGGREGATE_JSON_ARRAY => {
            let count = decoder.count()?;
            SpilledAggregateValue::JsonArrayAgg(
                (0..count)
                    .map(|_| decoder.string())
                    .collect::<Result<Vec<_>, _>>()?,
            )
        }

        AGGREGATE_COUNT => SpilledAggregateValue::Count(decoder.u64()?),
        AGGREGATE_ANY_VALUE => SpilledAggregateValue::AnyValue(decoder.optional_value()?),
        AGGREGATE_MOMENTS => SpilledAggregateValue::Moments {
            count: decoder.u64()?,
            mean: decoder.f64()?,
            m2: decoder.f64()?,
            sample: decoder.bool()?,
            stddev: decoder.bool()?,
        },
        AGGREGATE_BINARY_BIT_FOLD => {
            let width = decoder.u32()?;
            let identity = decoder.u8()?;
            let accumulator = if decoder.bool()? {
                Some(decoder.bytes()?.to_vec())
            } else {
                None
            };
            SpilledAggregateValue::BinaryBitFold {
                accumulator,
                width,
                identity,
            }
        }
        AGGREGATE_BIT_FOLD => SpilledAggregateValue::BitFold {
            accumulator: decoder.u64()?,
            seen: decoder.bool()?,
        },
        AGGREGATE_SUM => SpilledAggregateValue::Sum(decoder.optional_value()?),
        AGGREGATE_DECIMAL_SUM => SpilledAggregateValue::DecimalSum {
            units: decoder.string()?,
            scale: decoder.u8()?,
            float_output: decoder.bool()?,
        },
        AGGREGATE_WIDE_INTEGER_SUM => SpilledAggregateValue::WideIntegerSum {
            total: decoder.string()?,
            unsigned: decoder.bool()?,
        },
        AGGREGATE_AVERAGE => SpilledAggregateValue::Average {
            sum: decoder.f64()?,
            count: decoder.u64()?,
        },
        AGGREGATE_DECIMAL_AVERAGE => SpilledAggregateValue::DecimalAverage {
            units: decoder.string()?,
            scale: decoder.u8()?,
            count: decoder.u64()?,
        },
        AGGREGATE_MINIMUM => SpilledAggregateValue::Minimum(decoder.optional_value()?),
        AGGREGATE_MAXIMUM => SpilledAggregateValue::Maximum(decoder.optional_value()?),
        other => return Err(format!("spilled aggregate holds unknown tag {other}")),
    };
    let seen = if decoder.bool()? {
        Some(decoder.values()?)
    } else {
        None
    };
    Ok(SpilledAggregateState { value, seen })
}

/// Merges the spilled runs (plus the resident remainder written as a final
/// run) into finished output rows. Runs are keyed and sorted by the
/// serialized group key, so equal groups are adjacent across run heads and
/// partial states combine through the existing merge path.
///
/// More runs than the merge fan-in are first reduced in passes that copy
/// records without combining them: a partial state is combined exactly
/// once, here, in the order the runs were written. The descriptors this
/// holds are bounded by the fan-in, not by how often the map spilled.
pub(super) fn merge_spilled_aggregate_groups(
    mut runs: Vec<spill::ClosedRun>,
    mut groups: HashMap<Vec<Value>, AggregateGroup>,
    memory: &MemoryTracker,
) -> Result<MaterializedRows, ExecError> {
    if !groups.is_empty() {
        runs.push(write_aggregate_spill_run(&mut groups, memory)?);
    }
    let runs = spill::reduce_runs(
        runs,
        spill::MERGE_FAN_IN,
        "pintail-aggregate-merge-",
        memory.spill(),
        decode_group_key,
        &group_key_less,
    )
    .map_err(|error| ExecError::Source(format!("aggregate spill merge: {error}")))?;
    let merge = spill::RunMerge::open(runs, decode_group_key)
        .map_err(|error| ExecError::Source(format!("aggregate spill read: {error}")))?;
    if std::env::var_os("PINTAIL_AGG_DEBUG").is_some() {
        crate::trace_line(format_args!(
            "[agg] spill merge: {} runs, used {} of {}",
            merge.len(),
            memory.used(),
            memory.limit()
        ));
    }
    // The merged result is served a chunk at a time: a spilled map is one
    // the ceiling could not hold, and its finished rows are no smaller, so
    // materializing them whole would fail exactly the queries that spilled.
    Ok(MaterializedRows {
        rows: Vec::new(),
        position: 0,
        ready: None,
        spilled: Some(SpilledGroupMerge {
            merge,
            chunk_reserved: 0,
        }),
    })
}

fn group_key_less(left: &Vec<u8>, right: &Vec<u8>) -> bool {
    left < right
}

/// Spilled groups still to be merged and finished, in key order. Lives on
/// the operator state behind the resident chunk it feeds.
pub(super) struct SpilledGroupMerge {
    merge: spill::RunMerge<Vec<u8>>,
    /// Bytes reserved for the chunk currently resident in the operator's
    /// rows; released when the next chunk replaces it.
    chunk_reserved: usize,
}

impl SpilledGroupMerge {
    /// The next chunk of finished rows, replacing the previous chunk's
    /// reservation. Empty once every run is drained.
    ///
    /// A chunk stops at a quarter of the remaining budget: the batch built
    /// from it needs about as much again for its columns, and the next
    /// group's revival reserves transient state on top of that.
    pub(super) fn next_chunk(
        &mut self,
        aggregates: &[CompiledAggregate],
        memory: &MemoryTracker,
    ) -> Result<Vec<Vec<Value>>, ExecError> {
        memory.release(self.chunk_reserved);
        self.chunk_reserved = 0;
        let cap = (memory.remaining() / 4).max(1);
        let mut rows: Vec<Vec<Value>> = Vec::new();
        while self.chunk_reserved < cap && rows.len() < crate::DEFAULT_BATCH_ROWS {
            let Some(row) = next_merged_group(&mut self.merge, aggregates, memory)? else {
                break;
            };
            let bytes = size_of::<Vec<Value>>().saturating_add(estimated_row_payload_bytes(&row));
            memory.reserve(bytes)?;
            self.chunk_reserved = self.chunk_reserved.saturating_add(bytes);
            rows.push(row);
        }
        Ok(rows)
    }

    /// Releases the resident chunk once the caller has finished with it.
    pub(super) fn finish(&mut self, memory: &MemoryTracker) {
        memory.release(self.chunk_reserved);
        self.chunk_reserved = 0;
    }
}

/// One finished group from the merge: the smallest key's record, with every
/// further record for the same key folded in, in run order.
fn next_merged_group(
    merge: &mut spill::RunMerge<Vec<u8>>,
    aggregates: &[CompiledAggregate],
    memory: &MemoryTracker,
) -> Result<Option<Vec<Value>>, ExecError> {
    let Some(head) = merge
        .next(&group_key_less)
        .map_err(|error| ExecError::Source(format!("aggregate spill read: {error}")))?
    else {
        return Ok(None);
    };
    let entry = decode_group_entry(&head.payload)?;
    if entry.states.len() != aggregates.len() {
        return Err(ExecError::Source(
            "aggregate spill decode: state arity mismatch".to_owned(),
        ));
    }
    // Revival and finishing reserve transient state (distinct sets,
    // merge growth) that dies with this group; measure and release it,
    // then let the caller account the finished row alone.
    let used_before_group = memory.used();
    let mut states = entry
        .states
        .into_iter()
        .zip(aggregates)
        .map(|(state, aggregate)| revive_aggregate_state(state, aggregate, memory))
        .collect::<Result<Vec<_>, _>>()?;
    // A reduced run can hold several records for one key, one per run it
    // absorbed, so the winner's own run is included.
    for index in 0..merge.len() {
        while merge.head(index).is_some_and(|head| head.key == entry.key) {
            let duplicate = merge
                .take(index)
                .map_err(|error| ExecError::Source(format!("aggregate spill read: {error}")))?
                .expect("matching head is occupied");
            let duplicate = decode_group_entry(&duplicate.payload)?;
            if duplicate.states.len() != aggregates.len() {
                return Err(ExecError::Source(
                    "aggregate spill decode: state arity mismatch".to_owned(),
                ));
            }
            for ((state, spilled), aggregate) in
                states.iter_mut().zip(duplicate.states).zip(aggregates)
            {
                let other = revive_aggregate_state(spilled, aggregate, memory)?;
                state.merge(aggregate, other, memory)?;
            }
        }
    }
    let mut row = entry.values;
    row.reserve(states.len());
    for state in states {
        row.push(state.finish(memory)?);
    }
    memory.release(memory.used().saturating_sub(used_before_group));
    Ok(Some(row))
}

#[allow(clippy::too_many_lines)]
fn build_fused_inner_join_aggregate(
    input: &mut PullOperator,
    group_columns: &[usize],
    aggregates: &[CompiledAggregate],
    memory: &MemoryTracker,
    collation: Collation,
    group_collation: Collation,
) -> Result<Option<MaterializedRows>, ExecError> {
    // The join's profile line says whether it fused and, if it did, which
    // fold ran: a star join that misses the column fold looks the same as
    // one that took it, except for its wall clock.
    let note = super::ProfileNote::of(input);
    let input = super::unprofiled(input);
    let PullOperator::HashJoin {
        left,
        right,
        kind,
        left_key,
        right_key,
        extra_keys,
        key_mode,
        column_types,
        right_width,
        state,
        residual,
        residual_columns: _,
        residual_reads: _,
        collation: _,
        probe_prefetch: _,
        build_estimate: _,
    } = input
    else {
        return Ok(None);
    };
    // The fused spine matches on the hash key alone and never sees candidate
    // pairs, so it cannot apply a residual ON predicate. Declining here sends
    // the join to the general operator, which can - silently ignoring it
    // would return rows the ON clause excludes.
    let left_width = column_types.len().saturating_sub(*right_width);
    // The fused spine probes on the primary key alone; composite-key joins
    // stay on the general operator.
    let declined = if residual.is_some() {
        Some("a residual ON predicate")
    } else if !extra_keys.is_empty() {
        Some("a composite join key")
    } else if !matches!(kind, BoundJoinKind::Inner | BoundJoinKind::Left) {
        Some("a join kind other than inner or left")
    } else if state.is_some() || *right_width > column_types.len() {
        Some("the join had already started")
    } else if group_columns
        .iter()
        .any(|column| *column < left_width || *column >= column_types.len())
    {
        Some("a group column from the probe side")
    } else if aggregates.iter().any(|aggregate| {
        aggregate.distinct
            || matches!(
                aggregate.function,
                AggregateFunction::GroupConcat | AggregateFunction::JsonArrayAgg
            )
    }) {
        Some("a DISTINCT or concatenating aggregate")
    } else if aggregates.iter().any(|aggregate| {
        aggregate
            .expr
            .as_ref()
            .is_some_and(|expression| expression.column_index().is_none())
    }) {
        Some("an aggregate over an expression")
    } else {
        None
    };
    if let Some(reason) = declined {
        note.set(&format!("not fused into the aggregate: {reason}"));
        return Ok(None);
    }

    let right_group_columns = group_columns
        .iter()
        .map(|column| column - left_width)
        .collect::<Vec<_>>();
    // A LEFT join keeps every probe row: one that finds no build row folds
    // into a group whose build-side columns are all NULL.
    let outer = *kind == BoundJoinKind::Left;
    let build_clock = std::time::Instant::now();
    let mut join = build_hash_join_state(
        right,
        right_key,
        *key_mode,
        extra_keys,
        left.scan_transient_floor(),
        memory,
        collation,
    )?;
    let build_us = build_clock.elapsed().as_micros();
    let probe_clock = std::time::Instant::now();
    let mut pull_us = 0_u128;
    // A build side that outgrew the ceiling is no longer in `join.build`: it
    // was drained into grace partitions, and only the general operator knows
    // how to serve those. The fused spine reads the resident map directly, so
    // probing it here would match nothing and answer with silence rather than
    // an error. Hand the built state back to the operator - which resumes
    // from exactly this - and let it run.
    //
    // No query is known that reaches this: every fused candidate tried so far
    // resolves its group columns to the probe side and declines above. It is
    // guarded anyway because the failure mode is a wrong answer, not a crash,
    // and the guard costs one branch per query.
    if join.spilled() {
        note.set("not fused into the aggregate: the build side spilled");
        *state = Some(Box::new(join));
        return Ok(None);
    }
    left.offer_build_text_keys(*kind, left_key, *key_mode, &join);
    let plan = resolve_join_group_plan(&join.build, &right_group_columns, group_collation)?;
    // Dense direct-address probe (experiments/RESULTS.md e04, 2.4-4.2x; e85):
    // `build_hash_join_state` already finalized `join.build` to a dense,
    // hash-free table when its keys are a plain integer set in a small
    // range - MySQL auto-increment keys make this the common case, not the
    // exception. What is fused-aggregate-specific is resolved here, once
    // per distinct key: which group each bucket's rows fold into, so a
    // probe row that hit the dense table needs no further lookup (the
    // plan's bucket address map below stays for the non-dense fallback,
    // and for grace-spilled builds, where nothing is finalized to dense).
    let dense_group_indexes: Vec<Option<&[usize]>> = if join.build.is_dense() {
        (0..plan.bucket_count())
            .map(|position| Some(plan.ordered(position)))
            .collect()
    } else {
        Vec::new()
    };
    // A unique dense key with lane-shaped aggregates folds a column at a
    // time; anything else keeps the row fold below.
    let unique_keys = plan_lanes(aggregates, left_width)
        .ok_or("an aggregate without a column lane")
        .and_then(|lanes| {
            let keys =
                UniqueKeyGroups::resolve(&join.build, &dense_group_indexes, plan.values.len())?;
            Ok((keys, lanes))
        });
    let row_fold_reason = unique_keys.as_ref().err().copied();
    let unique_keys = unique_keys.ok();
    // Totals kept per worker for the whole probe, where the lanes allow it;
    // otherwise each morsel opens its own and the reason is in the profile.
    let lane_pool = unique_keys
        .as_ref()
        .map(|(keys, lanes)| LanePool::plan(keys, lanes, memory));
    let per_morsel_reason = lane_pool
        .as_ref()
        .and_then(|pool| pool.as_ref().err().copied());
    let lane_pool = lane_pool.and_then(Result::ok);
    // The row fold's states likewise, where no aggregate's answer depends
    // on the order its rows are folded in.
    //
    // Only over a flat integer build. A probe that builds a key per row -
    // a text key's collation weights - measured slower with kept states
    // than with a morsel's own: 4M probe rows on a 36-character key ran in
    // 1.7 to 3.8 s kept against 1.1 s per morsel at a thousand groups, the
    // difference mostly in the kernel, for a reason not yet found.
    let group_slots = plan.values.len() + usize::from(outer);
    let state_pool = if join.build.is_dense() {
        StatePool::plan(group_slots, aggregates, memory)
    } else {
        Err("a join key that is not a packed integer column")
    };
    let per_morsel_states = state_pool.as_ref().err().copied();
    let state_pool = state_pool.ok();
    // Morsels the column fold took; any other went to the row fold because
    // one of its batch columns was not in a representation a lane reads.
    let lane_morsels = std::sync::atomic::AtomicUsize::new(0);
    let all_morsels = std::sync::atomic::AtomicUsize::new(0);
    // Why each morsel the column fold could have taken went to the row fold.
    let declined_morsels =
        std::sync::Mutex::new(std::collections::BTreeMap::<&'static str, usize>::new());
    let unique_reserved = unique_keys.as_ref().map_or(0, |(keys, _)| keys.bytes());
    memory.reserve(unique_reserved)?;
    let mut groups = HashMap::<Vec<Value>, AggregateGroup>::new();
    // What one morsel allocates: the plan's whole group set, cloned up
    // front, plus a state per aggregate per group. The groups are FIXED by
    // the build side, so the bound is per morsel and per group, not per
    // probe row - the old per-row figure charged 776 bytes for every row of
    // a round and refused a ten-thread round of 64K-row batches under the
    // shipped ceiling, for a query with eight groups.
    let per_morsel_upper = plan
        .values
        .iter()
        .map(|values| estimated_row_payload_bytes(values))
        .sum::<usize>()
        .saturating_add(
            plan.values.len().saturating_add(1).saturating_mul(
                size_of::<AggregateGroup>()
                    .saturating_add(aggregates.len().saturating_mul(size_of::<AggregateState>()))
                    .saturating_add(HASH_ENTRY_OVERHEAD)
                    .saturating_add(size_of::<bool>()),
            ),
        )
        .saturating_add(256);
    // States that grow per row (distinct sets, concatenations) keep a
    // per-row share on top.
    let per_row_upper = if aggregates.iter().any(|aggregate| {
        aggregate.distinct
            || matches!(
                aggregate.function,
                AggregateFunction::GroupConcat
                    | AggregateFunction::JsonArrayAgg
                    | AggregateFunction::JsonObjectAgg
            )
    }) {
        size_of::<Value>().saturating_mul(2).saturating_add(64)
    } else {
        0
    };
    // Whether every morsel folds into totals or states a worker keeps for
    // the whole probe: no morsel then opens a copy of the groups, so a
    // round is charged for none and may hold as many morsels as it likes.
    // (A round used to reserve a copy per morsel whether or not one was
    // opened: 26 KB a group on eight threads, 1.7 GiB for 67,000 groups.)
    let every_morsel_pooled =
        state_pool.is_some() && (unique_keys.is_none() || lane_pool.is_some());
    // Otherwise a plan with many groups makes each morsel expensive to
    // open, so the morsel count bends to what a quarter of the ceiling can
    // hold.
    let morsel_limit = if every_morsel_pooled {
        default_morsel_limit()
    } else {
        (memory.limit() / 4)
            .checked_div(per_morsel_upper)
            .unwrap_or(usize::MAX)
            .clamp(1, default_morsel_limit())
    };
    // The groups are the build side's, so their count is known before a probe
    // row is read. When one morsel's copy of them outgrows a quarter of the
    // ceiling, no round fits: the fold asked for a copy per batch and failed
    // with a memory error under ceilings several times what the general
    // operator answers the query in. Nothing has been pulled from the probe
    // side yet, so the built state goes back to that operator instead.
    // Kept totals do not change this: the groups they reach still become
    // one such copy when the probe ends.
    if per_morsel_upper > memory.limit() / 4 {
        memory.release(unique_reserved);
        note.set(
            "not fused into the aggregate: a morsel's groups outgrow a quarter of the ceiling",
        );
        *state = Some(Box::new(join));
        return Ok(None);
    }
    // With totals kept per worker for the whole probe and nothing charged
    // per row, the probe side folds in place: each worker decodes a slice
    // of it and adds the rows to its own totals, and no round of batches
    // is gathered here for another core to read back. A batch the column
    // fold declines, or the ceiling has no room for, comes back and takes
    // the rounds below.
    let mut fuse = !super::switches::fused_fold_disabled()
        && every_morsel_pooled
        && per_row_upper == 0
        && lane_pool.is_some();
    let mut carried = std::collections::VecDeque::<RecordBatch>::new();
    let mut probe_done = false;
    loop {
        while fuse && carried.is_empty() && !probe_done && memory.used() <= memory.limit() / 2 {
            let Some(pool) = lane_pool.as_ref() else {
                break;
            };
            let folded = std::sync::atomic::AtomicUsize::new(0);
            let round = left.fold_round(memory, usize::MAX, &|batch, _| {
                if pool
                    .fold(&Morsel::whole(&batch), left_key, memory)?
                    .is_some()
                {
                    return Ok(Some(batch));
                }
                folded.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(None)
            })?;
            match round {
                FoldedRound::Unavailable => fuse = false,
                FoldedRound::Done => probe_done = true,
                FoldedRound::Round { returned } => {
                    let folded = folded.into_inner();
                    lane_morsels.fetch_add(folded, std::sync::atomic::Ordering::Relaxed);
                    all_morsels.fetch_add(folded, std::sync::atomic::Ordering::Relaxed);
                    crate::counters::count(|counters| {
                        counters.fused_rounds += 1;
                        counters.fused_batches += folded as u64;
                    });
                    // A probe whose batches the column fold keeps declining
                    // is the rounds' to take from here on.
                    fuse = returned.len() <= folded;
                    carried.extend(returned.into_iter().map(|(_, batch)| batch));
                }
            }
        }
        if probe_done && carried.is_empty() {
            break;
        }
        let gather_clock = std::time::Instant::now();
        let round = aggregate_round_batches();
        let mut batches = Vec::with_capacity(round);
        let mut batch_reserved = 0_usize;
        while batches.len() < round {
            let batch = match carried.pop_front() {
                Some(batch) => Some(batch),
                None if probe_done => None,
                None => left.next_batch(memory)?,
            };
            let Some(batch) = batch else {
                break;
            };
            let bytes = batch.estimated_bytes();
            memory.reserve(bytes)?;
            batch_reserved = batch_reserved.saturating_add(bytes);
            batches.push(batch);
            // The round leaves half the ceiling for the groups it builds,
            // and holds no more batches than the morsels it may open: a
            // batch is at least one morsel, each with its own copy of the
            // groups.
            if memory.used() > memory.limit() / 2 || batches.len() >= morsel_limit {
                break;
            }
        }
        if batches.is_empty() {
            break;
        }
        pull_us += gather_clock.elapsed().as_micros();
        let selected_rows = batches
            .iter()
            .map(RecordBatch::visible_row_count)
            .sum::<usize>();
        let morsels = split_into_morsels_bounded(&batches, morsel_limit);
        // A morsel that folds into a worker's kept totals or states opens
        // no copy of the groups; those sets are charged as they open.
        let local_upper = if every_morsel_pooled {
            0
        } else {
            morsels.len().saturating_mul(per_morsel_upper)
        }
        .saturating_add(selected_rows.saturating_mul(per_row_upper));
        memory.reserve(local_upper)?;
        let partials = morsels
            .par_iter()
            .map(|morsel| {
                let pooled = lane_pool
                    .as_ref()
                    .map(|pool| pool.fold(morsel, left_key, memory))
                    .transpose()?;
                let folded = if matches!(pooled, Some(None)) {
                    Ok((HashMap::new(), None))
                } else {
                    build_local_fused_join_groups(
                        morsel,
                        outer.then_some(group_columns.len()),
                        left_key,
                        *key_mode,
                        group_collation,
                        left_width,
                        aggregates,
                        &join.build,
                        &dense_group_indexes,
                        unique_keys.as_ref(),
                        &plan,
                        pooled.flatten(),
                        state_pool.as_ref(),
                        memory,
                    )
                };
                folded.map(|(groups, declined)| {
                    all_morsels.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    match declined {
                        None => {
                            lane_morsels.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                        Some(reason) => {
                            if let Ok(mut reasons) = declined_morsels.lock() {
                                *reasons.entry(reason).or_default() += 1;
                            }
                        }
                    }
                    groups
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        for partial in partials {
            merge_fused_join_partial(&mut groups, partial, aggregates, batch_reserved, memory)?;
        }
        memory.release(local_upper.saturating_add(batch_reserved));
    }

    // The workers' totals become groups once, here: added together by group
    // index, then each group a probe row reached gets its states and joins
    // the map exactly as a morsel's groups do - so labels that normalize
    // equal, and an outer join's NULL group beside a NULL label, still merge.
    let pool_reserved = lane_pool.as_ref().map_or(0, LanePool::reserved);
    let mut kept_groups = Vec::new();
    if let (Some(pool), Some((_, lanes))) = (lane_pool, unique_keys.as_ref())
        && let Some((totals, scales)) = pool.finish()?
    {
        memory.reserve(per_morsel_upper)?;
        let mut reached = Vec::new();
        for index in 0..plan.values.len() + usize::from(outer) {
            if totals.rows(index) == 0 {
                continue;
            }
            let values = plan
                .values
                .get(index)
                .cloned()
                .unwrap_or_else(|| vec![Value::Null; group_columns.len()]);
            let mut states = aggregates
                .iter()
                .map(AggregateState::new)
                .collect::<Vec<_>>();
            totals.apply(lanes, &scales, index, &mut states)?;
            reached.push(AggregateGroup { values, states });
        }
        kept_groups.push(reached);
    }
    // And the row fold's states, the same way.
    let states_reserved = state_pool.as_ref().map_or(0, StatePool::reserved);
    if let Some(pool) = state_pool
        && let Some(states) = pool.finish(memory)?
    {
        memory.reserve(per_morsel_upper)?;
        kept_groups.push(states.into_reached(|index| {
            plan.values
                .get(index)
                .cloned()
                .unwrap_or_else(|| vec![Value::Null; group_columns.len()])
        }));
    }
    let kept_reserved = kept_groups.len().saturating_mul(per_morsel_upper);
    // The plan already holds one group per value that is equal under the
    // collation, so when the kept groups are the whole answer - no morsel
    // left groups of its own, one fold reached them all - and nothing in
    // them can still fall together, they are the result as they stand.
    // Keying a hundred thousand of them by their normalized values, twice,
    // to find that none collide cost more than the probe that reached them.
    let finished_groups = if groups.is_empty()
        && kept_groups.len() == 1
        && plan_groups_stay_apart(&plan.values, group_collation, outer)
    {
        kept_groups.pop()
    } else {
        for reached in kept_groups {
            let partial = fold_touched_join_groups(reached, group_collation, aggregates, memory)?;
            merge_fused_join_partial(&mut groups, partial, aggregates, 0, memory)?;
        }
        None
    };

    if std::env::var_os("PINTAIL_PHASE_TIMING").is_some() {
        crate::trace_line(format_args!(
            "JOINPHASE build={}us probe={}us of_which_pull={}us",
            build_us,
            probe_clock.elapsed().as_micros(),
            pull_us
        ));
    }
    if note.is_active() {
        use std::fmt::Write as _;
        // How the row fold kept its states, wherever a morsel took it.
        let row_states = per_morsel_states.map_or_else(
            || ", states kept per worker".to_owned(),
            |reason| format!(", states opened per morsel: {reason}"),
        );
        let fold = row_fold_reason.map_or_else(
            || {
                let mut fold = format!(
                    "column fold on {} of {} morsels",
                    lane_morsels.into_inner(),
                    all_morsels.into_inner()
                );
                match per_morsel_reason {
                    None => fold.push_str(", totals kept per worker"),
                    Some(reason) => {
                        let _ = write!(fold, ", totals opened per morsel: {reason}");
                    }
                }
                let declined = declined_morsels.into_inner().unwrap_or_default();
                for (reason, morsels) in &declined {
                    let _ = write!(fold, "; row fold on {morsels}: {reason}");
                }
                if !declined.is_empty() {
                    fold.push_str(&row_states);
                }
                fold
            },
            |reason| format!("row fold: {reason}{row_states}"),
        );
        note.set(&format!(
            "fused into the aggregate above; its inputs ran directly; {fold}"
        ));
    }
    // Only what the join itself holds: the operators of its build side may
    // still have rows in hand, and give their own charge back.
    join.finish(memory);
    drop(join);
    memory.release(
        unique_reserved
            .saturating_add(pool_reserved)
            .saturating_add(states_reserved),
    );
    let rows = match finished_groups {
        Some(finished) => finish_aggregate_groups(finished.into_iter(), memory)?,
        None => finish_aggregate_groups(groups.into_values(), memory)?,
    };
    memory.release(kept_reserved);
    Ok(Some(rows))
}

/// Whether no two groups of a join's resolved plan can become one once
/// their values are normalized for grouping, so the plan's groups are the
/// result's.
///
/// The plan keys its groups by the same collation weights the grouping
/// normalizes to, with three exceptions it leaves to the normalizing merge:
/// `unicode_ci`, whose grouping trims trailing spaces by another rule than
/// its weights; a float or an averaged decimal, whose plan key is its exact
/// spelling; and an outer join's group of unmatched rows beside a build
/// group whose values are all NULL.
fn plan_groups_stay_apart(values: &[Vec<Value>], collation: Collation, outer: bool) -> bool {
    let may_fall_together = |group: &Vec<Value>| {
        group
            .iter()
            .any(|value| matches!(value, Value::Float64(_) | Value::DecimalAverage(_)))
            || (outer && group.iter().all(|value| matches!(value, Value::Null)))
    };
    collation != Collation::Utf8mb4UnicodeCi && !values.iter().any(may_fall_together)
}

/// Merges one partial set of a fused join's groups into `groups`, charging
/// each group that is new. `transient` is what the round's batches hold,
/// which the map's growth may not spill.
fn merge_fused_join_partial(
    groups: &mut HashMap<Vec<Value>, AggregateGroup>,
    partial: HashMap<Vec<Value>, AggregateGroup>,
    aggregates: &[CompiledAggregate],
    transient: usize,
    memory: &MemoryTracker,
) -> Result<(), ExecError> {
    for (key, partial_group) in partial {
        if groups.len() == groups.capacity() {
            let growth = groups.capacity().max(64);
            reserve_hash_map_entries(
                groups,
                growth,
                size_of::<Vec<Value>>()
                    .saturating_add(size_of::<AggregateGroup>())
                    .saturating_add(HASH_ENTRY_OVERHEAD),
                transient,
                memory,
            )?;
        }
        let group = match groups.entry(key) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let bytes = estimated_row_payload_bytes(&partial_group.values)
                    .saturating_add(estimated_row_payload_bytes(entry.key()))
                    .saturating_add(aggregates.len().saturating_mul(size_of::<AggregateState>()));
                memory.reserve(bytes)?;
                entry.insert(AggregateGroup {
                    values: partial_group.values,
                    states: aggregates.iter().map(AggregateState::new).collect(),
                })
            }
        };
        for ((state, partial_state), aggregate) in group
            .states
            .iter_mut()
            .zip(partial_group.states)
            .zip(aggregates)
        {
            state.merge(aggregate, partial_state, memory)?;
        }
    }
    Ok(())
}

/// Folds one joined row into `states`: probe-side arguments from `row` of
/// `batch`, build-side ones from `right` - NULL where an outer join found no
/// build row.
#[allow(clippy::too_many_arguments)]
fn fold_joined_row(
    states: &mut [AggregateState],
    aggregates: &[CompiledAggregate],
    batch: &RecordBatch,
    row: usize,
    right: Option<BuildRow>,
    build: &PartitionedBuild,
    left_width: usize,
    memory: &MemoryTracker,
) -> Result<(), ExecError> {
    for (aggregate, state) in aggregates.iter().zip(states) {
        let value = match aggregate.expr.as_ref() {
            None => &Value::Boolean(true),
            Some(expression) => {
                let column = expression
                    .column_index()
                    .ok_or(ExecError::InvalidPhysicalPlan(
                        "fused join aggregate expression is not a column",
                    ))?;
                if column < left_width {
                    // Probe-side columns update typed-first: the Q8 profile
                    // showed per-row decimal text parse/format dominating
                    // this loop.
                    if update_state_from_typed_column(state, aggregate, batch, column, row, memory)?
                    {
                        continue;
                    }
                    direct_group_value(batch, row, column)?
                } else if let Some(right) = right {
                    build.value(right, column - left_width).ok_or(
                        ExecError::InvalidPhysicalPlan(
                            "join aggregate column is outside the joined layout",
                        ),
                    )?
                } else {
                    &Value::Null
                }
            }
        };
        state.update(aggregate, value, memory)?;
    }
    Ok(())
}

/// A morsel's groups, and why the column fold declined it when it did.
type FusedMorselGroups = (HashMap<Vec<Value>, AggregateGroup>, Option<&'static str>);

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn build_local_fused_join_groups(
    morsel: &Morsel<'_>,
    outer_group_width: Option<usize>,
    left_key: &CompiledExpr,
    key_mode: JoinKeyMode,
    group_collation: Collation,
    left_width: usize,
    aggregates: &[CompiledAggregate],
    build: &PartitionedBuild,
    dense_group_indexes: &[Option<&[usize]>],
    unique_keys: Option<&(UniqueKeyGroups, Vec<Lane>)>,
    plan: &JoinGroupPlan,
    pool_declined: Option<&'static str>,
    state_pool: Option<&StatePool<'_>>,
    parent_memory: &MemoryTracker,
) -> Result<FusedMorselGroups, ExecError> {
    // Groups are fixed by the build side: their states are indexed by the
    // group's position in the resolved set, so the probe loop never hashes
    // or compares group values (the Q8 profile's dominant cost). An outer
    // join's unmatched rows fold into one more group, past the build-side
    // ones, whose group columns are NULL.
    let null_group = outer_group_width.map(|_| plan.values.len());
    let group_slots = plan.values.len() + usize::from(null_group.is_some());
    let memory = parent_memory.unbounded_worker();
    let batch = morsel.batch;
    // The column fold with totals of this morsel alone, where the query
    // has lanes but keeps no totals per worker.
    let mut own_states = None;
    let declined = match (pool_declined, unique_keys) {
        (Some(reason), _) => Some(reason),
        (None, Some((keys, lanes))) => {
            let scales = LaneScales::new(lanes.len());
            let mut kept = LaneTotals::new(keys, lanes.len());
            let declined = fold_morsel(morsel, left_key, keys, lanes, &scales, &mut kept, &memory)?;
            if declined.is_none() {
                let mut states = GroupStates::new(group_slots, aggregates);
                for index in 0..group_slots {
                    if kept.rows(index) > 0 {
                        kept.apply(lanes, &scales, index, states.reach(index))?;
                    }
                }
                own_states = Some(states);
            }
            declined
        }
        (None, None) => Some("no column fold planned"),
    };
    // The row fold: into a worker's kept states where the query keeps
    // them, into states of this morsel alone otherwise.
    let (mut states, pooled) = match own_states {
        Some(states) => (states, false),
        None => match state_pool {
            Some(pool) => (pool.take(parent_memory)?, true),
            None => (GroupStates::new(group_slots, aggregates), false),
        },
    };
    if states.groups() != group_slots {
        return Err(ExecError::InvalidPhysicalPlan(
            "a fused join fold has other groups than its plan",
        ));
    }
    // Probe through the flat table when the left key is a packed integer
    // column; Integer key mode guarantees those physical variants, and NULL
    // rows skip exactly as normalized_join_key's None does.
    let left_typed = build
        .is_dense()
        .then(|| left_key.column_index())
        .flatten()
        .and_then(|column| batch.column(column))
        .and_then(ColumnVector::typed)
        .filter(|(typed, _)| {
            matches!(
                typed,
                crate::batch::TypedValues::Int64(_) | crate::batch::TypedValues::UInt64(_)
            )
        });
    let rows = declined.is_some().then(|| morsel.selected_rows());
    for (offset, row) in rows.into_iter().flatten().enumerate() {
        if offset % 1024 == 0 {
            memory.check_interruption()?;
        }
        let found = if let Some((typed, validity)) = left_typed {
            if validity.is_valid(row) {
                let key = match typed {
                    crate::batch::TypedValues::Int64(values) => i128::from(values[row]),
                    crate::batch::TypedValues::UInt64(values) => i128::from(values[row]),
                    _ => unreachable!("filtered to integer projections"),
                };
                build.flat_find(key).and_then(|(flat_index, matches)| {
                    dense_group_indexes[flat_index].map(|indexes| (matches, indexes))
                })
            } else {
                None
            }
        } else {
            let key = normalized_join_key(left_key.evaluate(batch, row)?, key_mode)?;
            // A dense build's buckets are known by position, not by
            // address, however the probe key was read. A key computed per
            // row (`ON d.id = f.code % 40`) reached the address lookup,
            // which a dense build never fills, and failed the query.
            match key.as_ref().and_then(|key| build.dense_get(key)) {
                Some((flat_index, matches)) => dense_group_indexes
                    .get(flat_index)
                    .copied()
                    .flatten()
                    .map(|indexes| (matches, indexes)),
                None => match key.and_then(|key| build.get(&key)) {
                    Some(matches) => {
                        let indexes =
                            plan.bucket(matches).ok_or(ExecError::InvalidPhysicalPlan(
                                "probe matched a bucket outside the resolved group plan",
                            ))?;
                        Some((matches, indexes))
                    }
                    None => None,
                },
            }
        };
        match (found, null_group) {
            (Some((matches, indexes)), _) => {
                for (right, group_index) in matches.iter().zip(indexes) {
                    fold_joined_row(
                        states.reach(*group_index),
                        aggregates,
                        batch,
                        row,
                        Some(*right),
                        build,
                        left_width,
                        &memory,
                    )?;
                }
            }
            (None, Some(null_group)) => {
                fold_joined_row(
                    states.reach(null_group),
                    aggregates,
                    batch,
                    row,
                    None,
                    build,
                    left_width,
                    &memory,
                )?;
            }
            (None, None) => {}
        }
    }
    // A worker's kept states leave when the probe ends, not with the morsel.
    if pooled {
        if let Some(pool) = state_pool {
            pool.give_back(states);
        }
        return Ok((HashMap::new(), declined));
    }
    // Uniform by construction: the fused path is gated to keys that share
    // one collation before it is attempted.
    //
    // Only groups a probe row actually TOUCHED leave this batch: the plan
    // has one slot per build-side group so the probe loop can index
    // instead of hash, and emitting the untouched slots invented zero-count
    // groups an INNER join must not have (sakila: every language appeared
    // with COUNT 0 beside English's 1000).
    //
    // Slots whose keys NORMALIZE equal must MERGE, not last-write-win: a
    // plain collect() dropped every earlier slot's states whenever two
    // build spellings folded to one key, silently losing their rows'
    // aggregates (#258's vanished red/RED group).
    let touched_groups = states.into_reached(|index| {
        plan.values
            .get(index)
            .cloned()
            .unwrap_or_else(|| vec![Value::Null; outer_group_width.unwrap_or_default()])
    });
    let folded = fold_touched_join_groups(touched_groups, group_collation, aggregates, &memory)?;
    Ok((folded, declined))
}

/// The groups a fused join's probe rows reached, keyed by their normalized
/// values; groups whose keys normalize equal merge into one.
fn fold_touched_join_groups(
    groups: Vec<AggregateGroup>,
    group_collation: Collation,
    aggregates: &[CompiledAggregate],
    memory: &MemoryTracker,
) -> Result<HashMap<Vec<Value>, AggregateGroup>, ExecError> {
    let mut folded: HashMap<Vec<Value>, AggregateGroup> = HashMap::with_capacity(groups.len());
    for group in groups {
        let key: Vec<Value> = group
            .values
            .iter()
            .cloned()
            .map(|value| normalized_group_value(value, group_collation))
            .collect();
        match folded.entry(key) {
            Entry::Vacant(entry) => {
                entry.insert(group);
            }
            Entry::Occupied(mut entry) => {
                for ((state, partial_state), aggregate) in entry
                    .get_mut()
                    .states
                    .iter_mut()
                    .zip(group.states)
                    .zip(aggregates)
                {
                    state.merge(aggregate, partial_state, memory)?;
                }
            }
        }
    }
    Ok(folded)
}

/// Dictionary-code aggregation for low-cardinality string group keys
/// (experiments/RESULTS.md e02: array-indexed accumulation, no hash table).
/// Handles one or two Utf8 group columns via base-256 composite codes mapped
/// to dense slots. Local dedup is byte-exact, mirroring the general path —
/// collation unification still happens at the normalized-key merge. Falls
/// back (`None`) whenever the shape doesn't qualify.
#[allow(clippy::too_many_lines)]
fn build_local_dictionary_groups(
    morsel: &Morsel<'_>,
    group_columns: &[usize],
    aggregates: &[CompiledAggregate],
    parent_memory: &MemoryTracker,
    key_collations: &[Collation],
) -> Result<Option<HashMap<Vec<Value>, AggregateGroup>>, ExecError> {
    struct DictAggregate {
        function: AggregateFunction,
        column: Option<usize>,
    }
    const MAX_CODES: usize = 256;
    const MAX_SLOTS: usize = 4096;
    let memory = parent_memory;
    let batch = morsel.batch;
    if group_columns.is_empty() || group_columns.len() > 2 {
        return Ok(None);
    }
    let mut key_columns = Vec::with_capacity(group_columns.len());
    for column in group_columns {
        let Some(vector) = batch.column(*column) else {
            return Ok(None);
        };
        let Some((crate::batch::TypedValues::Utf8(keys), validity)) = vector.typed() else {
            return Ok(None);
        };
        key_columns.push((vector, keys, validity));
    }
    // Aggregate inputs: plain typed columns (numbers via the packed path) or
    // COUNT(*); anything else falls back to the general builder.
    let mut dict_aggregates = Vec::with_capacity(aggregates.len());
    for aggregate in aggregates {
        if aggregate.distinct {
            return Ok(None);
        }
        match aggregate.function {
            AggregateFunction::Count => {}
            // Float-carried sums and averages only: exact decimal AVG needs
            // the generic i128-unit state, not this lane's f64 slots.
            AggregateFunction::Sum | AggregateFunction::Average
                if aggregate_uses_float(aggregate) => {}
            _ => return Ok(None),
        }
        let column = match &aggregate.expr {
            None => None,
            Some(expression) => match expression.column_index() {
                Some(column) => Some(column),
                None => return Ok(None),
            },
        };
        if let Some(column) = column {
            let typed = batch.column(column).and_then(ColumnVector::typed);
            if aggregate.function != AggregateFunction::Count && typed.is_none() {
                return Ok(None);
            }
            if aggregate.function != AggregateFunction::Count
                && typed.is_some_and(|(values, _)| values.number_at(0).is_none())
                && batch.row_count() > 0
            {
                return Ok(None);
            }
        }
        dict_aggregates.push(DictAggregate {
            function: aggregate.function,
            column,
        });
    }

    // Pass 1: per-column dictionary codes (0 = NULL), composed base-256 and
    // mapped to dense slots through a sentinel table. The representative row
    // of a slot exhibits every key column's original value.
    let mut column_dicts: Vec<Vec<Option<usize>>> =
        key_columns.iter().map(|_| vec![None]).collect();
    let selected = morsel.selected_count();
    let mut rows_buffer = Vec::with_capacity(selected);
    let mut codes_buffer = Vec::with_capacity(selected);
    let composite_capacity = MAX_CODES.pow(u32::try_from(key_columns.len()).expect("<= 2 columns"));
    let mut slot_table = vec![u16::MAX; composite_capacity];
    let mut slot_rows: Vec<usize> = Vec::new();
    for (offset, row) in morsel.selected_rows().enumerate() {
        if offset % 1024 == 0 {
            memory.check_interruption()?;
        }
        let mut composite = 0_usize;
        for ((_, keys, validity), dict) in key_columns.iter().zip(column_dicts.iter_mut()) {
            let views = keys.views();
            let heap = keys.heap();
            let code = if validity.is_valid(row) {
                let view = &views[row];
                let found = dict[1..].iter().position(|representative| {
                    representative.is_some_and(|existing| view.same_bytes(&views[existing], heap))
                });
                if let Some(index) = found {
                    index + 1
                } else {
                    if dict.len() > MAX_CODES - 1 {
                        return Ok(None);
                    }
                    dict.push(Some(row));
                    dict.len() - 1
                }
            } else {
                if dict[0].is_none() {
                    dict[0] = Some(row);
                }
                0
            };
            composite = composite * MAX_CODES + code;
        }
        let slot = if slot_table[composite] == u16::MAX {
            if slot_rows.len() >= MAX_SLOTS {
                return Ok(None);
            }
            let slot = u16::try_from(slot_rows.len()).expect("bounded slots");
            slot_table[composite] = slot;
            slot_rows.push(row);
            slot
        } else {
            slot_table[composite]
        };
        rows_buffer.push(row);
        codes_buffer.push(slot);
    }

    // Pass 2: per aggregate, one tight loop over (row, slot).
    let code_count = slot_rows.len();
    let mut states: Vec<Vec<AggregateState>> = (0..code_count)
        .map(|_| aggregates.iter().map(AggregateState::new).collect())
        .collect();
    for (aggregate_index, dict_aggregate) in dict_aggregates.iter().enumerate() {
        match dict_aggregate.function {
            AggregateFunction::Count => {
                let mut counts = vec![0_u64; code_count];
                match dict_aggregate.column {
                    None => {
                        for (offset, &code) in codes_buffer.iter().enumerate() {
                            if offset % 1024 == 0 {
                                memory.check_interruption()?;
                            }
                            counts[usize::from(code)] += 1;
                        }
                    }
                    Some(column) => {
                        let validity = batch
                            .column(column)
                            .and_then(ColumnVector::typed)
                            .map(|(_, validity)| validity);
                        for (offset, (&row, &code)) in
                            rows_buffer.iter().zip(&codes_buffer).enumerate()
                        {
                            if offset % 1024 == 0 {
                                memory.check_interruption()?;
                            }
                            let non_null = match validity {
                                Some(validity) => validity.is_valid(row),
                                None => !matches!(
                                    batch.column(column).and_then(|c| c.value(row)),
                                    Some(Value::Null) | None
                                ),
                            };
                            if non_null {
                                counts[usize::from(code)] += 1;
                            }
                        }
                    }
                }
                for (code, count) in counts.iter().enumerate() {
                    states[code][aggregate_index].value = AggregateValue::Count(*count);
                }
            }
            AggregateFunction::Sum | AggregateFunction::Average => {
                let column = dict_aggregate.column.expect("validated column input");
                let (typed, validity) = batch
                    .column(column)
                    .and_then(ColumnVector::typed)
                    .expect("validated typed input");
                let mut sums = vec![0.0_f64; code_count];
                let mut counts = vec![0_u64; code_count];
                for (offset, (&row, &code)) in rows_buffer.iter().zip(&codes_buffer).enumerate() {
                    if offset % 1024 == 0 {
                        memory.check_interruption()?;
                    }
                    if validity.is_valid(row)
                        && let Some(number) = typed.number_at(row)
                    {
                        let slot = usize::from(code);
                        sums[slot] += number;
                        counts[slot] += 1;
                    }
                }
                for code in 0..code_count {
                    if !sums[code].is_finite() {
                        return Err(ExecError::NumericOverflow);
                    }
                    states[code][aggregate_index].value = if dict_aggregate.function
                        == AggregateFunction::Sum
                    {
                        AggregateValue::Sum((counts[code] > 0).then(|| Value::float64(sums[code])))
                    } else {
                        AggregateValue::Average {
                            sum: sums[code],
                            count: counts[code],
                        }
                    };
                }
            }
            _ => unreachable!("filtered above"),
        }
    }

    // Finalize: original values from each slot's representative row,
    // normalized map keys — the general local builder's exact contract.
    let mut groups: HashMap<Vec<Value>, AggregateGroup> = HashMap::with_capacity(code_count * 2);
    for (slot, &row) in slot_rows.iter().enumerate() {
        let mut values = Vec::with_capacity(key_columns.len());
        for (vector, _, _) in &key_columns {
            values.push(
                vector
                    .value(row)
                    .cloned()
                    .ok_or(ExecError::InvalidBatch("dictionary key row out of range"))?,
            );
        }
        let key = values
            .iter()
            .cloned()
            .zip(key_collations)
            .map(|(value, collation)| normalized_group_value(value, *collation))
            .collect();
        let group = AggregateGroup {
            values,
            states: std::mem::take(&mut states[slot]),
        };
        match groups.entry(key) {
            Entry::Vacant(entry) => {
                entry.insert(group);
            }
            Entry::Occupied(mut entry) => {
                for ((state, other), aggregate) in entry
                    .get_mut()
                    .states
                    .iter_mut()
                    .zip(group.states)
                    .zip(aggregates)
                {
                    state.merge(aggregate, other, memory)?;
                }
            }
        }
    }
    Ok(Some(groups))
}

pub(super) fn build_local_direct_groups(
    morsel: &Morsel<'_>,
    group_columns: &[usize],
    aggregates: &[CompiledAggregate],
    parent_memory: &MemoryTracker,
    key_collations: &[Collation],
) -> Result<HashMap<Vec<Value>, AggregateGroup>, ExecError> {
    let batch = morsel.batch;
    if let Some(groups) = build_local_dictionary_groups(
        morsel,
        group_columns,
        aggregates,
        parent_memory,
        key_collations,
    )? {
        return Ok(groups);
    }
    let mut groups = Vec::<AggregateGroup>::new();
    let mut raw_index = HashMap::<u64, usize>::new();
    let mut collation_index = HashMap::<u64, usize>::new();
    let memory = parent_memory;
    let batch_bytes = batch.estimated_bytes();
    for (offset, row) in morsel.selected_rows().enumerate() {
        if offset % 1024 == 0 {
            memory.check_interruption()?;
        }
        let raw_hash = direct_group_hash(batch, row, group_columns)?;
        let mut collated = None;
        let mut existing = raw_index.get(&raw_hash).copied().filter(|index| {
            direct_group_matches_exact(&groups[*index].values, batch, row, group_columns)
        });
        if existing.is_none() {
            let hash = direct_group_collation_hash(batch, row, group_columns, key_collations)?;
            existing = collated_group(
                &collation_index,
                hash,
                &groups,
                batch,
                row,
                group_columns,
                key_collations,
            );
            collated = Some(hash);
        }
        let group_index = existing.unwrap_or_else(|| {
            let values = group_columns
                .iter()
                .map(|column| {
                    direct_group_value(batch, row, *column)
                        .expect("validated direct grouping column")
                        .clone()
                })
                .collect();
            let index = groups.len();
            groups.push(AggregateGroup {
                values,
                states: aggregates.iter().map(AggregateState::new).collect(),
            });
            index
        });
        raw_index.entry(raw_hash).or_insert(group_index);
        if let Some(hash) = collated {
            collation_index.entry(hash).or_insert(group_index);
        }
        update_aggregate_states(
            batch,
            row,
            batch_bytes,
            aggregates,
            &mut groups[group_index].states,
            memory,
        )?;
    }
    // Groups whose keys NORMALIZE equal must MERGE, not last-write-win: the
    // ASCII fast path above can leave two local groups whose keys the
    // collation folds together, and a plain collect() dropped every earlier
    // group's states (#258, the same defect the fused finalize had).
    let mut folded: HashMap<Vec<Value>, AggregateGroup> = HashMap::with_capacity(groups.len());
    for group in groups {
        let key: Vec<Value> = group
            .values
            .iter()
            .cloned()
            .zip(key_collations)
            .map(|(value, collation)| normalized_group_value(value, *collation))
            .collect();
        match folded.entry(key) {
            Entry::Vacant(entry) => {
                entry.insert(group);
            }
            Entry::Occupied(mut entry) => {
                for ((state, partial_state), aggregate) in entry
                    .get_mut()
                    .states
                    .iter_mut()
                    .zip(group.states)
                    .zip(aggregates)
                {
                    state.merge(aggregate, partial_state, memory)?;
                }
            }
        }
    }
    Ok(folded)
}

fn build_local_expression_groups(
    morsel: &Morsel<'_>,
    group_by: &[CompiledExpr],
    aggregates: &[CompiledAggregate],
    parent_memory: &MemoryTracker,
    key_collations: &[Collation],
) -> Result<HashMap<Vec<Value>, AggregateGroup>, ExecError> {
    let batch = morsel.batch;
    let mut groups = HashMap::<Vec<Value>, AggregateGroup>::new();
    let memory = parent_memory;
    let batch_bytes = batch.estimated_bytes();
    for (offset, row) in morsel.selected_rows().enumerate() {
        if offset % 1024 == 0 {
            memory.check_interruption()?;
        }
        let values = group_by
            .iter()
            .map(|expression| expression.evaluate(batch, row))
            .collect::<Result<Vec<_>, _>>()?;
        let key = values
            .iter()
            .cloned()
            .zip(key_collations)
            .map(|(value, collation)| normalized_group_value(value, *collation))
            .collect::<Vec<_>>();
        let group = groups.entry(key).or_insert_with(|| AggregateGroup {
            values,
            states: aggregates.iter().map(AggregateState::new).collect(),
        });
        update_aggregate_states(
            batch,
            row,
            batch_bytes,
            aggregates,
            &mut group.states,
            memory,
        )?;
    }
    Ok(groups)
}

pub(super) fn finish_aggregate_groups(
    groups: impl ExactSizeIterator<Item = AggregateGroup>,
    memory: &MemoryTracker,
) -> Result<MaterializedRows, ExecError> {
    memory.reserve(groups.len().saturating_mul(size_of::<Vec<Value>>()))?;
    let mut rows = Vec::with_capacity(groups.len());
    for group in groups {
        let mut row = group.values;
        reserve_vec_elements(&mut row, group.states.len(), 0, memory)?;
        for state in group.states {
            row.push(state.finish(memory)?);
        }
        memory.reserve(estimated_row_payload_bytes(&row))?;
        rows.push(row);
    }
    Ok(MaterializedRows {
        rows,
        position: 0,
        spilled: None,
        ready: None,
    })
}

/// The direct path's groups keyed the way the buffered path keys its map:
/// by the normalized group values, so a spilled run from either path
/// merges with a run from the other on identical encoded keys.
fn direct_groups_map(
    groups: Vec<AggregateGroup>,
    key_collations: &[Collation],
) -> HashMap<Vec<Value>, AggregateGroup> {
    let mut map = HashMap::with_capacity(groups.len());
    for group in groups {
        let key = group
            .values
            .iter()
            .cloned()
            .zip(key_collations)
            .map(|(value, collation)| {
                normalized_group_hash_key(value, *collation).unwrap_or(Value::Null)
            })
            .collect::<Vec<_>>();
        map.insert(key, group);
    }
    map
}

/// Drains the direct path's groups into one closed, sorted run.
pub(super) fn write_direct_groups_run(
    groups: &mut Vec<AggregateGroup>,
    key_collations: &[Collation],
    memory: &MemoryTracker,
) -> Result<spill::ClosedRun, ExecError> {
    let mut map = direct_groups_map(std::mem::take(groups), key_collations);
    write_aggregate_spill_run(&mut map, memory)
}

#[allow(clippy::too_many_lines)]
#[allow(clippy::too_many_arguments)]
fn build_direct_column_aggregate(
    input: &mut PullOperator,
    resumed: Resumed,
    group_columns: &[usize],
    aggregates: &[CompiledAggregate],
    memory: &MemoryTracker,
    collation: Collation,
    key_collations: &[Collation],
) -> Result<MaterializedRows, ExecError> {
    // Single-int-column inputs with eligible lanes take the streaming
    // two-pass partitioned path (e13: 4.2-8.9x); ineligible aggregate
    // shapes fall through to the sequential scalar-index loop below.
    let Resumed {
        mut pending,
        runs: mut spill_runs,
    } = resumed;
    // Groups already closed into runs merge with this path's at the end;
    // the two-pass has no merge for them, so it is not taken then.
    if spill_runs.is_empty() && matches!(*group_columns, [_] | [_, _]) {
        let head = match pending.pop_front() {
            Some(batch) => Some(batch),
            None => input.next_batch(memory)?,
        };
        let Some(head) = head else {
            return Ok(MaterializedRows {
                rows: Vec::new(),
                position: 0,
                spilled: None,
                ready: None,
            });
        };
        let typed_text = |column: usize| {
            head.column(column).map(ColumnVector::data_type) == Some(DataType::Utf8)
                && head
                    .column(column)
                    .and_then(ColumnVector::typed)
                    .is_some_and(|(typed, _)| matches!(typed, crate::batch::TypedValues::Utf8(_)))
        };
        let keys = match *group_columns {
            [column] => {
                let group_type = head.column(column).map(ColumnVector::data_type);
                let int_typed = group_type.is_some_and(|data_type| {
                    matches!(
                        data_type.storage_type(),
                        DataType::Boolean | DataType::Int64 | DataType::UInt64 | DataType::Float64
                    )
                });
                if int_typed {
                    group_type.map(|group_type| TwoPassKeySource::Int { column, group_type })
                } else if typed_text(column) {
                    Some(TwoPassKeySource::Text { column })
                } else {
                    None
                }
            }
            // Two text keys are not folded here. A key is carried as the
            // id of its collation class, and a class shows the first
            // spelling met of it - right for one key, where the class is
            // the group. With two, a group is a pair of classes, and the
            // spellings it shows are its own first row's: `('OPEN', 'b')`
            // after `('Open', 'A')` is a new group that reads `OPEN`, not
            // the `Open` its class was first met as. The packed-key fold
            // keeps each group's first spellings and takes these.
            _ => None,
        };
        // The two-pass folds partitions apart and merges them; an aggregate
        // bound to row order keeps the sequential loop below.
        let lanes = keys
            .filter(|_| !adds_in_row_order(aggregates))
            .and_then(|_| two_pass_lanes(aggregates, &head));
        if std::env::var_os("PINTAIL_AGG_DEBUG").is_some() {
            let kinds = lanes.as_ref().map(|lanes| {
                lanes
                    .iter()
                    .map(|lane| match lane {
                        TwoPassLane::CountStar => "count*",
                        TwoPassLane::Float { .. } => "float",
                        TwoPassLane::Int { .. } => "int",
                        TwoPassLane::Exact { .. } => "exact",
                        TwoPassLane::DecimalUnits { .. } => "decimal-units",
                        TwoPassLane::Distinct { .. } => "distinct",
                        TwoPassLane::ExtremeDecimal { .. } => "extreme-decimal",
                        TwoPassLane::Present { .. } => "present",
                        TwoPassLane::Temporal { .. } => "temporal-units",
                    })
                    .collect::<Vec<_>>()
            });
            crate::trace_line(format_args!(
                "[agg] direct path: keys={} lanes={kinds:?}",
                keys.is_some()
            ));
        }
        if let (Some(keys), Some(lanes)) = (keys, lanes) {
            // Streaming scatter (phase-0 profile, 2026-08-02): retaining
            // RecordBatches cost ~118 bytes/row and forced the sequential
            // Value-hashmap fallback on real 20M-row inputs. Scattering
            // (key bits, lane bits) as batches arrive costs the exact
            // 8*(1+lanes)+1 bytes/row and never falls back.
            // Text keys intern under the KEY's collation; the plan fallback
            // only reaches the intern when the key carries no text.
            let intern_collation = key_collations.first().copied().unwrap_or(collation);
            return build_streaming_two_pass_aggregate(
                input,
                head,
                keys,
                &lanes,
                aggregates,
                memory,
                intern_collation,
            );
        }
        pending.push_front(head);
    }
    let mut groups = Vec::<AggregateGroup>::new();
    let mut scalar_index = HashMap::<Value, usize>::new();
    let mut raw_index = HashMap::<u64, usize>::new();
    let mut collation_index = HashMap::<u64, usize>::new();
    let mut index_reserved = 0_usize;
    // Bytes the map and its indexes hold. Measured per batch around the
    // work that touches them: the scan charges its own retained batches to
    // this tracker too, and handing those back on a spill would refund
    // memory the scan still owns and release it twice when it drops them.
    let mut map_reserved = 0_usize;
    // Object aggregation still has no spill encoding.
    let spillable = aggregates
        .iter()
        .all(|aggregate| !matches!(aggregate.function, AggregateFunction::JsonObjectAgg));
    let per_row_upper = group_columns
        .len()
        .saturating_mul(size_of::<Value>())
        .saturating_mul(2)
        .saturating_add(aggregates.len().saturating_mul(size_of::<AggregateState>()))
        .saturating_add(size_of::<AggregateGroup>())
        .saturating_add(HASH_ENTRY_OVERHEAD)
        .saturating_add(256);

    loop {
        let batch = if let Some(batch) = pending.pop_front() {
            batch
        } else if let Some(batch) = input.next_batch(memory)? {
            batch
        } else {
            break;
        };
        let batch_bytes = batch.estimated_bytes();
        // Whatever the scan retained for this batch is already charged.
        let mut before_map = memory.used();
        let indexed = group_columns.len() == 1
            && batch.column(group_columns[0]).is_some_and(|column| {
                matches!(
                    column.data_type().storage_type(),
                    DataType::Boolean | DataType::Int64 | DataType::UInt64 | DataType::Float64
                )
            });
        for row in batch.selection().selected_rows() {
            // The spill valve every other aggregate path has, and this one
            // did not: a high-cardinality group column with aggregates the
            // two-pass lanes cannot take ran here and failed at the ceiling
            // instead of going to disk. Checked per row rather than per
            // batch, because one scan batch can hold every row of a table
            // and grow the map from nothing to the ceiling on its own.
            // Spill at half the ceiling, or sooner when a burst of new
            // groups could not fit on top of the map, so the reservations
            // below never meet a full budget. A group split across a run
            // and the resident map merges at the end.
            let map_bytes = map_reserved.saturating_add(memory.used().saturating_sub(before_map));
            let under_pressure = map_bytes > memory.limit() / 4
                || (groups.len() >= 256
                    && memory
                        .used()
                        .saturating_add(per_row_upper.saturating_mul(64))
                        .saturating_add(batch_bytes)
                        > memory.limit().saturating_mul(3) / 4);
            if spillable && under_pressure && !groups.is_empty() {
                spill_runs.push(write_direct_groups_run(
                    &mut groups,
                    key_collations,
                    memory,
                )?);
                scalar_index = HashMap::new();
                raw_index = HashMap::new();
                collation_index = HashMap::new();
                memory.release(map_bytes);
                map_reserved = 0;
                before_map = memory.used();
                index_reserved = 0;
            }
            let raw_hash = (!indexed)
                .then(|| direct_group_hash(&batch, row, group_columns))
                .transpose()?;
            let mut collated = None;
            let existing = if indexed {
                let value = direct_group_value(&batch, row, group_columns[0])?;
                scalar_index.get(value).copied()
            } else {
                let exact = raw_index
                    .get(&raw_hash.expect("non-indexed groups have a raw hash"))
                    .copied()
                    .filter(|index| {
                        direct_group_matches_exact(
                            &groups[*index].values,
                            &batch,
                            row,
                            group_columns,
                        )
                    });
                if exact.is_some() {
                    exact
                } else {
                    let hash =
                        direct_group_collation_hash(&batch, row, group_columns, key_collations)?;
                    collated = Some(hash);
                    collated_group(
                        &collation_index,
                        hash,
                        &groups,
                        &batch,
                        row,
                        group_columns,
                        key_collations,
                    )
                }
            };
            let group_index = if let Some(index) = existing {
                index
            } else {
                let values = group_columns
                    .iter()
                    .map(|column| direct_group_value(&batch, row, *column).cloned())
                    .collect::<Result<Vec<_>, _>>()?;
                let bytes = estimated_row_payload_bytes(&values)
                    .saturating_add(aggregates.len().saturating_mul(size_of::<AggregateState>()));
                memory.ensure_transient(batch_bytes.saturating_add(bytes))?;
                reserve_vec_elements(&mut groups, 1, 64, memory)?;
                memory.reserve(bytes)?;
                let index = groups.len();
                groups.push(AggregateGroup {
                    values,
                    states: aggregates.iter().map(AggregateState::new).collect(),
                });
                if indexed {
                    index_reserved = index_reserved.saturating_add(reserve_hash_map_entries(
                        &mut scalar_index,
                        1,
                        size_of::<Value>()
                            .saturating_add(size_of::<usize>())
                            .saturating_add(HASH_ENTRY_OVERHEAD),
                        batch_bytes,
                        memory,
                    )?);
                    let key = direct_group_value(&batch, row, group_columns[0])?.clone();
                    memory.reserve(key.heap_bytes())?;
                    index_reserved = index_reserved.saturating_add(key.heap_bytes());
                    scalar_index.insert(key, index);
                }
                index
            };
            if let Some(raw_hash) = raw_hash
                && !raw_index.contains_key(&raw_hash)
            {
                index_reserved = index_reserved.saturating_add(reserve_hash_map_entries(
                    &mut raw_index,
                    1,
                    size_of::<u64>()
                        .saturating_add(size_of::<usize>())
                        .saturating_add(HASH_ENTRY_OVERHEAD),
                    batch_bytes,
                    memory,
                )?);
                raw_index.insert(raw_hash, group_index);
            }
            if let Some(hash) = collated
                && !collation_index.contains_key(&hash)
            {
                index_reserved = index_reserved.saturating_add(reserve_hash_map_entries(
                    &mut collation_index,
                    1,
                    size_of::<u64>()
                        .saturating_add(size_of::<usize>())
                        .saturating_add(HASH_ENTRY_OVERHEAD),
                    batch_bytes,
                    memory,
                )?);
                collation_index.insert(hash, group_index);
            }
            update_aggregate_states(
                &batch,
                row,
                batch_bytes,
                aggregates,
                &mut groups[group_index].states,
                memory,
            )?;
        }
        map_reserved = map_reserved.saturating_add(memory.used().saturating_sub(before_map));
    }

    drop(scalar_index);
    drop(raw_index);
    drop(collation_index);
    if !spill_runs.is_empty() {
        let resident = direct_groups_map(groups, key_collations);
        memory.release(map_reserved);
        return merge_spilled_aggregate_groups(spill_runs, resident, memory);
    }
    memory.release(index_reserved);
    memory.reserve(groups.len().saturating_mul(size_of::<Vec<Value>>()))?;
    let mut rows = Vec::with_capacity(groups.len());
    for group in groups {
        let mut row = group.values;
        reserve_vec_elements(&mut row, group.states.len(), 0, memory)?;
        for state in group.states {
            row.push(state.finish(memory)?);
        }
        memory.reserve(estimated_row_payload_bytes(&row))?;
        rows.push(row);
    }
    Ok(MaterializedRows {
        rows,
        position: 0,
        spilled: None,
        ready: None,
    })
}

pub(super) fn direct_group_value(
    batch: &RecordBatch,
    row: usize,
    column: usize,
) -> Result<&Value, ExecError> {
    batch
        .column(column)
        .and_then(|values| values.value(row))
        .ok_or(ExecError::InvalidBatch(
            "grouping column is outside the input batch",
        ))
}

pub(super) fn direct_group_matches(
    values: &[Value],
    batch: &RecordBatch,
    row: usize,
    columns: &[usize],
    key_collations: &[Collation],
) -> bool {
    values
        .iter()
        .zip(columns)
        .zip(key_collations)
        .all(|((grouped, column), collation)| {
            direct_group_value(batch, row, *column).is_ok_and(|candidate| {
                match (grouped, candidate) {
                    (Value::Utf8(left), Value::Utf8(right)) => {
                        // The ASCII fast path may only answer EQUAL: it
                        // ignores PAD SPACE, so 'red' vs 'red ' must fall
                        // through to the collation, which pads (#258). It
                        // folds case, so it is no answer at all under a
                        // collation that does not: `_bin` keeps 'a' and 'A'
                        // apart.
                        (!matches!(collation, Collation::Utf8mb4Bin | Collation::Json)
                            && left.is_ascii()
                            && right.is_ascii()
                            && left.eq_ignore_ascii_case(right))
                            || compare_utf8_mysql(left, right, *collation) == Ordering::Equal
                    }
                    _ => grouped == candidate,
                }
            })
        })
}

/// The row's grouping key hashed the way grouping compares it: every value
/// in its collation's normalized form - the form groups merge under across
/// batches - so spellings the collation calls equal hash equal.
fn direct_group_collation_hash(
    batch: &RecordBatch,
    row: usize,
    columns: &[usize],
    key_collations: &[Collation],
) -> Result<u64, ExecError> {
    let mut hasher = DefaultHasher::new();
    for (column, collation) in columns.iter().zip(key_collations) {
        normalized_group_value(direct_group_value(batch, row, *column)?.clone(), *collation)
            .hash(&mut hasher);
    }
    Ok(hasher.finish())
}

/// The group a row whose raw bytes matched none belongs to, found through
/// the collation index.
///
/// A row's raw hash misses for every new group and for every other
/// spelling of an existing one. Answering that miss with a scan of every
/// group made grouping quadratic in the group count; the index answers it
/// with one lookup. Only a hash collision between two different groups
/// still scans, which keeps the answer exact.
fn collated_group(
    collation_index: &HashMap<u64, usize>,
    hash: u64,
    groups: &[AggregateGroup],
    batch: &RecordBatch,
    row: usize,
    columns: &[usize],
    key_collations: &[Collation],
) -> Option<usize> {
    let matches = |group: &AggregateGroup| {
        direct_group_matches(&group.values, batch, row, columns, key_collations)
    };
    match collation_index.get(&hash) {
        None => None,
        Some(&index) if matches(&groups[index]) => Some(index),
        Some(_) => groups.iter().position(matches),
    }
}

pub(super) fn direct_group_matches_exact(
    values: &[Value],
    batch: &RecordBatch,
    row: usize,
    columns: &[usize],
) -> bool {
    values.iter().zip(columns).all(|(grouped, column)| {
        direct_group_value(batch, row, *column).is_ok_and(|candidate| grouped == candidate)
    })
}

pub(super) fn direct_group_hash(
    batch: &RecordBatch,
    row: usize,
    columns: &[usize],
) -> Result<u64, ExecError> {
    // The result only routes rows into LOCAL per-batch groups; cross-batch
    // merging keys on normalized values, so per-column path choice (typed vs
    // Value hashing) just needs to be consistent within one batch — and it
    // is, because a column's typed projection is a per-batch constant.
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for column in columns {
        let typed_hash = batch
            .column(*column)
            .and_then(ColumnVector::typed)
            .and_then(|(typed, validity)| typed.group_hash_at(row, validity));
        let column_hash = if let Some(column_hash) = typed_hash {
            column_hash
        } else {
            let mut hasher = DefaultHasher::new();
            direct_group_value(batch, row, *column)?.hash(&mut hasher);
            hasher.finish()
        };
        hash = crate::batch::mix64(hash ^ column_hash);
    }
    Ok(hash)
}

/// Typed-first aggregate update from a batch column: packed units and raw
/// integers route straight into the state with no Value cell and no lazy
/// text. Returns whether the row was handled (NULL rows count as handled —
/// they join no aggregate).
pub(super) fn update_state_from_typed_column(
    state: &mut AggregateState,
    aggregate: &CompiledAggregate,
    batch: &RecordBatch,
    column: usize,
    row: usize,
    memory: &MemoryTracker,
) -> Result<bool, ExecError> {
    let Some((typed, validity)) = batch.column(column).and_then(super::ColumnVector::typed) else {
        return Ok(false);
    };
    if !validity.is_valid(row) {
        // JSON_ARRAYAGG is the one aggregate that collects NULL inputs;
        // its generic update encodes them as JSON nulls.
        return Ok(aggregate.function != AggregateFunction::JsonArrayAgg);
    }
    if aggregate.distinct {
        // COUNT(DISTINCT int_col): dedup on the raw integer, no Value (e16).
        if matches!(aggregate.function, AggregateFunction::Count)
            && let Some(key) = typed.int_key_at(row)
        {
            state.update_distinct_count_int(key, memory)?;
            return Ok(true);
        }
        // COUNT(DISTINCT decimal or temporal column): dedup on the packed
        // units, which stand for the canonical text the row would format.
        if let Some(kind) = state.distinct_units()
            && typed.unit_kind() == Some(kind)
            && let Some(units) = typed.units_at(row)
        {
            let key = kind.key_of_units(units);
            if aggregate.function == AggregateFunction::Count {
                state.update_distinct_count_int(key, memory)?;
                return Ok(true);
            }
            // SUM(DISTINCT decimal column): the units are the key and, for
            // a key the set has not held, the amount. The row path spelled
            // every value as text, keyed that text by its collation weight
            // and parsed it back to add it.
            if aggregate.function == AggregateFunction::Sum
                && !aggregate_uses_float(aggregate)
                && aggregate.sum_carrier.is_none()
                && let Some(scale) = typed.decimal_scale()
                && matches!(aggregate.data_type, Some(DataType::Decimal { scale: own, .. }) if own == scale)
            {
                state.sum_distinct_units(key, units, scale, memory)?;
                return Ok(true);
            }
        }
        return Ok(false);
    }
    match aggregate.function {
        // No typed fast path yet; `false` sends the row through the generic
        // Value update, which handles them correctly.
        AggregateFunction::AnyValue
        | AggregateFunction::StdDev { .. }
        | AggregateFunction::Variance { .. }
        | AggregateFunction::BitAnd
        | AggregateFunction::BitOr
        | AggregateFunction::BitXor
        | AggregateFunction::JsonObjectAgg => return Ok(false),
        AggregateFunction::Count => {
            state.update_with_number(aggregate, &Value::Boolean(true), None, memory)?;
            return Ok(true);
        }
        AggregateFunction::Sum => {
            if let (Some(units), Some(scale)) = (typed.units_at(row), typed.decimal_scale()) {
                state.update_decimal_sum_units(units, scale, aggregate_uses_float(aggregate))?;
                return Ok(true);
            }
            if aggregate_uses_float(aggregate)
                && let Some(number) = typed.number_at(row)
            {
                state.update_with_number(aggregate, &Value::Boolean(true), Some(number), memory)?;
                return Ok(true);
            }
        }
        AggregateFunction::Average => {
            if let Some(result_scale) = decimal_average_scale(aggregate) {
                // Exact decimal AVG: take packed units when the column has
                // them; integer numbers stay exact through the f64 hint;
                // anything else falls back to the real-value update.
                if let (Some(units), Some(scale)) = (typed.units_at(row), typed.decimal_scale())
                    && scale <= result_scale
                    && let Some(rescaled) = decimal_units_from_int(units, result_scale - scale)
                {
                    state.update_decimal_average_units(rescaled, result_scale)?;
                    return Ok(true);
                }
                // Past 2^53 the hint is no longer the integer it was read
                // from: the real value carries such a row.
                if let Some(number) = typed.number_at(row)
                    && number.fract() == 0.0
                    && number.abs() < 9_007_199_254_740_992.0
                {
                    state.update_with_number(
                        aggregate,
                        &Value::Boolean(true),
                        Some(number),
                        memory,
                    )?;
                    return Ok(true);
                }
                return Ok(false);
            }
            if let Some(number) = typed.number_at(row) {
                state.update_with_number(aggregate, &Value::Boolean(true), Some(number), memory)?;
                return Ok(true);
            }
        }
        AggregateFunction::Minimum | AggregateFunction::Maximum => {
            if let Some(units) = typed.units_at(row) {
                state.update_extreme_units(aggregate, units, || typed.format_unit(row), memory)?;
                return Ok(true);
            }
        }
        AggregateFunction::GroupConcat | AggregateFunction::JsonArrayAgg => {}
    }
    Ok(false)
}

#[allow(clippy::too_many_lines)]
pub(super) fn update_aggregate_states(
    batch: &RecordBatch,
    row: usize,
    batch_bytes: usize,
    aggregates: &[CompiledAggregate],
    states: &mut [AggregateState],
    memory: &MemoryTracker,
) -> Result<(), ExecError> {
    let mut numeric_cache = [None::<(usize, f64)>; 8];
    let mut numeric_cache_len = 0_usize;
    for (aggregate, state) in aggregates.iter().zip(states) {
        let direct_scalar = aggregate
            .expr
            .as_ref()
            .is_none_or(|expression| expression.column_index().is_some())
            && !matches!(
                aggregate.function,
                AggregateFunction::GroupConcat | AggregateFunction::JsonArrayAgg
            );
        if !direct_scalar {
            let update_memory = aggregate
                .expr
                .as_ref()
                .map_or(0, |expression| {
                    expression
                        .allocation_upper_bound(batch, row)
                        .saturating_mul(13)
                })
                .saturating_add(
                    64_usize
                        .saturating_mul(size_of::<String>())
                        .saturating_add(256),
                );
            memory.ensure_transient(batch_bytes.saturating_add(update_memory))?;
        }
        // GROUP_CONCAT with an aggregate-local ORDER BY evaluates its key
        // expressions alongside the argument so finish can sort.
        if aggregate.function == AggregateFunction::GroupConcat
            && let Some(expression) = &aggregate.expr
        {
            // The value goes to the state as it was evaluated: lent, the
            // state copied it and this one was dropped, row after row.
            let value = expression.evaluate(batch, row)?;
            let keys = match aggregate.order_within.as_slice() {
                [] => ConcatKeys::None,
                [(key, _, _)] => ConcatKeys::One(key.evaluate(batch, row)?),
                keys => ConcatKeys::Many(
                    keys.iter()
                        .map(|(key, _, _)| key.evaluate(batch, row))
                        .collect::<Result<Vec<_>, _>>()?,
                ),
            };
            state.update_group_concat(value, keys, memory)?;
            continue;
        }
        match &aggregate.expr {
            None => state.update(aggregate, &Value::Boolean(true), memory)?,
            Some(expression) => {
                if let Some(column) = expression.column_index() {
                    // Typed-first: numeric aggregation over packed units
                    // never touches the column's Value cells or lazy text
                    // (2026-08-02 phase-0 profile: whole-column text
                    // forcing dominated the string-keyed paths).
                    if update_state_from_typed_column(state, aggregate, batch, column, row, memory)?
                    {
                        continue;
                    }
                    let value = direct_group_value(batch, row, column)?;
                    let is_extreme = matches!(
                        aggregate.function,
                        AggregateFunction::Minimum | AggregateFunction::Maximum
                    );
                    // Min/Max take a typed number when available to guide
                    // comparisons but never pay a text parse for it — the
                    // fallback parse is reserved for float-accumulating
                    // aggregates that need the number unconditionally.
                    if is_extreme && !matches!(value, Value::Null) {
                        let number = batch
                            .column(column)
                            .and_then(super::ColumnVector::typed)
                            .and_then(|(typed, _)| typed.number_at(row));
                        state.update_with_number(aggregate, value, number, memory)?;
                        continue;
                    }
                    let number = if aggregate_uses_float(aggregate) && !matches!(value, Value::Null)
                    {
                        if let Some((_, number)) = numeric_cache[..numeric_cache_len]
                            .iter()
                            .filter_map(Option::as_ref)
                            .find(|(cached_column, _)| *cached_column == column)
                        {
                            Some(*number)
                        } else {
                            // Packed projections resolve without per-row text
                            // parsing; mysql_f64 remains the fallback carrier
                            // path (docs/decisions.md, native decimal ADR).
                            let number = batch
                                .column(column)
                                .and_then(super::ColumnVector::typed)
                                .and_then(|(typed, _)| typed.number_at(row))
                                .map_or_else(|| mysql_f64(value), Ok)?;
                            if numeric_cache_len < numeric_cache.len() {
                                numeric_cache[numeric_cache_len] = Some((column, number));
                                numeric_cache_len += 1;
                            }
                            Some(number)
                        }
                    } else {
                        None
                    };
                    state.update_with_number(aggregate, value, number, memory)?;
                } else {
                    let value = expression.evaluate(batch, row)?;
                    state.update(aggregate, &value, memory)?;
                }
            }
        }
    }
    Ok(())
}

/// Whether `aggregate` adds 64-bit integers, and unsigned ones: the carrier
/// an integer SUM accumulates in.
fn integer_sum_carrier(aggregate: &CompiledAggregate) -> Option<bool> {
    match aggregate.sum_carrier {
        Some(DataType::Int64) => Some(false),
        Some(DataType::UInt64) => Some(true),
        _ => None,
    }
}

/// The integer type a SUM of `input` typed as `output` accumulates in: the
/// output's own when it is an integer, and the input's when the output is
/// the scale-0 DECIMAL an integer argument sums into.
pub(super) fn sum_carrier(
    function: AggregateFunction,
    input: Option<DataType>,
    output: Option<DataType>,
) -> Option<DataType> {
    if function != AggregateFunction::Sum {
        return None;
    }
    match output? {
        DataType::Int64 => Some(DataType::Int64),
        DataType::UInt64 => Some(DataType::UInt64),
        DataType::Decimal { scale: 0, .. } => match input?.storage_type() {
            DataType::Int64 | DataType::Boolean => Some(DataType::Int64),
            DataType::UInt64 => Some(DataType::UInt64),
            _ => None,
        },
        _ => None,
    }
}

/// Whether a SUM's integer total is answered as a DECIMAL.
pub(super) fn decimal_integer_total(aggregate: &CompiledAggregate) -> bool {
    aggregate.sum_carrier.is_some() && matches!(aggregate.data_type, Some(DataType::Decimal { .. }))
}

/// A finished COUNT as the signed integer `MySQL` answers.
fn count_value(count: u64) -> Result<Value, ExecError> {
    i64::try_from(count)
        .map(Value::Int64)
        .map_err(|_| ExecError::NumericOverflow)
}

/// `total` as a value of its 64-bit carrier, when it fits one.
fn integer_sum_value(total: i128, unsigned: bool) -> Option<Value> {
    if unsigned {
        u64::try_from(total).ok().map(Value::UInt64)
    } else {
        i64::try_from(total).ok().map(Value::Int64)
    }
}

pub(super) fn aggregate_uses_float(aggregate: &CompiledAggregate) -> bool {
    (aggregate.function == AggregateFunction::Average && decimal_average_scale(aggregate).is_none())
        || (aggregate.function == AggregateFunction::Sum
            && aggregate.data_type == Some(DataType::Float64))
}

/// The result scale of an exact decimal AVG, when the binder typed this
/// aggregate as one. `None` keeps the f64 average path.
pub(super) fn decimal_average_scale(aggregate: &CompiledAggregate) -> Option<u8> {
    if aggregate.function != AggregateFunction::Average {
        return None;
    }
    match aggregate.data_type {
        Some(DataType::Decimal { scale, .. }) => Some(scale),
        _ => None,
    }
}

/// Exact scaled units from a typed-lane f64 (integers below 2^53 convert
/// losslessly); `None` refuses anything that cannot be exact.
pub(super) fn exact_decimal_units_from_f64(number: f64, scale: u8) -> Option<i128> {
    if number.fract() != 0.0 || number.abs() >= 9_007_199_254_740_992.0 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation)]
    decimal_units_from_int(number as i128, scale)
}

pub(super) fn decimal_units_from_int(value: i128, scale: u8) -> Option<i128> {
    value.checked_mul(10_i128.checked_pow(u32::from(scale))?)
}

pub(super) fn add_aggregate_value(
    current: Option<Value>,
    value: &Value,
    data_type: Option<DataType>,
) -> Result<Value, ExecError> {
    match data_type {
        Some(DataType::UInt64) => {
            let left = current.map_or(Ok(0), |value| mysql_u64(&value))?;
            left.checked_add(mysql_u64(value)?)
                .map(Value::UInt64)
                .ok_or(ExecError::NumericOverflow)
        }
        Some(DataType::Int64) => {
            let left = current.map_or(Ok(0), |value| mysql_i64(&value))?;
            left.checked_add(mysql_i64(value)?)
                .map(Value::Int64)
                .ok_or(ExecError::NumericOverflow)
        }
        Some(DataType::Float64) => {
            let result = current.map_or(Ok(0.0), |value| mysql_f64(&value))? + mysql_f64(value)?;
            if result.is_finite() {
                Ok(Value::float64(result))
            } else {
                Err(ExecError::NumericOverflow)
            }
        }
        _ => Err(ExecError::InvalidExpressionType),
    }
}

pub(super) fn compare_aggregate_values(
    left: &Value,
    right: &Value,
    data_type: Option<DataType>,
    collation: Collation,
) -> Result<Ordering, ExecError> {
    if matches!(data_type, Some(DataType::Decimal { .. })) {
        let (Some(left), Some(right)) = (left.text(), right.text()) else {
            return Err(ExecError::InvalidExpressionType);
        };
        return compare_decimal_text(left, right);
    }
    // JSON orders by the JSON ladder: numbers numerically, then by type.
    if matches!(data_type, Some(DataType::Json))
        && let (Some(left), Some(right)) = (left.text(), right.text())
    {
        let key = |text: &str| {
            crate::json_order::json_sort_key(text).unwrap_or_else(|| text.as_bytes().to_vec())
        };
        return Ok(key(left).cmp(&key(right)));
    }
    // TIME is a signed duration: '100:00:00' is past '11:11:11' and
    // '-11:11:11' before '-1:00:00', which text order has backwards.
    if matches!(data_type, Some(DataType::Time64 { .. }))
        && let (Some(left), Some(right)) = (
            left.text().and_then(pintail_types::parse_time_micros),
            right.text().and_then(pintail_types::parse_time_micros),
        )
    {
        return Ok(left.cmp(&right));
    }
    compare_mysql(left, right, collation)
}

pub(crate) fn compare_decimal_text(left: &str, right: &str) -> Result<Ordering, ExecError> {
    let (left_negative, left_integer, left_fraction) = decimal_parts(left)?;
    let (right_negative, right_integer, right_fraction) = decimal_parts(right)?;
    if left_negative != right_negative {
        return Ok(if left_negative {
            Ordering::Less
        } else {
            Ordering::Greater
        });
    }
    let magnitude = left_integer
        .len()
        .cmp(&right_integer.len())
        .then_with(|| left_integer.cmp(right_integer))
        .then_with(|| {
            let digits = left_fraction.len().max(right_fraction.len());
            (0..digits)
                .map(|index| {
                    left_fraction
                        .as_bytes()
                        .get(index)
                        .copied()
                        .unwrap_or(b'0')
                        .cmp(
                            &right_fraction
                                .as_bytes()
                                .get(index)
                                .copied()
                                .unwrap_or(b'0'),
                        )
                })
                .find(|ordering| *ordering != Ordering::Equal)
                .unwrap_or(Ordering::Equal)
        });
    Ok(if left_negative {
        magnitude.reverse()
    } else {
        magnitude
    })
}

fn decimal_parts(value: &str) -> Result<(bool, &str, &str), ExecError> {
    let (negative, unsigned) = value
        .strip_prefix('-')
        .map_or((false, value), |unsigned| (true, unsigned));
    let unsigned = unsigned.strip_prefix('+').unwrap_or(unsigned);
    let (integer, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    if integer.is_empty()
        || !integer.bytes().all(|digit| digit.is_ascii_digit())
        || !fraction.bytes().all(|digit| digit.is_ascii_digit())
    {
        return Err(ExecError::InvalidExpressionType);
    }
    let integer = integer.trim_start_matches('0');
    let integer = if integer.is_empty() { "0" } else { integer };
    let zero = integer == "0" && fraction.bytes().all(|digit| digit == b'0');
    Ok((negative && !zero, integer, fraction))
}

pub(super) fn aggregate_string(value: &Value) -> Result<String, ExecError> {
    match value {
        Value::Null => Err(ExecError::InvalidExpressionType),
        Value::Boolean(value) => Ok(if *value { "1" } else { "0" }.to_owned()),
        Value::Int64(value) => Ok(value.to_string()),
        Value::UInt64(value) => Ok(value.to_string()),
        Value::Float64(value) => Ok(value.mysql_text()),
        Value::Utf8(value) | Value::Enum { label: value, .. } => Ok(value.clone()),
        Value::DecimalAverage(average) => {
            let value = &average.label;
            Ok(value.clone())
        }
        Value::Binary(value) => {
            String::from_utf8(value.clone()).map_err(|_| ExecError::InvalidUtf8Number)
        }
    }
}

#[cfg(test)]
mod fold_cache_tests {
    use std::collections::HashMap;

    use super::make_room_for_one;

    /// A cycle one entry longer than the bound still hits.
    ///
    /// The spans of a fold are visited in order, so a table whose clean
    /// spans just outgrow the cache asks for them in a repeating cycle.
    /// Clearing the map on overflow answered that with nothing: every pass
    /// after the first re-folded every span. Evicting one entry costs at
    /// most one span per pass.
    #[test]
    fn a_cycle_just_past_the_bound_still_reuses_most_of_the_cache() {
        const MAX: usize = 64;
        let keys: Vec<usize> = (0..=MAX).collect();
        let mut cache: HashMap<usize, usize> = HashMap::new();
        let mut hits = [0_usize; 3];
        for (pass, hit) in hits.iter_mut().enumerate() {
            for key in &keys {
                if cache.contains_key(key) {
                    *hit += 1;
                } else {
                    make_room_for_one(&mut cache, MAX);
                    cache.insert(*key, pass);
                }
            }
            assert!(cache.len() <= MAX, "the bound holds: {}", cache.len());
        }
        assert_eq!(hits[0], 0, "nothing is cached on the first pass");
        // Wholesale clearing gave zero here, on every pass, for ever.
        assert!(
            hits[1] > MAX / 2 && hits[2] > MAX / 2,
            "later passes reuse most of the cycle: {hits:?}"
        );
    }
}

#[cfg(test)]
mod distinct_bitmap_tests {
    use super::{
        DISTINCT_BITMAP_MAX_SPAN, DISTINCT_BITMAP_MIN_COUNT, DistinctSeen, IntsSeen, KeyDomain,
        MemoryTracker, int_key_value,
    };
    use crate::collation::Collation;
    use pintail_types::Value;
    use std::collections::HashSet;

    const PLAIN: KeyDomain = KeyDomain {
        collation: Collation::Utf8mb40900AiCi,
        units: None,
        replays: false,
    };

    fn ints() -> DistinctSeen {
        DistinctSeen::Ints(Box::new(IntsSeen {
            set: HashSet::default(),
            min: i128::MAX,
            max: i128::MIN,
        }))
    }

    /// Batches of keys inserted together, reordered once the set is large,
    /// count exactly the keys new to the set: under a plain domain, and
    /// under one whose keys are a DATETIME's units.
    #[test]
    fn batched_inserts_count_each_new_key_once() {
        let memory = MemoryTracker::new(usize::MAX);
        for domain in [
            PLAIN,
            KeyDomain {
                collation: Collation::Utf8mb40900AiCi,
                units: Some(super::UnitKind::DateTime { fsp: 0 }),
                replays: false,
            },
        ] {
            let mut seen = ints();
            let mut model = HashSet::new();
            let mut random = 11_u64;
            let mut scratch = Vec::new();
            for _ in 0..10 {
                let mut keys: Vec<i128> = (0..40_000)
                    .map(|_| {
                        random = crate::batch::mix64(random);
                        // Spread too thin for a bitmap, over few enough
                        // values that batches repeat keys.
                        i128::from(random % 300_000) * 2_003
                    })
                    .collect();
                let expected = keys.iter().filter(|key| model.insert(**key)).count() as u64;
                let added = seen
                    .insert_ints(&mut keys, &mut scratch, &memory, domain)
                    .expect("insert");
                assert_eq!(added, expected);
            }
            assert!(matches!(seen, DistinctSeen::Ints(_)), "stays hashed");
            let drained: HashSet<i128> = seen
                .drain_values(PLAIN)
                .iter()
                .map(|value| super::int_distinct_key(value).expect("integer keys"))
                .collect();
            assert_eq!(drained, model);
        }
    }

    /// A set wider than the fixed cap moves to a bitmap once it is dense
    /// enough for the bitmap to be the smaller of the two, and goes on
    /// counting exactly.
    #[test]
    fn a_wide_set_moves_to_a_bitmap_once_it_is_dense() {
        let memory = MemoryTracker::new(usize::MAX);
        let mut seen = ints();
        let mut model = HashSet::new();
        let mut random = 3_u64;
        let span = u64::try_from(DISTINCT_BITMAP_MAX_SPAN).expect("small") * 10;
        for step in 0..300_000 {
            random = crate::batch::mix64(random);
            let key = i128::from(random % span) - 5_000_000;
            assert_eq!(
                seen.insert_int(key, &memory, PLAIN).expect("insert"),
                model.insert(key),
                "insert {step}"
            );
            if step == 20_000 {
                assert!(matches!(seen, DistinctSeen::Ints(_)), "still too sparse");
            }
        }
        assert!(matches!(seen, DistinctSeen::Bitmap(_)), "dense by now");
        let drained: HashSet<i128> = seen
            .drain_values(PLAIN)
            .iter()
            .map(|value| super::int_distinct_key(value).expect("integer keys"))
            .collect();
        assert_eq!(drained, model);
    }

    /// The general (hashed) path's answer for a batch of keys, including
    /// duplicates - what the bitmap path must reproduce exactly.
    fn expected_count(keys: &[i128]) -> usize {
        keys.iter().collect::<HashSet<_>>().len()
    }

    #[test]
    fn a_narrow_span_promotes_to_a_bitmap_and_agrees_with_the_hashed_count() {
        let memory = MemoryTracker::new(usize::MAX);
        let mut seen = ints();
        // Past DISTINCT_BITMAP_MIN_COUNT keys, all within a few hundred of
        // each other, plus duplicates of the first few - the bitmap must
        // count each distinct key once regardless of how many times it is
        // seen again.
        let mut keys: Vec<i128> = (0..(DISTINCT_BITMAP_MIN_COUNT as i128 + 50)).collect();
        keys.extend([0, 1, 2, 2, 2]); // duplicates
        let mut inserted_new = 0;
        for &key in &keys {
            if seen.insert_int(key, &memory, PLAIN).expect("insert") {
                inserted_new += 1;
            }
        }
        assert!(
            matches!(seen, DistinctSeen::Bitmap(_)),
            "a span this narrow, with more than DISTINCT_BITMAP_MIN_COUNT keys, must promote"
        );
        assert_eq!(inserted_new, expected_count(&keys));
        // drain_values must recover exactly the distinct set, not the
        // insertion count or anything bitmap-shaped.
        let mut drained: Vec<i128> = seen
            .drain_values(PLAIN)
            .into_iter()
            .map(|value| match value {
                Value::Int64(value) => i128::from(value),
                Value::UInt64(value) => i128::from(value),
                other => panic!("unexpected value {other:?}"),
            })
            .collect();
        drained.sort_unstable();
        let mut expected: Vec<i128> = keys
            .iter()
            .copied()
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        expected.sort_unstable();
        assert_eq!(drained, expected);
    }

    #[test]
    fn a_span_past_the_cap_never_promotes() {
        let memory = MemoryTracker::new(usize::MAX);
        let mut seen = ints();
        for key in 0..(DISTINCT_BITMAP_MIN_COUNT as i128) {
            seen.insert_int(key, &memory, PLAIN).expect("insert");
        }
        // One key far enough away that min..=max exceeds the cap.
        seen.insert_int(DISTINCT_BITMAP_MAX_SPAN + 100, &memory, PLAIN)
            .expect("insert");
        assert!(
            matches!(seen, DistinctSeen::Ints(_)),
            "a span past DISTINCT_BITMAP_MAX_SPAN must stay hashed rather than allocate a huge table"
        );
    }

    #[test]
    fn a_bitmap_that_outgrows_its_window_demotes_and_keeps_every_member_exact() {
        let memory = MemoryTracker::new(usize::MAX);
        let mut seen = ints();
        let mut keys: Vec<i128> = (0..(DISTINCT_BITMAP_MIN_COUNT as i128 + 10)).collect();
        for &key in &keys {
            seen.insert_int(key, &memory, PLAIN).expect("insert");
        }
        assert!(matches!(seen, DistinctSeen::Bitmap(_)), "promotes first");
        // Far outside the bitmap's window, and wide enough on its own to
        // rule out ever re-promoting.
        let far = DISTINCT_BITMAP_MAX_SPAN * 2;
        keys.push(far);
        let inserted = seen
            .insert_int(far, &memory, PLAIN)
            .expect("insert past the window");
        assert!(inserted, "a genuinely new key must still count as new");
        assert!(
            matches!(seen, DistinctSeen::Ints(_)),
            "outgrowing the bitmap's window demotes back to the general set"
        );
        let mut drained: Vec<i128> = seen
            .drain_values(PLAIN)
            .into_iter()
            .map(|value| match value {
                Value::Int64(value) => i128::from(value),
                Value::UInt64(value) => i128::from(value),
                other => panic!("unexpected value {other:?}"),
            })
            .collect();
        drained.sort_unstable();
        let mut expected = keys;
        expected.sort_unstable();
        expected.dedup();
        assert_eq!(drained, expected);
    }

    #[test]
    fn a_repeated_key_is_not_counted_twice_once_dense() {
        let memory = MemoryTracker::new(usize::MAX);
        let mut seen = ints();
        for key in 0..(DISTINCT_BITMAP_MIN_COUNT as i128) {
            seen.insert_int(key, &memory, PLAIN).expect("insert");
        }
        assert!(matches!(seen, DistinctSeen::Bitmap(_)));
        assert!(
            !seen.insert_int(0, &memory, PLAIN).expect("re-insert"),
            "a key already in the bitmap must report itself as not new"
        );
    }

    fn seen_of(keys: impl IntoIterator<Item = i128>) -> DistinctSeen {
        let memory = MemoryTracker::new(usize::MAX);
        let mut seen = ints();
        for key in keys {
            seen.insert_int(key, &memory, PLAIN).expect("insert");
        }
        seen
    }

    #[test]
    fn a_union_counts_exactly_the_members_new_to_it() {
        let memory = MemoryTracker::new(usize::MAX);
        // Overlapping bitmaps whose windows start at unrelated keys, a
        // bitmap that must widen on both sides to take the other, and a
        // hashed set on either side.
        let cases: Vec<(Vec<i128>, Vec<i128>)> = vec![
            (
                (1_000..3_000).collect(),
                (2_500..9_000).step_by(3).collect(),
            ),
            ((5_000..5_200).collect(), (17..40_017).step_by(7).collect()),
            ((0..100).collect(), vec![5, 7, 1 << 40, -3]),
            (vec![-9, 1 << 41], (0..500).collect()),
        ];
        for (left, right) in cases {
            let mut mine = seen_of(left.iter().copied());
            let theirs = seen_of(right.iter().copied());
            let before = left.iter().collect::<HashSet<_>>();
            let expected = right
                .iter()
                .collect::<HashSet<_>>()
                .difference(&before)
                .count();
            let added = mine
                .union_ints(theirs, &memory, PLAIN)
                .expect("union")
                .unwrap_or_else(|_| panic!("integer sets union in place"));
            assert_eq!(added, expected as u64);
            let mut drained: Vec<Value> = mine.drain_values(PLAIN);
            drained.sort_by_key(|value| match value {
                Value::Int64(value) => i128::from(*value),
                Value::UInt64(value) => i128::from(*value),
                other => panic!("unexpected value {other:?}"),
            });
            let mut union = left
                .iter()
                .chain(&right)
                .copied()
                .collect::<HashSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            union.sort_unstable();
            assert_eq!(
                drained,
                union.into_iter().map(int_key_value).collect::<Vec<_>>()
            );
        }
    }
}

#[cfg(test)]
mod binary_fold_tests {
    use super::*;

    fn aggregate(function: AggregateFunction) -> CompiledAggregate {
        CompiledAggregate {
            function,
            expr: None,
            input_type: Some(DataType::Binary),
            binary_width: Some(6),
            distinct: false,
            data_type: Some(DataType::Binary),
            sum_carrier: None,
            separator: ",".to_owned(),
            order_within: Vec::new(),
            collation: Collation::default(),
        }
    }

    fn round_trip(
        state: AggregateState,
        aggregate: &CompiledAggregate,
        memory: &MemoryTracker,
    ) -> AggregateState {
        let state = spill_aggregate_state(state).unwrap();
        let mut encoder = spill::Encoder::new();
        encode_aggregate_state(&mut encoder, &state);
        let bytes = encoder.finish();
        let state = decode_aggregate_state(&mut spill::Decoder::new(&bytes)).unwrap();
        revive_aggregate_state(state, aggregate, memory).unwrap()
    }

    fn concat(distinct: bool) -> CompiledAggregate {
        CompiledAggregate {
            input_type: Some(DataType::Utf8),
            binary_width: None,
            distinct,
            data_type: Some(DataType::Utf8),
            separator: "|".to_owned(),
            ..aggregate(AggregateFunction::GroupConcat)
        }
    }

    /// A group of one short row reserves a few items' room, not sixty-four
    /// rows' and its text twice; values a collation holds equal are one
    /// DISTINCT value across a spill, numbers join as their text, and the
    /// order keys travel with each row.
    #[test]
    fn group_concat_holds_a_small_group_in_little_and_survives_a_spill() {
        let memory = MemoryTracker::new(usize::MAX);
        let plain = concat(false);
        let mut state = AggregateState::new(&plain);
        state
            .update_group_concat(Value::Utf8("amber".to_owned()), ConcatKeys::None, &memory)
            .unwrap();
        assert!(
            memory.used() <= 4 * size_of::<ConcatItem>() + 16,
            "one row reserved {} bytes",
            memory.used()
        );
        let distinct = concat(true);
        let mut left = AggregateState::new(&distinct);
        for (text, key) in [("amber", 3), ("Birch", 1)] {
            left.update_group_concat(
                Value::Utf8(text.to_owned()),
                ConcatKeys::One(Value::Int64(key)),
                &memory,
            )
            .unwrap();
        }
        let mut right = AggregateState::new(&distinct);
        for (value, key) in [
            (Value::Utf8("AMBER".to_owned()), 0),
            (Value::Int64(7), 2),
            (Value::Null, 9),
        ] {
            right
                .update_group_concat(value, ConcatKeys::One(Value::Int64(key)), &memory)
                .unwrap();
        }
        let mut left = round_trip(left, &distinct, &memory);
        left.merge(&distinct, round_trip(right, &distinct, &memory), &memory)
            .unwrap();
        let AggregateValue::GroupConcat { items, .. } = &left.value else {
            panic!("a concatenation state");
        };
        let mut rows = items
            .iter()
            .map(|item| (item.keys.get(0).clone(), item.text().to_owned()))
            .collect::<Vec<_>>();
        rows.sort();
        assert_eq!(
            rows,
            [
                (Value::Int64(1), "Birch".to_owned()),
                (Value::Int64(2), "7".to_owned()),
                (Value::Int64(3), "amber".to_owned()),
            ]
        );
    }

    /// `SUM(DISTINCT)` of a DECIMAL column keys by packed units; a merge or
    /// a spill reads each key back as the decimal it stands for, never as
    /// the integer the key is.
    #[test]
    fn distinct_decimal_sum_reads_unit_keys_back_as_decimals() {
        let memory = MemoryTracker::new(usize::MAX);
        let decimal = DataType::Decimal {
            precision: 12,
            scale: 2,
        };
        let sum = CompiledAggregate {
            expr: Some(CompiledExpr::Column(0)),
            input_type: Some(decimal),
            binary_width: None,
            distinct: true,
            data_type: Some(decimal),
            ..aggregate(AggregateFunction::Sum)
        };
        let fill = |units: &[i128]| {
            let mut state = AggregateState::new(&sum);
            assert_eq!(state.distinct_units(), Some(UnitKind::Decimal { scale: 2 }));
            for unit in units {
                if state.insert_distinct_unit_key(*unit, &memory).unwrap() {
                    state.update_decimal_sum_units(*unit, 2, false).unwrap();
                }
            }
            state
        };
        // More keys than a state holds in place, a negative one, and some
        // met on both sides.
        let mut left = fill(&[150, 150, -25, 1_000, 7, 8, 9]);
        let right = fill(&[150, 300, 9]);
        // Units no 64-bit integer holds cross a spill and a merge too.
        let wide = 10_i128.pow(30);
        let mut far = round_trip(fill(&[wide, -wide, 3 * wide]), &sum, &memory);
        far.merge(&sum, round_trip(fill(&[wide, 5]), &sum, &memory), &memory)
            .unwrap();
        assert_eq!(
            far.finish(&memory).unwrap(),
            Value::Utf8("30000000000000000000000000000.05".to_owned())
        );
        // A row that arrives as text is the same key.
        left.update(&sum, &Value::Utf8("10.00".to_owned()), &memory)
            .unwrap();
        left.update(&sum, &Value::Utf8("0.05".to_owned()), &memory)
            .unwrap();
        let mut left = round_trip(left, &sum, &memory);
        left.merge(&sum, round_trip(right, &sum, &memory), &memory)
            .unwrap();
        // 1.50 - 0.25 + 10.00 + 0.07 + 0.08 + 0.09 + 0.05 + 3.00
        assert_eq!(
            left.finish(&memory).unwrap(),
            Value::Utf8("14.54".to_owned())
        );
    }

    #[test]
    fn binary_bit_state_survives_spill_and_empty_partition_merges() {
        for (function, expected) in [
            (AggregateFunction::BitAnd, vec![0xc0, 0x00, 0x0c]),
            (AggregateFunction::BitOr, vec![0xfc, 0xff, 0xcf]),
            (AggregateFunction::BitXor, vec![0x3c, 0xff, 0xc3]),
        ] {
            let aggregate = aggregate(function);
            assert!(!mergeable_across_disjoint_rows(&aggregate));
            let memory = MemoryTracker::new(1024 * 1024);
            let mut left = round_trip(AggregateState::new(&aggregate), &aggregate, &memory);
            let mut right = AggregateState::new(&aggregate);
            right
                .update(&aggregate, &Value::Binary(vec![0xf0, 0x0f, 0xcc]), &memory)
                .unwrap();
            left.merge(&aggregate, round_trip(right, &aggregate, &memory), &memory)
                .unwrap();
            left.update(&aggregate, &Value::Binary(vec![0xcc, 0xf0, 0x0f]), &memory)
                .unwrap();
            let mut left = round_trip(left, &aggregate, &memory);
            left.merge(&aggregate, AggregateState::new(&aggregate), &memory)
                .unwrap();
            assert_eq!(left.finish(&memory).unwrap(), Value::Binary(expected));
            let empty = round_trip(AggregateState::new(&aggregate), &aggregate, &memory);
            assert_eq!(
                empty.finish(&memory).unwrap(),
                Value::Binary(vec![
                    if function == AggregateFunction::BitAnd {
                        0xff
                    } else {
                        0
                    };
                    6
                ])
            );
        }
    }
}

#[cfg(test)]
mod extreme_cache_tests {
    use super::*;

    fn aggregate(function: AggregateFunction) -> CompiledAggregate {
        CompiledAggregate {
            function,
            expr: None,
            input_type: Some(DataType::DateTime64 { fsp: 0 }),
            binary_width: None,
            distinct: false,
            data_type: Some(DataType::DateTime64 { fsp: 0 }),
            sum_carrier: None,
            separator: ",".to_owned(),
            order_within: Vec::new(),
            collation: Collation::default(),
        }
    }

    fn text(value: &str) -> Value {
        Value::Utf8(value.to_owned())
    }

    /// A packed batch, then a batch of text rows (a memtable row, a row
    /// under an older schema), then a packed batch again: the extreme the
    /// text row set must be what the last batch compares against, not the
    /// units the first batch left behind.
    #[test]
    fn a_text_row_between_packed_batches_keeps_its_extreme() {
        let memory = MemoryTracker::new(1024 * 1024);
        for (function, first, text_row, last, expected) in [
            (
                AggregateFunction::Minimum,
                300,
                "2024-01-01 00:01:40",
                200,
                "2024-01-01 00:01:40",
            ),
            (
                AggregateFunction::Maximum,
                100,
                "2024-01-01 00:05:00",
                200,
                "2024-01-01 00:05:00",
            ),
        ] {
            let aggregate = aggregate(function);
            let at = |seconds: i128| {
                let base = 1_704_067_200_i128;
                let micros = (base + seconds) * 1_000_000;
                move || {
                    chrono::DateTime::from_timestamp_micros(i64::try_from(micros).ok()?)
                        .map(|moment| moment.naive_utc().format("%Y-%m-%d %H:%M:%S").to_string())
                }
            };
            let units = |seconds: i128| (1_704_067_200_i128 + seconds) * 1_000_000;
            let mut state = AggregateState::new(&aggregate);
            state
                .update_extreme_units(&aggregate, units(first), at(first), &memory)
                .unwrap();
            state.update(&aggregate, &text(text_row), &memory).unwrap();
            state
                .update_extreme_units(&aggregate, units(last), at(last), &memory)
                .unwrap();
            assert_eq!(
                state.finish(&memory).unwrap(),
                text(expected),
                "{function:?}"
            );

            // The same through a merge of a partial that held the text row.
            let mut merged = AggregateState::new(&aggregate);
            merged
                .update_extreme_units(&aggregate, units(first), at(first), &memory)
                .unwrap();
            let mut partial = AggregateState::new(&aggregate);
            partial
                .update(&aggregate, &text(text_row), &memory)
                .unwrap();
            merged.merge(&aggregate, partial, &memory).unwrap();
            merged
                .update_extreme_units(&aggregate, units(last), at(last), &memory)
                .unwrap();
            assert_eq!(
                merged.finish(&memory).unwrap(),
                text(expected),
                "{function:?} merged"
            );
        }
    }
}

#[cfg(test)]
mod wide_total_tests {
    use super::ExactUnits;

    const LARGEST: &str = "99999999999999999999999999999999999.999999999999999999999999999999";

    #[test]
    fn a_decimal_total_is_not_held_to_65_digits() {
        let value = ExactUnits::parse(LARGEST, 30).expect("a 65-digit decimal");
        let mut total = ExactUnits::Narrow(0);
        for _ in 0..42_001 {
            total = total.plus(&value).expect("exact");
        }
        assert_eq!(
            total.format(30).expect("70 digits"),
            "4200099999999999999999999999999999999999.999999999999999999999999957999"
        );
    }

    #[test]
    fn a_decimal_total_overflows_past_its_integer_groups() {
        // At scale 30 the fraction takes four groups of nine digits and
        // the integer part the other five: 45 digits.
        let mut total = ExactUnits::parse(LARGEST, 30).expect("a 65-digit decimal");
        for _ in 0..30 {
            total = total.plus(&total).expect("exact");
        }
        assert_eq!(total.format(30).expect("45 digits").find('.'), Some(45));
        for _ in 0..4 {
            total = total.plus(&total).expect("exact");
        }
        assert!(total.format(30).is_err());
    }
}
