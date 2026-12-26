//! Counts over a join on an inequality, taken without pairing the rows.
//!
//! `SELECT a.id, COUNT(b.id) FROM t a JOIN t b ON b.id < a.id GROUP BY
//! a.id` pairs every row with half the table before it counts anything:
//! over a hundred thousand rows that is five billion pairs, held as rows.
//! The count needs none of them. How many right rows a left row pairs with
//! is a number read off the right side once it is in order - the rows its
//! bounds reach - and for `<>` it is every right row with a value, less
//! the ones that carry the left row's own.
//!
//! So where an aggregate of nothing but `COUNT`s sits on such a join and
//! groups by the left side alone, the join is replaced by its left input
//! with one more column per counted thing: how many right rows each left
//! row pairs with. `COUNT(*)` and `COUNT(right_expression)` become the sum
//! of those columns over the group, which is the same number.
//!
//! What it must never change, and how each is kept:
//!
//! - **Which pairs the join accepts.** Only a condition that is the
//!   inequalities the nested loop already narrows by, or one `<>`, with
//!   conjuncts that read a single side beside them. The inequalities are
//!   counted through the join's own sorted index (`RangeCounter`), so a
//!   value pairs here with exactly the rows it is searched against there;
//!   `<>` is counted with the keys an equality join hashes by. A conjunct
//!   on the right side alone removes right rows before they are counted;
//!   one on the left side alone leaves a left row with no pair.
//! - **NULL.** A NULL on either side of the comparison pairs with nothing.
//!   `COUNT(expression)` counts the paired right rows whose expression is
//!   not NULL: they are kept in a count of their own.
//! - **The join's kind.** An inner join drops a left row with no pair; a
//!   left join keeps it, as one row whose right side is NULL - one for
//!   `COUNT(*)`, and for a count of a right expression what that
//!   expression gives over the NULL row: none for `b.id`, one for
//!   `COALESCE(b.id, 0)`.
//! - **Memory.** What the right side's indexes hold is taken from the
//!   query's budget; one the budget cannot hold leaves the join as it was.
//! - **No rows.** With no GROUP BY the answer is one row whatever the
//!   input, zero included, so the counts are added here and handed on as
//!   one row.
//! - **What is evaluated, and how often.** The join as written evaluates
//!   a counted expression and a grouping key once per pair. A volatile
//!   grouping key (`RAND()`, `UUID_SHORT()`, a user variable) leaves the
//!   join as it was. So does a counted expression that fails on any right
//!   row, which may pair with nothing.
//! - **Warnings.** A counted expression warns as often as it is evaluated
//!   here, once a right row and once for all unpaired left ones, and not
//!   once a pair: the join that would warn so makes every pair, and can
//!   take minutes where the count is instant.
//! - **A count given up.** Sides that are scans are read from the start by
//!   the join, with the warnings and the budget the statement had. A side
//!   that is more than a scan is costly to build twice, so the join is given
//!   both as they stand, the rows read so far first (`BuiltSides`), and what
//!   they warned of is warned of once. Only where those rows took more than
//!   a share of the budget, or the left side was already being counted, are
//!   such sides built again too. A side with an aggregate or a correlated
//!   subquery in it may keep an answer that is not worked out again (see
//!   `plain`), so there what the sides warned of stands, and may be warned
//!   of twice. The count is not tried where a costly side's keys are known
//!   to be single or its rows too few, and a join given up over one is not
//!   tried again. No side may assign a user variable, which a second reading
//!   would assign again.
//! - **What is read of the right side.** An equality join reads a small
//!   left side first and leaves out the right rows whose key it does not
//!   carry. So does the count: those rows pair with nothing, and a left
//!   row's count is of the rows it pairs with. Only plain columns are
//!   asked, integers or text of one collation, which are evaluated without
//!   a warning and compare as the join compares them. The look is taken
//!   only where it costs little to have been for nothing: at a table under
//!   filters, of few rows beside the right side's. A left side that does
//!   not end within what may be held of it is let go before the right side
//!   is read, and read again after it.
//! - **Anything else** - another condition, a value outside the ordered
//!   domain, more rows than are worth holding - leaves the join as it was.

use std::collections::{HashMap, HashSet, VecDeque};

use pintail_catalog::{DatabaseId, TableId};
use pintail_sql::{
    AggregateFunction, BinaryOp, BoundAggregate, BoundColumn, BoundExpr, BoundExprKind,
    BoundJoinKind, ScalarFunction,
};
use pintail_types::{DataType, Value};

use super::join::{
    JoinHashKey, PROBE_PREFETCH_BUILD_RATIO, PROBE_PREFETCH_ROWS, RangeCounter, RangeKey,
    compacted, normalized_join_key, probe_key_set,
};
use super::order::integer_type;
use super::plain::{expression_is_plain, plan_is_plain, plan_is_redone};
use super::{
    ExecError, JoinKeyMode, KeyForm, MemoryTracker, PhysicalPlan, PullOperator, Scan, ScanProvider,
    batch_row, build_operator, estimated_row_payload_bytes, hash_join_key_mode, pair_key_collation,
};
use crate::collation::Collation;
use crate::expression::{CompiledExpr, predicate_truth};
use crate::{ColumnVector, RecordBatch};

/// Rows either side may hold before the join is left as it was.
const MAX_SIDE_ROWS: usize = 4 << 20;

/// [`MAX_SIDE_ROWS`], or what a test puts in its place.
fn max_side_rows() -> usize {
    #[cfg(test)]
    if let Some(rows) = tests::SIDE_ROWS.get() {
        return rows;
    }
    MAX_SIDE_ROWS
}

/// Right rows of an equality join read to decide whether it is counted: a
/// join that keeps its own path reads them a second time.
const EQUAL_MAX_RIGHT_ROWS: u64 = 1 << 20;

/// Right rows per key from which an equality join is counted. Under it the
/// join's own paths, which fold a probe row's few pairs in parallel, are
/// the better answer.
const EQUAL_ROWS_PER_KEY: u64 = 256;

/// Right rows an equality join takes between two looks at whether counting
/// it is still worth the rest of them.
const EQUAL_CHECK_ROWS: u64 = 1024;

/// The share of the query's memory the left rows read before the right side
/// may take, as the rows they are counted in. A right side that needs all
/// but this share for itself, though it is read through the keys, is the
/// one a look can still leave without its memory.
const LOOK_MEMORY_SHARE: usize = 16;

/// The share of the right side's rows that may be scanned of the left one
/// for a look, which can turn out to have been for nothing.
const LOOK_SCAN_SHARE: u64 = 4;

/// Whether right rows hold too few to a key for an equality join to be
/// counted, where `rows` of them carry a key and there are `keys`.
///
/// Asked of a side that has been read, this is of what it holds. Asked
/// before that, it is of the most rows it can still turn out to hold and
/// the fewest keys, so a count given up early is one that would have been
/// given up at the end. An estimate has no say: one far too low, or a rate
/// carried on past where it holds, would leave a join to make every pair.
const fn too_few_per_key(rows: u64, keys: u64) -> bool {
    rows < keys.saturating_mul(EQUAL_ROWS_PER_KEY)
}

/// The most rows `plan` can give, where that is certain: those of the
/// snapshot it reads.
fn rows_at_most(plan: &PhysicalPlan, provider: &dyn ScanProvider) -> Option<u64> {
    match plan {
        PhysicalPlan::Scan(scan) => {
            if scan.table.input.is_some() || scan.table.json_table.is_some() {
                return None;
            }
            let held = provider.rows_at_most(scan.table.database_id, scan.table.table_id);
            [held, scan.limit].into_iter().flatten().min()
        }
        PhysicalPlan::HashAggregate {
            input, group_by, ..
        } if !group_by.is_empty() => rows_at_most(input, provider),
        PhysicalPlan::Filter { input, .. }
        | PhysicalPlan::Project { input, .. }
        | PhysicalPlan::Derived { input, .. }
        | PhysicalPlan::Distinct { input, .. }
        | PhysicalPlan::Sort { input, .. }
        | PhysicalPlan::Window { input, .. }
        | PhysicalPlan::Limit { input, .. } => rows_at_most(input, provider),
        _ => None,
    }
}

/// The most rows reading a table under filters scans.
struct Scanned {
    rows: u64,
    /// Whether a filter reads the table's key in a way that may leave most
    /// of those rows unread.
    fewer: bool,
    /// Whether they are all read when the scan is opened.
    at_once: bool,
}

/// What reading `plan`, a table under filters, scans at most: the rows of
/// the snapshot, or those around the integers the scan finds by its key.
fn rows_scanned(plan: &PhysicalPlan, provider: &dyn ScanProvider) -> Option<Scanned> {
    let mut conjuncts = Vec::new();
    let mut plan = plan;
    let scan = loop {
        match plan {
            PhysicalPlan::Filter { input, predicate } => {
                flatten_and(predicate, &mut conjuncts);
                plan = input;
            }
            PhysicalPlan::Project { input, .. } => plan = input,
            PhysicalPlan::Scan(scan)
                if scan.table.input.is_none() && scan.table.json_table.is_none() =>
            {
                break scan;
            }
            _ => return None,
        }
    };
    conjuncts.extend(&scan.predicates);
    let rows = provider.rows_at_most(scan.table.database_id, scan.table.table_id)?;
    let named = scan
        .predicates
        .iter()
        .filter_map(|predicate| key_rows(scan, predicate))
        .min();
    let others = scan
        .table
        .columns
        .iter()
        .filter(|column| !scan.table.key_column_ids.contains(&column.column_id))
        .cloned()
        .collect::<Vec<_>>();
    Some(Scanned {
        at_once: provider.reads_when_opened(scan.table.database_id, scan.table.table_id),
        rows: named.map_or(rows, |named| named.min(rows)),
        fewer: named.is_none()
            && conjuncts
                .iter()
                .any(|conjunct| !reads_only(conjunct, &others)),
    })
}

/// The most rows a scan reads for a `predicate` that compares its table's
/// own key with integers. A key is compared with a number of another type,
/// or with text, as a double, and doubles stand for more than one large
/// integer each.
fn key_rows(scan: &Scan, predicate: &BoundExpr) -> Option<u64> {
    let is_key = |expression: &BoundExpr| super::key_lookup::found_by_key(scan, expression);
    let integer = |expression: &BoundExpr| match &expression.kind {
        BoundExprKind::Literal(value) => super::key_lookup::integer_key(value),
        _ => None,
    };
    let (key, values) = match &predicate.kind {
        BoundExprKind::Binary {
            op: BinaryOp::Equal,
            left,
            right,
        } => {
            let (key, value) = if is_key(left) {
                (left, right)
            } else {
                (right, left)
            };
            (&**key, vec![integer(value)?])
        }
        BoundExprKind::Scalar {
            function: ScalarFunction::InList { negated: false },
            args,
        } => {
            let (key, values) = args.split_first()?;
            (key, values.iter().map(integer).collect::<Option<_>>()?)
        }
        _ => return None,
    };
    if !is_key(key) {
        return None;
    }
    super::points::rows_read(values, super::key_lookup::unsigned_type(key.data_type))
}

/// Whether the left side may be looked at before the right one is read:
/// what that scans is certain, and little beside the scan of the right
/// side. One that may itself be cut short is taken for nothing. A look let
/// go opens the left side again, so not one that is read by being opened.
fn may_look(left: &PhysicalPlan, right: &PhysicalPlan, provider: &dyn ScanProvider) -> bool {
    let beside = rows_scanned(right, provider)
        .filter(|right| !right.fewer)
        .map_or(0, |right| right.rows / LOOK_SCAN_SHARE);
    plan_is_plain(left)
        && rows_scanned(left, provider)
            .is_some_and(|left| !left.at_once && left.rows <= beside.max(PROBE_PREFETCH_ROWS))
}

/// Counts the right rows an equality join took before it kept its own path,
/// which reads them again.
fn count_declined(rows: u64) {
    crate::counters::count(|counters| {
        counters.counted_join_declined_rows =
            counters.counted_join_declined_rows.saturating_add(rows);
    });
}

/// The sides of a join whose count was given up, for the join to go on with:
/// each with its columns, and still charged what it holds.
pub(super) struct BuiltSides {
    pub(super) left: (PullOperator, Vec<BoundColumn>),
    pub(super) right: (PullOperator, Vec<BoundColumn>),
}

/// The right batches a count has read, kept for the join while they are few.
struct Kept<'a> {
    memory: &'a MemoryTracker,
    /// `None` once they are let go, or where they are not wanted.
    batches: Option<VecDeque<(RecordBatch, usize)>>,
    bytes: usize,
}

impl Kept<'_> {
    fn push(&mut self, batch: &RecordBatch) {
        let Some(batches) = &mut self.batches else {
            return;
        };
        let bytes = batch.estimated_bytes();
        if self.bytes.saturating_add(bytes) > self.memory.limit() / LOOK_MEMORY_SHARE
            || self.memory.reserve(bytes).is_err()
        {
            self.let_go();
            return;
        }
        self.bytes = self.bytes.saturating_add(bytes);
        batches.push_back((batch.clone(), bytes));
    }

    /// Gives the batches up; whether there were any, and so room was made.
    fn let_go(&mut self) -> bool {
        self.batches = None;
        let bytes = std::mem::take(&mut self.bytes);
        self.memory.release(bytes);
        bytes > 0
    }
}

impl Drop for Kept<'_> {
    fn drop(&mut self) {
        self.let_go();
    }
}

/// The aggregate's new input: its rows, their layout, and the aggregates
/// rewritten to add the counts up.
pub(super) struct Counted {
    pub(super) input: PullOperator,
    pub(super) columns: Vec<BoundColumn>,
    pub(super) aggregates: Vec<BoundAggregate>,
    /// What its rows are charged.
    charged: usize,
}

fn same_column(left: &BoundColumn, right: &BoundColumn) -> bool {
    left.database_id == right.database_id
        && left.table_id == right.table_id
        && left.column_id == right.column_id
        && left
            .relation_name
            .eq_ignore_ascii_case(&right.relation_name)
}

/// Whether `expression` is plain and every column it reads is one of
/// `columns`.
fn reads_only(expression: &BoundExpr, columns: &[BoundColumn]) -> bool {
    match &expression.kind {
        BoundExprKind::Column(column) => {
            !column.outer
                && columns
                    .iter()
                    .any(|candidate| same_column(candidate, column))
        }
        BoundExprKind::Literal(_) => true,
        BoundExprKind::Unary { expr, .. } | BoundExprKind::IsNull { expr, .. } => {
            reads_only(expr, columns)
        }
        BoundExprKind::Binary { left, right, .. } => {
            reads_only(left, columns) && reads_only(right, columns)
        }
        BoundExprKind::Scalar { args, .. } => {
            args.iter().all(|argument| reads_only(argument, columns))
        }
        _ => false,
    }
}

fn flatten_and<'a>(expression: &'a BoundExpr, conjuncts: &mut Vec<&'a BoundExpr>) {
    match &expression.kind {
        BoundExprKind::Binary {
            op: BinaryOp::And,
            left,
            right,
        } => {
            flatten_and(left, conjuncts);
            flatten_and(right, conjuncts);
        }
        _ => conjuncts.push(expression),
    }
}

/// How the right rows one left row pairs with are counted.
enum Pairing {
    /// The right rows the left row's bounds reach.
    Range(RangeCounter),
    /// Every right row with a value, less those that carry the left row's.
    Unequal {
        left: CompiledExpr,
        right: CompiledExpr,
        mode: JoinKeyMode,
        rows: u64,
        by_key: HashMap<JoinHashKey, u64>,
    },
    /// The right rows that carry the left row's keys.
    Equal {
        left: Vec<(CompiledExpr, JoinKeyMode)>,
        right: Vec<(CompiledExpr, JoinKeyMode)>,
        rows: u64,
        by_key: HashMap<JoinHashKey, u64>,
    },
}

/// One row's keys as one key, `None` when a key is NULL under an equality
/// NULL never satisfies.
fn equal_key(
    parts: &[(CompiledExpr, JoinKeyMode)],
    batch: &RecordBatch,
    row: usize,
) -> Result<Option<JoinHashKey>, ExecError> {
    let mut keys = Vec::with_capacity(parts.len());
    for (expression, mode) in parts {
        let Some(key) = normalized_join_key(expression.evaluate(batch, row)?, *mode)? else {
            return Ok(None);
        };
        keys.push(key);
    }
    Ok(Some(JoinHashKey::Composite(keys)))
}

/// What the counts of one row have in common. An equality's key is evaluated
/// once a row for all of them, as its join does.
enum Shared {
    Key(JoinHashKey),
    /// The key is NULL: the row pairs with nothing.
    Unpaired,
    /// An inequality's row is read by each count for itself.
    Nothing,
}

impl Shared {
    fn of(key: Option<JoinHashKey>) -> Self {
        key.map_or(Self::Unpaired, Self::Key)
    }
}

/// Counts one more right row under `key`: the bytes a key seen for the
/// first time holds outside the map's own slots.
fn count_key(by_key: &mut HashMap<JoinHashKey, u64>, key: JoinHashKey) -> usize {
    let bytes = key.heap_bytes();
    let count = by_key.entry(key).or_default();
    *count += 1;
    if *count == 1 { bytes } else { 0 }
}

impl Pairing {
    /// Takes one right row: the bytes it adds outside the index's own
    /// slots, or `None` when no count here answers for it.
    fn push(&mut self, batch: &RecordBatch, row: usize) -> Result<Option<usize>, ExecError> {
        match self {
            Self::Range(counter) => counter.push(batch, row),
            Self::Equal { right, .. } => {
                let key = equal_key(right, batch, row)?;
                Ok(Some(key.map_or(0, |key| self.take(key))))
            }
            Self::Unequal {
                right,
                mode,
                rows,
                by_key,
                ..
            } => {
                let Some(key) = normalized_join_key(right.evaluate(batch, row)?, *mode)? else {
                    return Ok(Some(0));
                };
                *rows += 1;
                Ok(Some(count_key(by_key, key)))
            }
        }
    }

    /// The key a right row shares between all that is counted.
    fn right_key(&self, batch: &RecordBatch, row: usize) -> Result<Shared, ExecError> {
        match self {
            Self::Equal { right, .. } => equal_key(right, batch, row).map(Shared::of),
            Self::Range(_) | Self::Unequal { .. } => Ok(Shared::Nothing),
        }
    }

    /// [`Self::right_key`] of a left row.
    fn left_key(&self, batch: &RecordBatch, row: usize) -> Result<Shared, ExecError> {
        match self {
            Self::Equal { left, .. } => equal_key(left, batch, row).map(Shared::of),
            Self::Range(_) | Self::Unequal { .. } => Ok(Shared::Nothing),
        }
    }

    /// Takes one more right row under an equality's `key`: the bytes it adds
    /// outside the index's own slots.
    fn take(&mut self, key: JoinHashKey) -> usize {
        match self {
            Self::Equal { rows, by_key, .. } => {
                *rows += 1;
                count_key(by_key, key)
            }
            Self::Range(_) | Self::Unequal { .. } => 0,
        }
    }

    /// The right rows taken under an equality's `key`.
    fn held_under(&self, key: &JoinHashKey) -> u64 {
        match self {
            Self::Equal { by_key, .. } => by_key.get(key).copied().unwrap_or(0),
            Self::Range(_) | Self::Unequal { .. } => 0,
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Range(counter) => counter.len(),
            Self::Unequal { by_key, .. } | Self::Equal { by_key, .. } => by_key.len(),
        }
    }

    /// The rows an equality's index holds and the keys they share.
    fn rows_and_keys(&self) -> (u64, u64) {
        match self {
            Self::Equal { rows, by_key, .. } => (*rows, by_key.len() as u64),
            Self::Range(_) | Self::Unequal { .. } => (0, 0),
        }
    }

    /// The bytes the index's slots take, spare ones included: a map keeps
    /// a control byte beside each slot and grows by doubling, as a sorted
    /// run does.
    fn slot_bytes(&self) -> usize {
        match self {
            Self::Range(counter) => counter.slot_bytes(),
            Self::Unequal { by_key, .. } | Self::Equal { by_key, .. } => by_key
                .capacity()
                .saturating_mul(size_of::<(JoinHashKey, u64)>() + 1),
        }
    }

    fn count(&self, batch: &RecordBatch, row: usize) -> Result<Option<u64>, ExecError> {
        match self {
            Self::Range(counter) => counter.count(batch, row),
            Self::Equal { left, .. } => Ok(Some(
                equal_key(left, batch, row)?.map_or(0, |key| self.held_under(&key)),
            )),
            Self::Unequal {
                left,
                mode,
                rows,
                by_key,
                ..
            } => Ok(Some(
                match normalized_join_key(left.evaluate(batch, row)?, *mode)? {
                    None => 0,
                    Some(key) => rows - by_key.get(&key).copied().unwrap_or(0),
                },
            )),
        }
    }
}

/// The pairing a join condition's two-sided conjuncts ask for, built
/// afresh for each thing counted.
struct PairingPlan<'a> {
    ranges: &'a [RangeKey],
    unequal: Option<(&'a BoundExpr, &'a BoundExpr)>,
    /// A hash join's keys, left then right, and whether each is `<=>`.
    equal: &'a [(&'a BoundExpr, &'a BoundExpr, bool)],
    left_columns: &'a [BoundColumn],
    right_columns: &'a [BoundColumn],
    collation: Collation,
}

impl PairingPlan<'_> {
    fn build(&self) -> Result<Option<Pairing>, ExecError> {
        if !self.equal.is_empty() {
            let mut left_keys = Vec::with_capacity(self.equal.len());
            let mut right_keys = Vec::with_capacity(self.equal.len());
            for (left, right, null_safe) in self.equal {
                let Some(mode) = hash_join_key_mode(
                    left.data_type,
                    right.data_type,
                    pair_key_collation(left, right, self.collation),
                ) else {
                    return Ok(None);
                };
                let mode = JoinKeyMode {
                    null_safe: *null_safe,
                    ..mode
                };
                left_keys.push((
                    CompiledExpr::compile(left, self.left_columns, self.collation)?,
                    mode,
                ));
                right_keys.push((
                    CompiledExpr::compile(right, self.right_columns, self.collation)?,
                    mode,
                ));
            }
            return Ok(Some(Pairing::Equal {
                left: left_keys,
                right: right_keys,
                rows: 0,
                by_key: HashMap::new(),
            }));
        }
        if let Some((left, right)) = self.unequal {
            let Some(mode) = hash_join_key_mode(
                left.data_type,
                right.data_type,
                pair_key_collation(left, right, self.collation),
            ) else {
                return Ok(None);
            };
            return Ok(Some(Pairing::Unequal {
                left: CompiledExpr::compile(left, self.left_columns, self.collation)?,
                right: CompiledExpr::compile(right, self.right_columns, self.collation)?,
                mode,
                rows: 0,
                by_key: HashMap::new(),
            }));
        }
        Ok(RangeCounter::compile(
            self.ranges,
            self.left_columns,
            self.right_columns,
            self.collation,
        )?
        .map(Pairing::Range))
    }
}

/// The bytes the right side's pairing indexes hold, given back to the
/// budget when they go: on every way out, the counts handed on included.
struct Held<'a> {
    memory: &'a MemoryTracker,
    bytes: usize,
}

impl Held<'_> {
    /// Takes what the indexes hold beyond what is already taken. `false`
    /// when the budget cannot hold it.
    fn grow_to(&mut self, bytes: usize) -> bool {
        let more = bytes.saturating_sub(self.bytes);
        if more == 0 {
            return true;
        }
        if self.memory.reserve(more).is_err() {
            return false;
        }
        self.bytes = self.bytes.saturating_add(more);
        true
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.memory.release(self.bytes);
    }
}

/// The left rows read before the right side, with what is charged for them
/// and for their keys: given back as they are taken, and the rest whichever
/// way the count ends.
struct Ahead<'a> {
    memory: &'a MemoryTracker,
    batches: VecDeque<(RecordBatch, usize)>,
    /// Bytes of the batch last taken.
    taken: usize,
    /// Bytes of the keys the right side is read through.
    keys: usize,
}

impl Ahead<'_> {
    /// The next batch held; the one before it is done with.
    fn next(&mut self) -> Option<RecordBatch> {
        self.memory.release(std::mem::take(&mut self.taken));
        let (batch, bytes) = self.batches.pop_front()?;
        self.taken = bytes;
        Some(batch)
    }

    /// Gives back the keys, once the right side has been read.
    fn drop_keys(&mut self) {
        self.memory.release(std::mem::take(&mut self.keys));
    }
}

impl Ahead<'_> {
    /// The rows as an operator, which gives back what is charged for them as
    /// it hands them out, and with the last what the keys hold.
    fn into_operator(mut self) -> PullOperator {
        let mut batches = std::mem::take(&mut self.batches);
        if let Some((_, bytes)) = batches.back_mut() {
            *bytes = bytes.saturating_add(std::mem::take(&mut self.keys));
        }
        PullOperator::Replayed {
            batches,
            rest: Box::new(PullOperator::Empty),
            held: 0,
        }
    }
}

impl Drop for Ahead<'_> {
    fn drop(&mut self) {
        self.drop_keys();
        while self.next().is_some() {}
    }
}

/// Reads the left side to its end and gives its rows and their keys, where
/// both fit and there are few enough of them to leave out much of a right
/// side of `build_estimate` rows. Else all that was read is let go, with
/// its charges and warnings, and the side is to be built anew. `built` is
/// what building it was charged: a scan can hold its rows from then on.
fn look<'a>(
    left: &mut PullOperator,
    key: &CompiledExpr,
    mode: JoinKeyMode,
    counts: usize,
    build_estimate: Option<u64>,
    built: usize,
    memory: &'a MemoryTracker,
) -> Result<Option<(Ahead<'a>, HashSet<JoinHashKey>)>, ExecError> {
    let before = memory.held_by_operators().saturating_sub(built);
    // All the left side has been charged for, whatever it was for.
    let charged = || memory.held_by_operators().saturating_sub(before);
    let warnings = super::StatementWarnings::held();
    let mut read = || -> Result<Option<_>, ExecError> {
        let ceiling = memory.limit() / LOOK_MEMORY_SHARE;
        let mut batches = VecDeque::new();
        let mut rows = 0_u64;
        let mut unpacked = 0_usize;
        while let Some(batch) = left.next_batch(memory)? {
            memory.check_interruption()?;
            rows = rows.saturating_add(batch.visible_row_count() as u64);
            if rows > PROBE_PREFETCH_ROWS
                || build_estimate
                    .is_some_and(|build| rows.saturating_mul(PROBE_PREFETCH_BUILD_RATIO) > build)
            {
                return Ok(None);
            }
            // A batch can hold a text once for many rows; the rows do not.
            for row in batch.selection().selected_rows() {
                unpacked = unpacked
                    .saturating_add(estimated_row_payload_bytes(&batch_row(&batch, row)?))
                    .saturating_add(counts.saturating_mul(size_of::<Value>()));
                if unpacked > ceiling {
                    return Ok(None);
                }
            }
            // Nor are the rows a filter turned away to be held with them.
            let batch = compacted(batch)?;
            let bytes = batch.estimated_bytes();
            memory.reserve(bytes)?;
            batches.push_back((batch, bytes));
            if charged() > ceiling {
                return Ok(None);
            }
        }
        let mut reserved = 0;
        let held = batches.iter().map(|(batch, bytes)| (batch, *bytes));
        let keys = probe_key_set(held, key, mode, &mut reserved, memory)?;
        Ok((charged() <= ceiling).then_some((batches, keys, reserved)))
    };
    match read() {
        Ok(Some((batches, keys, reserved))) => {
            return Ok(Some((
                Ahead {
                    memory,
                    batches,
                    taken: 0,
                    keys: reserved,
                },
                keys,
            )));
        }
        Ok(None) | Err(ExecError::MemoryLimitExceeded { .. }) => {}
        Err(error) => return Err(error),
    }
    *left = PullOperator::Empty;
    memory.release(charged());
    warnings.restore();
    crate::counters::count(|counters| {
        counters.counted_join_looks_dropped = counters.counted_join_looks_dropped.saturating_add(1);
    });
    Ok(None)
}

/// The key of an equality join its right side can be read through: the
/// left and the right column and how they compare. One key is enough, as
/// every pair is still made by all of them.
fn read_through(
    equal: &[(&BoundExpr, &BoundExpr, bool)],
    pairing: &Pairing,
) -> Option<(CompiledExpr, CompiledExpr, JoinKeyMode)> {
    let Pairing::Equal { left, right, .. } = pairing else {
        return None;
    };
    if equal.iter().any(|(_, _, null_safe)| *null_safe) {
        return None;
    }
    let column = |expression: &BoundExpr| match &expression.kind {
        BoundExprKind::Column(column) if !column.outer => Some(column.clone()),
        _ => None,
    };
    equal.iter().zip(left.iter().zip(right)).find_map(
        |((left, right, _), ((left_key, mode), (right_key, _)))| {
            let (left, right) = (column(left)?, column(right)?);
            let alike = match mode.form {
                KeyForm::Integer => {
                    integer_type(Some(left.data_type)) && integer_type(Some(right.data_type))
                }
                KeyForm::CollatedText(_) => [&left, &right].iter().all(|column| {
                    column.data_type == DataType::Utf8
                        && column.enum_labels.is_none()
                        && column.collation == left.collation
                }),
                _ => false,
            };
            alike.then(|| (left_key.clone(), right_key.clone(), *mode))
        },
    )
}

/// Carried as the signed integer COUNT is, so that adding them up stays on
/// packed columns.
fn paired_count(count: u64) -> Result<Value, ExecError> {
    i64::try_from(count)
        .map(Value::Int64)
        .map_err(|_| ExecError::NumericOverflow)
}

fn count_column(index: usize) -> BoundColumn {
    BoundColumn {
        database_id: DatabaseId::new(u64::MAX),
        table_id: TableId::new(u64::MAX - 2),
        column_id: u32::try_from(index).unwrap_or(u32::MAX),
        relation_name: "<paired>".to_owned(),
        name: format!("<paired-{index}>"),
        data_type: DataType::Int64,
        nullable: false,
        collation: None,
        enum_labels: None,
        declared_set: false,
        geometry: false,
        timestamp: false,
        binary_width: None,
        bit_width: None,
        float_decimals: None,
        outer: false,
        scope_depth: 0,
        using_shadowed: false,
    }
}

/// The aggregate's input with the join counted rather than run, when
/// `input` is a join this module counts and the aggregate only counts.
/// Otherwise the join is to be built, over the sides given with the answer
/// where there are any.
pub(super) fn plan(
    input: &PhysicalPlan,
    group_by: &[BoundExpr],
    aggregates: &[BoundAggregate],
    provider: &dyn ScanProvider,
    memory: &MemoryTracker,
    collation: Collation,
) -> Result<Result<Counted, Option<BuiltSides>>, ExecError> {
    let plain = sides_are(input, plan_is_plain);
    if !plain && given_up(memory).iter().any(|(join, _)| join == input) {
        return Ok(Err(None));
    }
    let before = memory.held_by_operators();
    let warnings = super::StatementWarnings::held();
    let mut sides = Sides::new();
    let mut built = None;
    let counted = attempt(
        input, group_by, aggregates, provider, memory, collation, &mut sides, &mut built,
    )?;
    if let Some(built) = built {
        // What is still charged is theirs, and so are the warnings but for
        // the count's own.
        drop(sides);
        crate::counters::count(|counters| {
            counters.counted_join_sides_handed =
                counters.counted_join_sides_handed.saturating_add(1);
        });
        return Ok(Err(Some(built)));
    }
    let Some(counted) = counted else {
        // The two sides are gone by now, and dropping an operator releases
        // nothing, so what is still charged for one beyond `before` was
        // theirs.
        memory.release(memory.held_by_operators().saturating_sub(before));
        // What the count evaluated for itself goes with it. The join raises
        // again what it does again; a side that may have kept an answer it
        // warned over does not, so there the sides' warnings stand, and
        // those it does raise again are raised twice.
        drop(sides);
        if sides_are(input, plan_is_redone) {
            warnings.restore();
        }
        return Ok(Err(None));
    };
    if !plain {
        given_up(memory).retain(|(join, _)| join != input);
    }
    // The sides are read and gone here too; only the counts are still held.
    memory.release(
        memory
            .held_by_operators()
            .saturating_sub(before.saturating_add(counted.charged)),
    );
    sides.keep_own();
    Ok(Ok(counted))
}

/// The statement's joins whose count was given up over a costly side, and
/// those being tried over one.
fn given_up(
    memory: &MemoryTracker,
) -> std::sync::MutexGuard<'_, Vec<(PhysicalPlan, crate::PlanHeld)>> {
    memory
        .given_up
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Whether no two rows of `side` can carry the same `keys`: it is grouped,
/// and every grouping key is one of them.
fn is_single_per_key(side: &PhysicalPlan, keys: &[&BoundExpr]) -> bool {
    let PhysicalPlan::Derived { input, columns } = side else {
        return false;
    };
    let mut plan = input.as_ref();
    let mut grouped_by: Option<Vec<usize>> = None;
    loop {
        match plan {
            PhysicalPlan::Sort { input, .. }
            | PhysicalPlan::Limit { input, .. }
            | PhysicalPlan::Filter { input, .. } => plan = input,
            PhysicalPlan::Project { input, expressions } if grouped_by.is_none() => {
                grouped_by = Some(
                    keys.iter()
                        .filter_map(|key| {
                            let BoundExprKind::Column(key) = &key.kind else {
                                return None;
                            };
                            let at = columns.iter().position(|column| same_column(column, key))?;
                            match expressions.get(at)?.expr.kind {
                                BoundExprKind::GroupKey(index) => Some(index),
                                _ => None,
                            }
                        })
                        .collect(),
                );
                plan = input;
            }
            PhysicalPlan::HashAggregate { group_by, .. } => {
                return grouped_by
                    .is_some_and(|keys| (0..group_by.len()).all(|index| keys.contains(&index)));
            }
            _ => return false,
        }
    }
}

/// The warnings a count being tried raises for itself, over keys and
/// counted expressions, held apart from those its two sides raise. Dropped,
/// they were never raised.
struct Sides {
    own: Vec<super::WorkerWarnings>,
    /// Where the statement's warnings stood when a side last ended its work.
    mark: super::WarningMark,
}

impl Sides {
    fn new() -> Self {
        Self {
            own: Vec::new(),
            mark: super::WarningMark::here(),
        }
    }

    /// Runs `work` on a side.
    fn watch<T>(&mut self, work: impl FnOnce() -> T) -> T {
        self.own.extend(self.mark.take_since());
        let output = work();
        self.mark = super::WarningMark::here();
        output
    }

    /// Raises the count's own warnings after all.
    fn keep_own(mut self) {
        for warnings in std::mem::take(&mut self.own) {
            warnings.replay();
        }
        self.mark = super::WarningMark::here();
    }
}

impl Drop for Sides {
    fn drop(&mut self) {
        let _ = self.mark.take_since();
    }
}

/// Whether both sides of a join are what `test` asks.
fn sides_are(join: &PhysicalPlan, test: fn(&PhysicalPlan) -> bool) -> bool {
    match join {
        PhysicalPlan::NestedLoopJoin { left, right, .. }
        | PhysicalPlan::HashJoin { left, right, .. } => test(left) && test(right),
        _ => false,
    }
}

/// The columns a side has, where they are known before it is built.
fn known_columns(side: &PhysicalPlan) -> Option<Vec<BoundColumn>> {
    match side {
        PhysicalPlan::Derived { columns, .. } => Some(columns.clone()),
        PhysicalPlan::Filter { input, .. } => known_columns(input),
        PhysicalPlan::Scan(scan) => Some(
            scan.table
                .columns
                .iter()
                .filter(|column| scan.projected_column_ids.contains(&column.column_id))
                .cloned()
                .collect(),
        ),
        _ => None,
    }
}

/// Whether the aggregate reads the sides as a count needs it to: it groups
/// by the left side alone and counts expressions of the right side alone.
fn reads_sides_apart(
    group_by: &[BoundExpr],
    aggregates: &[BoundAggregate],
    left: &[BoundColumn],
    right: &[BoundColumn],
) -> bool {
    // A column both sides carry would name either: the sides of a
    // self-join differ by alias, and anything else is not counted here.
    !left
        .iter()
        .any(|column| right.iter().any(|other| same_column(column, other)))
        && group_by
            .iter()
            .all(|expression| reads_only(expression, left))
        && aggregates
            .iter()
            .filter_map(|aggregate| aggregate.expr.as_ref())
            .all(|expression| reads_only(expression, right) && !reads_only(expression, &[]))
}

/// [`plan`], leaving what the two sides hold charged when it answers `None`,
/// and the sides themselves in `built` where the join can go on with them.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)] // one shape check and one pass over each side
fn attempt(
    input: &PhysicalPlan,
    group_by: &[BoundExpr],
    aggregates: &[BoundAggregate],
    provider: &dyn ScanProvider,
    memory: &MemoryTracker,
    collation: Collation,
    sides: &mut Sides,
    built: &mut Option<BuiltSides>,
) -> Result<Option<Counted>, ExecError> {
    let (left, right, kind, ranges, condition, equal) = match input {
        PhysicalPlan::NestedLoopJoin {
            left,
            right,
            kind: kind @ (BoundJoinKind::Inner | BoundJoinKind::Left),
            keys,
            ranges,
            condition,
        } if keys.is_empty() => (
            left,
            right,
            *kind,
            ranges.as_slice(),
            Some(condition),
            Vec::new(),
        ),
        // An equality join grouped by its left side: counted only where
        // each key holds so many right rows that pairing them is the cost,
        // and only over a right side small enough to read again when the
        // join keeps its own path.
        PhysicalPlan::HashJoin {
            left,
            right,
            kind: kind @ (BoundJoinKind::Inner | BoundJoinKind::Left),
            left_key,
            extra_keys,
            null_safe,
            right_key,
            build_estimate: Some(build_rows),
            residual: None,
            ..
        } if !group_by.is_empty() && *build_rows <= EQUAL_MAX_RIGHT_ROWS => {
            let null_safe_at = |key: usize| null_safe.get(key).copied().unwrap_or(false);
            let mut equal = vec![(left_key, right_key, null_safe_at(0))];
            equal.extend(
                extra_keys
                    .iter()
                    .enumerate()
                    .map(|(index, (left, right))| (left, right, null_safe_at(index + 1))),
            );
            (left, right, *kind, &[][..], None, equal)
        }
        _ => return Ok(None),
    };
    if aggregates.is_empty()
        || aggregates.iter().any(|aggregate| {
            aggregate.function != AggregateFunction::Count
                || aggregate.distinct
                || !aggregate.order_within.is_empty()
        })
    {
        return Ok(None);
    }
    // A volatile grouping key answers anew each time it is evaluated: once
    // per pair in the join as written, and once per left row here.
    if group_by.iter().any(super::memo::expr_is_volatile) {
        return Ok(None);
    }
    // A count given up has read its sides, and the join reads them again.
    if super::memo::plan_assigns(left) || super::memo::plan_assigns(right) {
        return Ok(None);
    }
    // Nor may an expression answer anew each time: the join as written
    // evaluates an argument once per pair, and here it is once per right row.
    let repeats = |expression: &BoundExpr| {
        expression_is_plain(expression) || !super::memo::expr_is_volatile(expression)
    };
    if !(condition.is_none_or(repeats)
        && equal
            .iter()
            .all(|(left, right, _)| repeats(left) && repeats(right))
        && aggregates
            .iter()
            .filter_map(|aggregate| aggregate.expr.as_ref())
            .all(repeats))
    {
        return Ok(None);
    }
    // What an equality is given up on early: only what is certain.
    let right_at_most = if equal.is_empty() {
        None
    } else {
        rows_at_most(right, provider)
    };
    if !equal.is_empty() && !sides_are(input, plan_is_plain) {
        // Rows that differ in a key the join compares some other way than
        // they are grouped by can still carry one key.
        let keys = equal
            .iter()
            .filter(|(left, right, _)| {
                integer_type(left.data_type) && integer_type(right.data_type)
            })
            .map(|(_, right, _)| *right)
            .collect::<Vec<_>>();
        if right_at_most.is_some_and(|rows| too_few_per_key(rows, 1))
            || is_single_per_key(right, &keys)
        {
            return Ok(None);
        }
    }
    // Building a side may already do its work, so what can be told without
    // is asked first.
    if let (Some(left), Some(right)) = (known_columns(left), known_columns(right))
        && !reads_sides_apart(group_by, aggregates, &left, &right)
    {
        return Ok(None);
    }
    if !sides_are(input, plan_is_plain) {
        let listed = super::copy_plan(input, memory)?;
        given_up(memory).push(listed);
    }
    let operator_of = |side: &PhysicalPlan| {
        let (copied, _held) = super::copy_plan(side, memory)?;
        build_operator(copied, provider, memory, collation)
    };
    let before_left = memory.held_by_operators();
    let (mut left, left_columns) = sides.watch(|| operator_of(left))?;
    let left_built = memory.held_by_operators().saturating_sub(before_left);
    let before_right = memory.held_by_operators();
    let (mut right, right_columns) = sides.watch(|| operator_of(right))?;
    // What the right side is charged, by what building and reading it adds.
    let mut right_held = memory.held_by_operators().saturating_sub(before_right);
    if !reads_sides_apart(group_by, aggregates, &left_columns, &right_columns) {
        return Ok(None);
    }
    // What each aggregate counts: every paired right row, or those whose
    // expression is not NULL. Every paired row is counted first whether an
    // aggregate asks or not: it says which left rows pair at all.
    let mut counted: Vec<Option<&BoundExpr>> = vec![None];
    let mut slots = Vec::with_capacity(aggregates.len());
    for aggregate in aggregates {
        let argument = aggregate.expr.as_ref();
        let slot = counted
            .iter()
            .position(|seen| *seen == argument)
            .unwrap_or_else(|| {
                counted.push(argument);
                counted.len() - 1
            });
        slots.push(slot);
    }
    let mut conjuncts = Vec::new();
    if let Some(condition) = condition {
        flatten_and(condition, &mut conjuncts);
    }
    let mut left_only = Vec::new();
    let mut right_only = Vec::new();
    let mut two_sided = Vec::new();
    for conjunct in conjuncts {
        if reads_only(conjunct, &left_columns) {
            left_only.push(CompiledExpr::compile(conjunct, &left_columns, collation)?);
        } else if reads_only(conjunct, &right_columns) {
            right_only.push(CompiledExpr::compile(conjunct, &right_columns, collation)?);
        } else {
            two_sided.push(conjunct);
        }
    }
    let unequal = match (ranges.is_empty(), two_sided.as_slice()) {
        (true, []) if !equal.is_empty() => None,
        (true, [conjunct]) => {
            let BoundExprKind::Binary {
                op: BinaryOp::NotEqual,
                left: first,
                right: second,
            } = &conjunct.kind
            else {
                return Ok(None);
            };
            if reads_only(first, &left_columns) && reads_only(second, &right_columns) {
                Some((&**first, &**second))
            } else if reads_only(second, &left_columns) && reads_only(first, &right_columns) {
                Some((&**second, &**first))
            } else {
                return Ok(None);
            }
        }
        // Each two-sided conjunct is one of the inequalities the join
        // narrows by, written either way round, and there is no other.
        (false, conjuncts)
            if conjuncts.len() == ranges.len()
                && conjuncts.iter().all(|conjunct| {
                    let (op, left, right) = match &conjunct.kind {
                        BoundExprKind::Binary { op, left, right } => (op, &**left, &**right),
                        BoundExprKind::Scalar {
                            function: ScalarFunction::DecimalComparison { op },
                            args,
                        } if args.len() == 2 => (op, &args[0], &args[1]),
                        _ => return false,
                    };
                    let turned = match op {
                        BinaryOp::Less => BinaryOp::Greater,
                        BinaryOp::LessOrEqual => BinaryOp::GreaterOrEqual,
                        BinaryOp::Greater => BinaryOp::Less,
                        BinaryOp::GreaterOrEqual => BinaryOp::LessOrEqual,
                        _ => return false,
                    };
                    ranges.iter().any(|range| {
                        (range.op == *op && range.left == *left && range.right == *right)
                            || (range.op == turned && range.left == *right && range.right == *left)
                    })
                }) =>
        {
            None
        }
        _ => return Ok(None),
    };
    let pairing = PairingPlan {
        ranges,
        unequal,
        equal: &equal,
        left_columns: &left_columns,
        right_columns: &right_columns,
        collation,
    };
    let mut pairings = Vec::with_capacity(counted.len());
    let mut arguments = Vec::with_capacity(counted.len());
    for argument in &counted {
        let Some(built) = pairing.build()? else {
            return Ok(None);
        };
        pairings.push(built);
        arguments.push(
            argument
                .map(|expression| CompiledExpr::compile(expression, &right_columns, collation))
                .transpose()?,
        );
    }
    // A left join's unpaired row is one row whose right side is NULL: one
    // for COUNT(*), and one for a count of a right expression that is not
    // NULL there, as `COALESCE(b.id, 0)` or `b.id IS NULL` is not.
    // Worked out when the first unpaired row is met, not before: an
    // expression that fails over the NULL row fails a join that has such a
    // row and no other.
    let unpaired_counts = || -> Result<Vec<u64>, ExecError> {
        let nulls = RecordBatch::new(
            1,
            right_columns
                .iter()
                .map(|column| ColumnVector::new(column.data_type, vec![Value::Null]))
                .collect::<Result<_, _>>()?,
        )?;
        arguments
            .iter()
            .map(|argument| {
                Ok(match argument {
                    None => 1,
                    Some(argument) => {
                        u64::from(!matches!(argument.evaluate(&nulls, 0)?, Value::Null))
                    }
                })
            })
            .collect()
    };
    let mut unpaired: Option<Vec<u64>> = None;
    let mut held = Held { memory, bytes: 0 };
    let mut ahead = None;
    if let PhysicalPlan::HashJoin {
        left: left_plan,
        right: right_plan,
        build_estimate,
        ..
    } = input
        && let Some((left_key, right_key, mode)) = read_through(&equal, &pairings[0])
        && may_look(left_plan, right_plan, provider)
    {
        let looked = sides.watch(|| {
            let looked = look(
                &mut left,
                &left_key,
                mode,
                pairings.len(),
                *build_estimate,
                left_built,
                memory,
            )?;
            if looked.is_none() {
                left = operator_of(left_plan)?.0;
            }
            Ok::<_, ExecError>(looked)
        })?;
        if let Some((rows, keys)) = looked {
            ahead = Some(rows);
            if keys.is_empty() {
                right = PullOperator::Empty;
                memory.release(std::mem::take(&mut right_held));
            } else {
                right.restrict_build_keys(right_key, mode, std::sync::Arc::new(keys));
            }
        }
    }
    // What the keys and values hold outside the indexes' own slots.
    let mut outside = 0_usize;
    let mut read = 0_u64;
    let mut kept = Kept {
        memory,
        batches: (!sides_are(input, plan_is_plain)).then(VecDeque::new),
        bytes: 0,
    };
    let declined = 'read: loop {
        // The indexes share the budget with the scan that feeds them: one
        // grown until the scan has no room for its next batch does not fit.
        let room = || {
            memory
                .ensure_transient(right.scan_transient_floor())
                .is_ok()
        };
        if !(room() || kept.let_go() && room()) {
            break 'read true;
        }
        let before_pull = memory.held_by_operators();
        let pulled = sides.watch(|| right.next_batch(memory))?;
        right_held = right_held
            .saturating_add(memory.held_by_operators())
            .saturating_sub(before_pull);
        let Some(batch) = pulled else {
            break 'read false;
        };
        memory.check_interruption()?;
        kept.push(&batch);
        'rows: for row in batch.selection().selected_rows() {
            for conjunct in &right_only {
                if !predicate_truth(&conjunct.evaluate(&batch, row)?)? {
                    continue 'rows;
                }
            }
            if let Some(most) = right_at_most
                && read > 0
                && read.is_multiple_of(EQUAL_CHECK_ROWS)
            {
                let (paired, keys) = pairings[0].rows_and_keys();
                if too_few_per_key(most.saturating_sub(read - paired), keys) {
                    count_declined(read);
                    break 'read true;
                }
            }
            read += 1;
            let shared = pairings[0].right_key(&batch, row)?;
            if matches!(shared, Shared::Unpaired) {
                continue 'rows;
            }
            for (pairing, argument) in pairings.iter_mut().zip(&arguments) {
                if let Some(argument) = argument {
                    // The join as written evaluates an argument over the
                    // pairs alone. One that fails on a right row may fail
                    // on a row no left row pairs with, so the join is left
                    // to answer, and to fail only where a pair does.
                    let Ok(value) = argument.evaluate(&batch, row) else {
                        break 'read true;
                    };
                    if matches!(value, Value::Null) {
                        continue;
                    }
                }
                let taken = if let Shared::Key(key) = &shared {
                    Some(pairing.take(key.clone()))
                } else {
                    pairing.push(&batch, row)?
                };
                let Some(bytes) = taken else {
                    break 'read true;
                };
                outside = outside.saturating_add(bytes);
            }
        }
        // Taken once a batch, by what the indexes have grown to. An index
        // the budget cannot hold leaves the join to its own path, which
        // can spill.
        let slots = pairings.iter().fold(0_usize, |bytes, pairing| {
            bytes.saturating_add(pairing.slot_bytes())
        });
        let wanted = outside.saturating_add(slots);
        if !(held.grow_to(wanted) || kept.let_go() && held.grow_to(wanted)) {
            break 'read true;
        }
        if pairings
            .iter()
            .any(|pairing| pairing.len() > max_side_rows())
        {
            count_declined(read);
            break 'read true;
        }
    };
    let declined = declined || {
        crate::counters::count(|counters| {
            counters.counted_join_right_rows =
                counters.counted_join_right_rows.saturating_add(read);
        });
        // Read through the left side's keys, the right side is all the join
        // would read, and it has been read.
        let (paired, keys) = pairings[0].rows_and_keys();
        let too_few = !equal.is_empty() && ahead.is_none() && too_few_per_key(paired, keys);
        if too_few {
            count_declined(read);
        }
        too_few
    };
    if declined {
        if let Some(batches) = kept.batches.take() {
            kept.bytes = 0;
            let left = match ahead {
                Some(ahead) => {
                    // Its rows are in hand; the scan they came from goes.
                    left.release_reservations(memory);
                    ahead.into_operator()
                }
                None => left,
            };
            let right = PullOperator::Replayed {
                batches,
                rest: Box::new(right),
                held: right_held,
            };
            *built = Some(BuiltSides {
                left: (left, left_columns),
                right: (right, right_columns),
            });
        }
        return Ok(None);
    }
    drop(kept);
    drop(right);
    if let Some(ahead) = &mut ahead {
        ahead.drop_keys();
    }
    for pairing in &mut pairings {
        if let Pairing::Range(counter) = pairing {
            counter.seal();
        }
    }
    let grouped = !group_by.is_empty();
    let mut rows = Vec::new();
    let mut totals = vec![0_u64; pairings.len()];
    let mut reserved = 0_usize;
    let mut pairs = 0_u64;
    loop {
        let batch = if let Some(batch) = ahead.as_mut().and_then(Ahead::next) {
            batch
        } else {
            // Nor do they fit where they leave the left side no room to be
            // read.
            if memory
                .ensure_transient(left.scan_transient_floor())
                .is_err()
            {
                memory.release(reserved);
                return Ok(None);
            }
            let Some(batch) = sides.watch(|| left.next_batch(memory))? else {
                break;
            };
            batch
        };
        memory.check_interruption()?;
        'rows: for row in batch.selection().selected_rows() {
            let mut reaches = true;
            for conjunct in &left_only {
                if !predicate_truth(&conjunct.evaluate(&batch, row)?)? {
                    reaches = false;
                    break;
                }
            }
            let shared = if reaches {
                pairings[0].left_key(&batch, row)?
            } else {
                Shared::Unpaired
            };
            let mut counts = Vec::with_capacity(pairings.len());
            for pairing in &pairings {
                counts.push(match &shared {
                    Shared::Key(key) => pairing.held_under(key),
                    Shared::Unpaired => 0,
                    Shared::Nothing => {
                        let Some(count) = pairing.count(&batch, row)? else {
                            memory.release(reserved);
                            return Ok(None);
                        };
                        count
                    }
                });
            }
            pairs = pairs.saturating_add(counts[0]);
            if counts[0] == 0 {
                if kind == BoundJoinKind::Inner {
                    continue 'rows;
                }
                let worked_out = match &unpaired {
                    Some(counts) => counts,
                    None => unpaired.insert(unpaired_counts()?),
                };
                counts.clone_from(worked_out);
            }
            if grouped {
                let mut values = batch_row(&batch, row)?;
                for count in counts {
                    values.push(paired_count(count)?);
                }
                let bytes = estimated_row_payload_bytes(&values);
                if let Err(error) = memory.reserve(bytes) {
                    // The join passes these rows on and holds none.
                    if ahead.is_some() {
                        memory.release(reserved);
                        count_declined(read);
                        return Ok(None);
                    }
                    return Err(error);
                }
                reserved = reserved.saturating_add(bytes);
                rows.push(values);
                if rows.len() > max_side_rows() {
                    memory.release(reserved);
                    count_declined(read);
                    return Ok(None);
                }
            } else {
                for (total, count) in totals.iter_mut().zip(counts) {
                    *total = total.checked_add(count).ok_or(ExecError::NumericOverflow)?;
                }
            }
        }
    }
    crate::counters::count(|counters| {
        counters.join_pairs_counted = counters.join_pairs_counted.saturating_add(pairs);
    });
    let mut columns = if grouped {
        left_columns
    } else {
        rows.push(
            totals
                .into_iter()
                .map(paired_count)
                .collect::<Result<_, _>>()?,
        );
        Vec::new()
    };
    let first_count = columns.len();
    columns.extend((0..pairings.len()).map(count_column));
    let aggregates = aggregates
        .iter()
        .zip(slots)
        .map(|(aggregate, slot)| BoundAggregate {
            function: AggregateFunction::Sum,
            expr: Some(BoundExpr {
                data_type: Some(DataType::Int64),
                nullable: false,
                kind: BoundExprKind::Column(columns[first_count + slot].clone()),
            }),
            ..aggregate.clone()
        })
        .collect();
    Ok(Some(Counted {
        input: PullOperator::Rows {
            rows,
            cursor: 0,
            column_types: columns.iter().map(|column| column.data_type).collect(),
        },
        columns,
        aggregates,
        charged: reserved,
    }))
}

#[cfg(test)]
mod tests {
    use pintail_catalog::{
        CatalogSnapshot, DatabaseEntry, DatabaseId, TableEntry, TableId, TableStatistics,
    };
    use pintail_sql::{Binder, parse_statement};
    use pintail_store::{StoreOptions, TableStore};
    use pintail_types::{
        Column, DataType, KeyPart, PrimaryKey, StoredRow, TableSchema, Value as Stored,
    };

    use super::super::{MemoryTracker, PhysicalPlan, PhysicalPlanner, PullOperator};
    use crate::collation::Collation;
    use crate::{LogicalPlanner, Optimizer, SnapshotScanProvider, take_exec_counters};

    const ROWS: u64 = 6_000;
    const HELD_BEFORE: usize = 12_345;

    thread_local! {
        /// The rows a side may hold in this thread's tests.
        pub(super) static SIDE_ROWS: std::cell::Cell<Option<usize>> =
            const { std::cell::Cell::new(None) };
    }

    fn schema() -> TableSchema {
        TableSchema::new(
            1,
            vec![
                Column::new(1, "id", DataType::UInt64, false),
                Column::new(2, "pair", DataType::Int64, false),
                Column::new(3, "few", DataType::Int64, false),
                Column::new(4, "note", DataType::Utf8, false),
            ],
        )
        .expect("schema")
    }

    /// Runs `test` on `sql` planned over one table, its counted join's sides
    /// taken for `estimate` rows each: two rows of the table share a `pair`,
    /// 1,200 a `few`.
    fn with_plan<T>(
        sql: &str,
        estimate: u64,
        test: impl Fn(PhysicalPlan, &SnapshotScanProvider<'_>) -> T,
    ) -> T {
        with_provider(sql, estimate, false, test)
    }

    /// The same, over a table that may have a second `unique` key to keep:
    /// opening a scan of it reads its rows and charges for them.
    fn with_provider<T>(
        sql: &str,
        estimate: u64,
        unique: bool,
        test: impl Fn(PhysicalPlan, &SnapshotScanProvider<'_>) -> T,
    ) -> T {
        let directory = tempfile::tempdir().expect("directory");
        let options = StoreOptions {
            block_rows: 256,
            ..StoreOptions::default()
        };
        let mut table = TableStore::open(directory.path(), schema(), options).expect("table");
        let row = |id: u64| {
            let signed = i64::try_from(id).expect("small");
            StoredRow::new(
                PrimaryKey::new(vec![KeyPart::UInt64(id)]).expect("key"),
                vec![
                    Stored::UInt64(id),
                    Stored::Int64(signed / 2),
                    Stored::Int64(signed % 5),
                    Stored::Utf8(format!("note {id} {}", "x".repeat(100))),
                ],
                1,
                false,
            )
        };
        // The last thousand rows are still in memory.
        table
            .bulk_ingest_snapshot((0..ROWS - 1_000).map(row).collect())
            .expect("ingest");
        table
            .ingest((ROWS - 1_000..ROWS).map(row).collect())
            .expect("ingest");
        let snapshot = table.snapshot();
        let entry = TableEntry::new(
            TableId::new(1),
            "readings",
            schema(),
            TableStatistics::with_row_count(ROWS),
        )
        .expect("entry")
        .with_key_columns([1])
        .expect("key");
        let catalog =
            CatalogSnapshot::new([
                DatabaseEntry::new(DatabaseId::new(1), "app", [entry]).expect("database")
            ])
            .expect("catalog");
        let mut provider =
            SnapshotScanProvider::new([(DatabaseId::new(1), TableId::new(1), &snapshot)])
                .expect("provider");
        if unique {
            provider
                .enable_unique_visibility_policy(DatabaseId::new(1), TableId::new(1), vec![vec![4]])
                .expect("policy");
        }
        let bound = Binder::new(&catalog, Some("app"))
            .bind(&parse_statement(sql).expect("parse"))
            .unwrap_or_else(|error| panic!("bind {sql}: {error}"));
        let mut plan = PhysicalPlanner::plan(
            Optimizer::optimize(LogicalPlanner::plan(bound)),
            Collation::default(),
        )
        .expect("plan");
        let PhysicalPlan::HashAggregate { input, .. } = aggregate(&mut plan) else {
            unreachable!("an aggregate was found")
        };
        let PhysicalPlan::HashJoin {
            probe_estimate,
            build_estimate,
            ..
        } = &mut **input
        else {
            panic!("no hash join under the aggregate of {sql}")
        };
        (*probe_estimate, *build_estimate) = (Some(estimate), Some(estimate));
        test(plan, &provider)
    }

    fn aggregate(plan: &mut PhysicalPlan) -> &mut PhysicalPlan {
        match plan {
            PhysicalPlan::HashAggregate { .. } => plan,
            PhysicalPlan::Project { input, .. }
            | PhysicalPlan::Filter { input, .. }
            | PhysicalPlan::Sort { input, .. } => aggregate(input),
            other => panic!("no aggregate here: {other:?}"),
        }
    }

    /// Whether the aggregate's join is counted under `limit`, how many
    /// right rows a decline had taken, and what the query then holds;
    /// `None` when the attempt failed the statement for memory.
    fn attempt(sql: &str, estimate: u64, limit: usize) -> Option<(bool, u64, usize)> {
        with_plan(sql, estimate, |mut plan, provider| {
            let PhysicalPlan::HashAggregate {
                input,
                group_by,
                aggregates,
            } = aggregate(&mut plan)
            else {
                unreachable!("an aggregate was found")
            };
            let memory = MemoryTracker::new(limit);
            memory.reserve(HELD_BEFORE).expect("room");
            let _ = take_exec_counters();
            let counted = super::plan(
                input,
                group_by,
                aggregates,
                provider,
                &memory,
                Collation::default(),
            )
            .ok()?;
            let declined = take_exec_counters().counted_join_declined_rows;
            let was_counted = counted.is_ok();
            if let Err(Some(sides)) = counted {
                drained(sides, &memory);
            }
            Some((was_counted, declined, memory.used()))
        })
    }

    /// A side a count gave up reading, and one that is not read because the
    /// other is empty, give back all they hold, not only what the join knows
    /// they were charged.
    #[test]
    fn a_side_that_is_not_read_on_is_given_back() {
        const ROOMY: usize = 1 << 28;
        // Nothing is left to join the costly side to.
        let none = "(SELECT id, pair FROM readings WHERE note = 'none' GROUP BY id, pair)";
        let sql = format!(
            "SELECT a.id, COUNT(d.note) FROM {none} a LEFT JOIN {GROUPED_PAIRS} d \
             ON a.pair = d.pair GROUP BY a.id"
        );
        with_plan(&sql, ROWS, |mut plan, provider| {
            let PhysicalPlan::HashAggregate {
                input,
                group_by,
                aggregates,
            } = aggregate(&mut plan)
            else {
                unreachable!("an aggregate was found")
            };
            let memory = MemoryTracker::new(ROOMY);
            memory.reserve(HELD_BEFORE).expect("room");
            let collation = Collation::default();
            let Ok(Err(Some(sides))) =
                super::plan(input, group_by, aggregates, provider, &memory, collation)
            else {
                panic!("the sides are handed on")
            };
            assert!(memory.used() > HELD_BEFORE + 1_000_000, "{}", memory.used());
            let mut join = super::super::build_join_over(
                (**input).clone(),
                sides,
                provider,
                &memory,
                collation,
            )
            .expect("builds")
            .0;
            assert!(join.next_batch(&memory).expect("joins").is_none());
            join.release_reservations(&memory);
            // The scans of the side that was read, and no groups.
            assert!(memory.used() < HELD_BEFORE + 10_000, "{}", memory.used());
        });
        // A count that is made is done with both sides.
        with_plan(&beside(GROUPED, "few"), ROWS, |mut plan, provider| {
            let PhysicalPlan::HashAggregate {
                input,
                group_by,
                aggregates,
            } = aggregate(&mut plan)
            else {
                unreachable!("an aggregate was found")
            };
            let memory = MemoryTracker::new(ROOMY);
            memory.reserve(HELD_BEFORE).expect("room");
            let collation = Collation::default();
            let Ok(Ok(counted)) =
                super::plan(input, group_by, aggregates, provider, &memory, collation)
            else {
                panic!("the join is counted")
            };
            assert_eq!(memory.used(), HELD_BEFORE + counted.charged);
        });
    }

    /// The probe of a join that has nothing to join it to was read ahead of
    /// it, and is let go with its charge.
    #[test]
    fn a_probe_that_is_not_read_is_given_back() {
        let sql = "SELECT a.pair, COUNT(b.note) FROM readings a JOIN readings b \
                   ON a.pair = b.pair GROUP BY a.pair";
        with_plan(sql, ROWS, |mut plan, provider| {
            let PhysicalPlan::HashAggregate { input, .. } = aggregate(&mut plan) else {
                unreachable!("an aggregate was found")
            };
            let memory = MemoryTracker::new(1 << 28);
            let mut join = super::super::build_operator(
                (**input).clone(),
                provider,
                &memory,
                Collation::default(),
            )
            .expect("builds")
            .0;
            let PullOperator::HashJoin {
                left,
                right,
                probe_prefetch,
                ..
            } = &mut join
            else {
                panic!("a hash join")
            };
            *probe_prefetch = false;
            let before = memory.used();
            // More than a look at the probe takes.
            memory.reserve(100 * 54_321).expect("room");
            let batch = left.next_batch(&memory).expect("reads").expect("rows");
            let unread = std::mem::replace(&mut **left, PullOperator::Empty);
            **left = PullOperator::Replayed {
                batches: vec![(batch, 54_321); 100].into(),
                rest: Box::new(unread),
                held: 0,
            };
            right.discard(&memory);
            assert!(join.next_batch(&memory).expect("joins").is_none());
            assert!(memory.used() < before + 10_000, "{}", memory.used());
        });
    }

    /// What the join's sides keep charged once they are read to their ends
    /// and handed back, built from the plan and with no count tried.
    fn kept_by_the_sides(sql: &str) -> usize {
        with_plan(sql, ROWS, |mut plan, provider| {
            let PhysicalPlan::HashAggregate { input, .. } = aggregate(&mut plan) else {
                unreachable!("an aggregate was found")
            };
            let PhysicalPlan::HashJoin { left, right, .. } = &**input else {
                unreachable!("the sides are joined by a key")
            };
            let memory = MemoryTracker::new(1 << 28);
            for side in [left, right] {
                let mut side = super::super::build_operator(
                    (**side).clone(),
                    provider,
                    &memory,
                    Collation::default(),
                )
                .expect("builds")
                .0;
                while side.next_batch(&memory).expect("reads").is_some() {}
                side.release_reservations(&memory);
            }
            memory.used()
        })
    }

    /// Reads the sides a count left the join to their ends: every row of
    /// them is still there. Then they are released.
    fn drained(sides: super::BuiltSides, memory: &MemoryTracker) {
        assert_eq!(take_exec_counters().counted_join_sides_handed, 0, "taken");
        for (mut side, _) in [sides.left, sides.right] {
            let mut rows = 0;
            while let Some(batch) = side.next_batch(memory).expect("reads on") {
                rows += batch.visible_row_count() as u64;
            }
            assert!(rows == ROWS || rows == 2 * ROWS, "{rows}");
            side.release_reservations(memory);
        }
    }

    fn joined(counted: &str, key: &str) -> String {
        format!(
            "SELECT a.{key}, COUNT({counted}) FROM readings a LEFT JOIN readings b \
             ON a.{key} = b.{key} GROUP BY a.{key}"
        )
    }

    #[test]
    fn every_way_out_hands_back_what_the_scans_held() {
        const ROOMY: usize = 1 << 28;
        // Given up while the right side is still being read.
        let (counted, declined, used) =
            attempt(&joined("b.note", "pair"), ROWS, ROOMY).expect("runs");
        assert!(
            !counted && declined == super::EQUAL_CHECK_ROWS,
            "{declined}"
        );
        assert_eq!(used, HELD_BEFORE, "given up early");

        // Given up once it is read: a filter passed too few rows to look early.
        let filtered = "SELECT a.pair, COUNT(b.note) FROM readings a LEFT JOIN readings b \
                        ON a.pair = b.pair AND b.note LIKE '%note 59%' GROUP BY a.pair";
        let (counted, declined, used) = attempt(filtered, ROWS, ROOMY).expect("runs");
        assert!(!counted && (1..1_024).contains(&declined), "{declined}");
        assert_eq!(used, HELD_BEFORE, "given up at the end");

        // A counted expression that fails on a right row.
        let failing = joined("b.id * 18446744073709551615", "few");
        let (counted, declined, used) = attempt(&failing, ROWS, ROOMY).expect("runs");
        assert!(!counted && declined == 0, "{declined}");
        assert_eq!(used, HELD_BEFORE, "a failing expression");

        // Under a budget with room for a scan and not for reading beside
        // the index.
        let mut refused = 0;
        for limit in (1..=60).map(|step| step * 20_000) {
            if let Some((false, 0, used)) = attempt(&joined("b.note", "few"), ROWS, limit) {
                assert_eq!(used, HELD_BEFORE, "under {limit} bytes");
                refused += 1;
            }
        }
        assert!(refused > 0, "no budget refused the index");
    }

    /// A side of more rows than are worth holding leaves the join to its own
    /// path, whichever side it is, and gives back what was held of both.
    #[test]
    fn a_side_of_too_many_rows_is_not_counted() {
        const ROOMY: usize = 1 << 28;
        let rows = usize::try_from(ROWS).expect("small");
        let by_few = joined("b.note", "few");
        // The same join with a counted row for each left one.
        let by_id = "SELECT a.id, COUNT(b.note) FROM readings a LEFT JOIN readings b \
                        ON a.few = b.few GROUP BY a.id";
        for (sql, limit, counted) in [
            (by_few.as_str(), rows, true),
            (by_id, rows, true),
            // Six thousand left rows, and five keys on the right.
            (by_id, rows - 1, false),
            // The right side's five keys alone are too many.
            (by_id, 4, false),
        ] {
            SIDE_ROWS.set(Some(limit));
            let ended = attempt(sql, ROWS, ROOMY);
            SIDE_ROWS.set(None);
            let (was, declined, used) = ended.expect("runs");
            assert_eq!(was, counted, "{sql} of {limit} rows a side");
            assert_eq!(declined > 0, !counted, "{sql} of {limit} rows a side");
            if !counted {
                assert_eq!(used, HELD_BEFORE, "{sql} of {limit} rows a side");
            }
        }
    }

    const GROUPED: &str = "(SELECT few, id, MAX(note) AS note FROM readings GROUP BY few, id)";
    const GROUPED_PAIRS: &str =
        "(SELECT pair, id, MAX(note) AS note FROM readings GROUP BY pair, id)";
    const JOINED: &str =
        "(SELECT b.few, b.pair, c.note FROM readings b JOIN readings c ON c.pair = b.pair)";
    const ASKED: &str = "(SELECT few, pair, (SELECT MAX(c.note) FROM readings c \
                         JOIN readings e ON e.id = c.id WHERE c.pair = readings.pair) AS note FROM readings)";

    fn beside(side: &str, key: &str) -> String {
        format!(
            "SELECT a.{key}, COUNT(d.note) FROM readings a LEFT JOIN {side} d \
             ON a.{key} = d.{key} GROUP BY a.{key}"
        )
    }

    /// A side that is more than a scan is read for a count all the same,
    /// and what it held is given back but for what the statement keeps.
    #[test]
    fn a_costly_side_is_tried_and_given_back() {
        const ROOMY: usize = 1 << 28;
        for side in [GROUPED, JOINED, ASKED] {
            let sql = beside(side, "few");
            assert!(attempt(&sql, ROWS, ROOMY).expect("runs").0, "{sql}");
        }
        // Nothing certain is known of how many rows a join gives.
        for (side, read) in [(GROUPED_PAIRS, super::EQUAL_CHECK_ROWS), (JOINED, 2 * ROWS)] {
            let sql = beside(side, "pair");
            let (counted, declined, used) = attempt(&sql, ROWS, ROOMY).expect("runs");
            assert!(!counted && declined == read, "{sql}: {declined}");
            // As much as the sides keep charged when the join builds them.
            assert_eq!(used, HELD_BEFORE + kept_by_the_sides(&sql), "{sql}");
        }
        // The subquery's answers are still there, and still charged.
        let sql = beside(ASKED, "pair");
        let (counted, declined, used) = attempt(&sql, ROWS, ROOMY).expect("runs");
        assert!(!counted && declined == super::EQUAL_CHECK_ROWS, "{sql}");
        assert!(used > HELD_BEFORE + 100_000, "{sql}: {used}");
    }

    /// Where a costly side cannot be worth a count it is not built for one.
    #[test]
    fn a_costly_side_is_not_built_in_vain() {
        const ROOMY: usize = 1 << 28;
        // One row a key: it is grouped by the key.
        let grouped = "(SELECT few, MAX(note) AS note FROM readings GROUP BY few)";
        for (sql, estimate) in [
            (beside(grouped, "few"), ROWS),
            // Assigning a variable twice would show.
            (
                beside(
                    "(SELECT few, IF((@n := id) > 5, note, NULL) AS note FROM readings)",
                    "few",
                ),
                ROWS,
            ),
        ] {
            let tried = attempt(&sql, estimate, ROOMY).expect("runs");
            assert_eq!(tried, (false, 0, HELD_BEFORE), "{sql}");
        }
        // Text is grouped as it is written and joined as it compares, so one
        // group a key is not certain.
        let by_text = "(SELECT note, MAX(id) AS id FROM readings GROUP BY note)";
        let sql = format!(
            "SELECT a.pair, COUNT(d.id) FROM readings a LEFT JOIN {by_text} d \
             ON a.note = d.note GROUP BY a.pair"
        );
        let (counted, declined, _) = attempt(&sql, ROWS, ROOMY).expect("runs");
        assert!(!counted && declined > 0, "{sql}");
        // Given up once, it is not tried again; counted once, it is again.
        // One that groups by the right side is not built to find that out.
        let by_right = "SELECT d.few, COUNT(d.note) FROM readings a JOIN \
                        (SELECT few, id, MAX(note) AS note FROM readings GROUP BY few, id) d \
                        ON a.few = d.few GROUP BY d.few";
        for (sql, counted, declined, listed) in [
            (
                beside(GROUPED_PAIRS, "pair"),
                false,
                [super::EQUAL_CHECK_ROWS, 0],
                1,
            ),
            (beside(GROUPED, "few"), true, [0, 0], 0),
            (by_right.to_owned(), false, [0, 0], 0),
        ] {
            with_plan(&sql, ROWS, |mut plan, provider| {
                let PhysicalPlan::HashAggregate {
                    input,
                    group_by,
                    aggregates,
                } = aggregate(&mut plan)
                else {
                    unreachable!("an aggregate was found")
                };
                let memory = MemoryTracker::new(ROOMY);
                let _ = take_exec_counters();
                for declined in declined {
                    let answer = super::plan(
                        input,
                        group_by,
                        aggregates,
                        provider,
                        &memory,
                        Collation::default(),
                    );
                    assert_eq!(answer.expect("runs").is_ok(), counted, "{sql}");
                    assert_eq!(take_exec_counters().counted_join_declined_rows, declined);
                    assert_eq!(super::given_up(&memory).len(), listed, "{sql}");
                }
            });
        }
    }

    /// A left side that does not end within what may be held of it is let
    /// go and read again: every row is counted, and none twice.
    #[test]
    fn a_left_side_too_large_for_a_look_is_read_again() {
        let sql = "SELECT a.id, a.note, COUNT(b.id) FROM readings a LEFT JOIN readings b \
                   ON a.few = b.few GROUP BY a.id, a.note";
        for (limit, estimate, dropped) in [
            // Six thousand rows of over two hundred bytes each.
            (20 << 20, 100 * ROWS, 1),
            (1 << 28, 100 * ROWS, 0),
            // Too many for the keys to leave out much.
            (1 << 28, 3 * ROWS, 1),
        ] {
            with_plan(sql, estimate, |mut plan, provider| {
                let PhysicalPlan::HashAggregate {
                    input,
                    group_by,
                    aggregates,
                } = aggregate(&mut plan)
                else {
                    unreachable!("an aggregate was found")
                };
                let memory = MemoryTracker::new(limit);
                let _ = take_exec_counters();
                let mut counted = super::plan(
                    input,
                    group_by,
                    aggregates,
                    provider,
                    &memory,
                    Collation::default(),
                )
                .expect("runs")
                .unwrap_or_else(|_| panic!("not counted"));
                let looks = take_exec_counters().counted_join_looks_dropped;
                assert_eq!(looks, dropped, "under {limit} bytes, {estimate} rows");
                let id = counted
                    .columns
                    .iter()
                    .position(|column| column.name == "id");
                let mut ids = Vec::new();
                while let Some(batch) = counted.input.next_batch(&memory).expect("rows") {
                    let last = batch.columns().len() - 1;
                    for row in batch.selection().selected_rows() {
                        let value = |at: usize| batch.columns()[at].value_owned(row);
                        assert_eq!(value(last), Some(Stored::Int64((ROWS / 5).cast_signed())));
                        ids.push(match value(id.expect("grouped by it")) {
                            Some(Stored::UInt64(id)) => id,
                            other => panic!("no id: {other:?}"),
                        });
                    }
                }
                ids.sort_unstable();
                assert_eq!(ids, (0..ROWS).collect::<Vec<_>>());
            });
        }
    }

    /// A look scans little, for certain, or is not taken.
    #[test]
    fn a_look_is_taken_only_where_it_scans_little() {
        let scans = |left: &str, right: &str| {
            let sql = format!(
                "SELECT a.pair, COUNT(b.few) FROM {left} JOIN {right} ON a.pair = b.pair \
                 GROUP BY a.pair"
            );
            with_plan(&sql, 1, |mut plan, provider| {
                let PhysicalPlan::HashAggregate { input, .. } = aggregate(&mut plan) else {
                    unreachable!("an aggregate was found")
                };
                let PhysicalPlan::HashJoin { left, .. } = &**input else {
                    unreachable!("a hash join was found")
                };
                super::rows_scanned(left, provider).map(|scanned| (scanned.rows, scanned.fewer))
            })
        };
        let whole = "readings b";
        let of = |filter: &str| {
            let sql = format!("readings a JOIN readings b ON a.pair = b.pair WHERE {filter}");
            with_plan(
                &format!("SELECT a.pair, COUNT(b.few) FROM {sql} GROUP BY a.pair"),
                1,
                |mut plan, provider| {
                    let PhysicalPlan::HashAggregate { input, .. } = aggregate(&mut plan) else {
                        unreachable!("an aggregate was found")
                    };
                    let PhysicalPlan::HashJoin { left, right, .. } = &**input else {
                        unreachable!("a hash join was found")
                    };
                    let mut scans = [left, right].map(|side| {
                        let scanned = super::rows_scanned(side, provider).expect("a table");
                        (scanned.rows, scanned.fewer)
                    });
                    scans.sort_unstable();
                    scans
                },
            )
        };
        let all = (ROWS, false);
        assert_eq!(of("a.few = 1"), [all, all]);
        assert_eq!(of("a.note LIKE '%7%'"), [all, all]);
        assert_eq!(of("a.id = 7"), [(1, false), all]);
        // Bound as the integer it is written as.
        assert_eq!(of("a.id = '7'"), [(1, false), all]);
        // The rows of a run are read with those between its keys.
        assert_eq!(of("a.id IN (2, 8, 9) AND a.few = 1"), [(8, false), all]);
        assert_eq!(of("a.id IN (2, 5000)"), [(2, false), all]);
        // More runs than are read one at a time are read as one span.
        let scattered = |keys: u64| {
            let keys = (0..keys).map(|key| (300 * key).to_string());
            format!("a.id IN ({})", keys.collect::<Vec<_>>().join(", "))
        };
        assert_eq!(of(&scattered(64))[0], (64, false));
        assert_eq!(of(&scattered(65)), [all, all]);
        // The key is read, and how many rows that leaves is not known. A
        // double, or text read as one, stands for many large integers.
        for filter in [
            "a.id > 7",
            "a.id NOT IN (2, 8)",
            "a.id IN (2, -8)",
            "a.id = 7e0",
            "a.id IN (2, '8')",
            "(a.id = 7 OR a.few = 1)",
        ] {
            assert_eq!(of(filter), [all, (ROWS, true)], "{filter}");
        }
        // Nothing but a table under filters is looked at.
        let joined = "(SELECT c.pair FROM readings c JOIN readings d ON c.id = d.pair) a";
        let grouped = "(SELECT pair FROM readings GROUP BY pair) a";
        for left in [joined, grouped] {
            assert_eq!(scans(left, whole), None, "{left}");
        }
    }

    /// A provider that knows how many rows table 1 and any other hold.
    struct Sized(u64, u64);

    impl crate::ScanProvider for Sized {
        fn open_scan(
            &self,
            _: &super::Scan,
            _: usize,
        ) -> Result<Box<dyn crate::BatchStream>, super::ExecError> {
            unreachable!("nothing is read")
        }

        fn rows_at_most(&self, _: DatabaseId, table: TableId) -> Option<u64> {
            Some(if table == TableId::new(1) {
                self.0
            } else {
                self.1
            })
        }
    }

    /// A left table may be looked at up to a quarter of the right one's
    /// rows, and up to 65,536 whatever that has.
    #[test]
    fn a_large_left_table_is_not_looked_at() {
        let looks = |on: &str, left_rows: u64, right_rows: u64| {
            let sql = format!(
                "SELECT a.pair, COUNT(b.few) FROM readings a LEFT JOIN readings b \
                 ON a.pair = b.pair {on} GROUP BY a.pair"
            );
            with_plan(&sql, 1, |mut plan, _| {
                let PhysicalPlan::HashAggregate { input, .. } = aggregate(&mut plan) else {
                    unreachable!("an aggregate was found")
                };
                let PhysicalPlan::HashJoin { left, right, .. } = &mut **input else {
                    unreachable!("a hash join was found")
                };
                let mut table = &mut **right;
                while let PhysicalPlan::Filter { input, .. } | PhysicalPlan::Project { input, .. } =
                    table
                {
                    table = input;
                }
                let PhysicalPlan::Scan(scan) = table else {
                    unreachable!("a table was joined")
                };
                scan.table.table_id = TableId::new(2);
                super::may_look(left, right, &Sized(left_rows, right_rows))
            })
        };
        assert!(looks("", 65_536, 10));
        assert!(!looks("", 65_537, 10));
        assert!(!looks("", 65_537, 262_144));
        assert!(looks("", 1_000_000, 4_000_000));
        assert!(!looks("", 1_000_001, 4_000_000));
        // A filter on the right table's key can leave little of it to read.
        assert!(!looks("AND b.id > 7", 1_000_000, 4_000_000));
        assert!(!looks("AND b.id IN (1, 2)", 1_000_000, 4_000_000));
        assert!(looks("AND b.id > 7", 65_536, 4_000_000));
        // A few ids of the largest table.
        assert!(looks("WHERE a.id IN (2, 8)", 50_000_000, 10));
    }

    /// After a count as much is charged as where no look was taken, whether
    /// the look was kept or dropped. None is taken where opening a scan
    /// reads the table and charges for all of it.
    #[test]
    fn a_look_leaves_no_charge_behind() {
        // What is charged beside the counted rows, and the looks dropped.
        let charged = |key: &str, limit: usize, unique: bool| {
            let sql = format!(
                "SELECT a.id, a.note, COUNT(b.id) FROM readings a LEFT JOIN readings b \
                 ON a.few = {key} WHERE a.note + 0 >= 0 GROUP BY a.id, a.note"
            );
            with_provider(&sql, 100 * ROWS, unique, |mut plan, provider| {
                let PhysicalPlan::HashAggregate {
                    input,
                    group_by,
                    aggregates,
                } = aggregate(&mut plan)
                else {
                    unreachable!("an aggregate was found")
                };
                let memory = MemoryTracker::new(limit);
                let _ = crate::take_session_conversion_warnings();
                let _ = take_exec_counters();
                let counted = super::plan(
                    input,
                    group_by,
                    aggregates,
                    provider,
                    &memory,
                    Collation::default(),
                )
                .expect("runs")
                .unwrap_or_else(|_| panic!("not counted"));
                let super::PullOperator::Rows { rows, .. } = &counted.input else {
                    panic!("the counts are rows")
                };
                let bytes = rows
                    .iter()
                    .map(|row| super::estimated_row_payload_bytes(row))
                    .sum::<usize>();
                // Every note warns once, however often it was read.
                assert_eq!(crate::take_session_conversion_warnings().1, ROWS, "{sql}");
                (
                    memory.used().checked_sub(bytes),
                    take_exec_counters().counted_join_looks_dropped,
                )
            })
        };
        for unique in [false, true] {
            for (limit, dropped) in [(1 << 28, 0), (16 << 20, 1)] {
                let (without, none) = charged("b.few + 0", limit, unique);
                assert!(without.is_some() && none == 0);
                let dropped = if unique { 0 } else { dropped };
                assert_eq!(
                    charged("b.few", limit, unique),
                    (without, dropped),
                    "under {limit} bytes, unique: {unique}"
                );
            }
        }
    }

    /// A side read by being opened is not opened a second time beside what
    /// the other one holds: under any ceiling the statement ends as it does
    /// where its key allows no look.
    #[test]
    fn a_side_read_when_opened_is_opened_once() {
        // The unique text is read of the left side too, though not asked for.
        let sql = |key: &str| {
            format!(
                "SELECT a.id, COUNT(b.note) FROM readings a LEFT JOIN readings b \
                 ON a.few = {key} GROUP BY a.id"
            )
        };
        let outcome = |key: &str, limit: usize| {
            with_provider(&sql(key), 100 * ROWS, true, |mut plan, provider| {
                let PhysicalPlan::HashAggregate {
                    input,
                    group_by,
                    aggregates,
                } = aggregate(&mut plan)
                else {
                    unreachable!("an aggregate was found")
                };
                let memory = MemoryTracker::new(limit);
                let _ = take_exec_counters();
                let counted = super::plan(
                    input,
                    group_by,
                    aggregates,
                    provider,
                    &memory,
                    Collation::default(),
                );
                assert_eq!(take_exec_counters().counted_join_looks_dropped, 0);
                counted.map(|counted| counted.is_ok()).ok()
            })
        };
        let mut ends = std::collections::BTreeSet::new();
        for limit in (2..=40).map(|step| step * (512 << 10)) {
            let plain = outcome("b.few + 0", limit);
            assert_eq!(outcome("b.few", limit), plain, "under {limit} bytes");
            ends.insert(plain);
        }
        assert!(
            ends.contains(&None) && ends.contains(&Some(true)),
            "{ends:?}"
        );
    }

    /// The rows a filter turned away are not held with those it passed.
    #[test]
    fn a_look_holds_only_the_rows_that_pass() {
        let row = |id: u64, passing: u64, width: usize| {
            vec![
                Stored::UInt64(id),
                Stored::Int64(i64::from(id % 100 < passing)),
                Stored::Utf8("x".repeat(width)),
            ]
        };
        let memory = MemoryTracker::new(32 << 20);
        let mode = super::hash_join_key_mode(
            Some(DataType::UInt64),
            Some(DataType::UInt64),
            Collation::default(),
        )
        .expect("integers");
        let left = |rows: u64, passing: u64, width: usize| super::PullOperator::Filter {
            input: Box::new(super::PullOperator::Rows {
                rows: (0..rows).map(|id| row(id, passing, width)).collect(),
                cursor: 0,
                column_types: vec![DataType::UInt64, DataType::Int64, DataType::Utf8],
            }),
            predicate: super::CompiledExpr::Column(1),
            more: Vec::new(),
            storage: false,
        };
        let look = |mut left: super::PullOperator| {
            let used = memory.used();
            let key = super::CompiledExpr::Column(0);
            let looked = super::look(&mut left, &key, mode, 1, None, 0, &memory).expect("reads");
            let held = memory.used() - used;
            looked.map(|(_, keys)| (keys.len(), held))
        };
        // Four megabytes are read; forty rows of them are held.
        let (keys, held) = look(left(4_000, 1, 1_000)).expect("held");
        assert_eq!(keys, 40);
        assert!(held < 200_000, "{held}");
        assert!(look(left(4_000, 100, 1_000)).is_none());
        // Where most rows pass, the batch is held whole: three megabytes for
        // under two of rows.
        assert!(look(left(3_000, 55, 1_000)).is_none());
        // Of narrow rows the keys take the most.
        let (_, held) = look(left(7_000, 100, 0)).expect("held");
        assert!((1_000_000..=2 << 20).contains(&held), "{held}");
        assert!(look(left(13_000, 100, 0)).is_none());
    }

    /// Text of two collations is not read through one side's keys.
    #[test]
    fn keys_of_two_collations_are_not_read_through() {
        let sql = "SELECT a.pair, COUNT(b.few) FROM readings a LEFT JOIN readings b \
                   ON a.note = b.note GROUP BY a.pair";
        with_plan(sql, 1, |mut plan, _| {
            let PhysicalPlan::HashAggregate { input, .. } = aggregate(&mut plan) else {
                unreachable!("an aggregate was found")
            };
            let PhysicalPlan::HashJoin {
                left_key,
                right_key,
                ..
            } = &mut **input
            else {
                unreachable!("a hash join was found")
            };
            let mode = super::hash_join_key_mode(
                left_key.data_type,
                right_key.data_type,
                Collation::default(),
            )
            .expect("text");
            let pairing = super::Pairing::Equal {
                left: vec![(super::CompiledExpr::Column(0), mode)],
                right: vec![(super::CompiledExpr::Column(0), mode)],
                rows: 0,
                by_key: std::collections::HashMap::new(),
            };
            let through = |right_key: &super::BoundExpr, null_safe: bool| {
                super::read_through(&[(&*left_key, right_key, null_safe)], &pairing).is_some()
            };
            assert!(through(right_key, false));
            assert!(!through(right_key, true));
            let mut other = (*right_key).clone();
            let super::BoundExprKind::Column(column) = &mut other.kind else {
                panic!("a plain column")
            };
            column.collation = Some("utf8mb4_bin".to_owned());
            assert!(!through(&other, false));
        });
    }

    /// A row whose key is NULL pairs with nothing and is not one of those
    /// still to come, so the bound falls by it.
    #[test]
    fn rows_without_a_key_count_against_the_bound() {
        // Three hundred rows of five keys, and no key for the others.
        let sql = "SELECT a.few, COUNT(d.id) FROM readings a LEFT JOIN \
                   (SELECT id, IF(id % 20 = 0, id DIV 20 % 5, NULL) AS few FROM readings) d \
                   ON a.few = d.few GROUP BY a.few";
        let (counted, declined, _) = attempt(sql, ROWS, 1 << 28).expect("runs");
        assert!(!counted);
        assert_eq!(declined, 5 * super::EQUAL_CHECK_ROWS);
    }

    /// The warnings a statement had raised before its join was tried are its
    /// own, whichever way the attempt ends.
    #[test]
    fn earlier_warnings_are_kept() {
        for (key, counted) in [("pair", false), ("few", true)] {
            for side in ["readings", GROUPED, GROUPED_PAIRS] {
                if !side.contains(key) && side != "readings" {
                    continue;
                }
                let sql = format!(
                    "SELECT a.{key}, COUNT(d.note + 0) FROM readings a LEFT JOIN {side} d \
                     ON a.{key} = d.{key} GROUP BY a.{key}"
                );
                let _ = crate::take_session_conversion_warnings();
                let _ = crate::take_session_division_warnings();
                crate::execution::record_conversion_warning("earlier".to_owned());
                crate::execution::note_division_by_zero();
                assert_eq!(
                    attempt(&sql, ROWS, 1 << 28).expect("runs").0,
                    counted,
                    "{sql}"
                );
                let (messages, raised) = crate::take_session_conversion_warnings();
                assert_eq!(messages[0].message, "earlier", "{sql}");
                assert_eq!(raised, if counted { 1 + ROWS } else { 1 }, "{sql}");
                assert_eq!(messages.len() as u64, raised.min(1_024), "{sql}");
                assert_eq!(crate::take_session_division_warnings(), 1, "{sql}");
            }
        }
    }

    /// What is certain of a side: the rows its table holds.
    #[test]
    fn only_certain_rows_bound_a_side() {
        let bound = |filter: &str| {
            let sql = format!(
                "SELECT a.pair, COUNT(b.id) FROM readings a JOIN readings b ON a.pair = b.pair \
                 WHERE {filter} GROUP BY a.pair"
            );
            with_plan(&sql, 1, |mut plan, provider| {
                let PhysicalPlan::HashAggregate { input, .. } = aggregate(&mut plan) else {
                    unreachable!("an aggregate was found")
                };
                let PhysicalPlan::HashJoin { left, right, .. } = &**input else {
                    unreachable!("a hash join was found")
                };
                let mut bounds = [left, right].map(|side| super::rows_at_most(side, provider));
                bounds.sort_unstable();
                bounds.map(|rows| rows.expect("a scan"))
            })
        };
        assert_eq!(bound("a.few >= 0"), [ROWS, ROWS]);
        assert_eq!(bound("a.few = 1"), [ROWS, ROWS]);
        assert_eq!(bound("a.id = 7"), [ROWS, ROWS]);
    }
}
