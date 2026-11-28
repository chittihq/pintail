//! A filter's predicate answered as packed three-valued truth.
//!
//! Each node of an `AND`/`OR`/`NOT` tree over comparisons answers with two
//! bitmasks over the batch, one bit per row: the rows whose answer is TRUE,
//! and the rows whose answer is known (TRUE or FALSE). A row in neither is
//! NULL. Combining nodes is a handful of word operations, and the second
//! side of a connective is asked only about the rows the first left open:
//! `AND` asks its right side about the rows its left side did not make
//! FALSE, `OR` about the rows its left side did not make TRUE. A row passes
//! `WHERE` only where the root's answer is TRUE.
//!
//! The leaves are the comparisons the packed kernels already answer without
//! a warning or an error - a packed column against a constant - plus text
//! against a constant over any number of distinct values: the collation
//! compares each distinct text with the constant once, and every other row
//! reuses that answer by its view, so no row builds a value. Any other leaf
//! is the packed filter kernels' answer, which says only which rows are
//! TRUE; a `NOT` above such a leaf declines, because the complement of a
//! TRUE-only mask would keep the rows whose answer was NULL. A tree with a
//! leaf no kernel answers declines whole and the caller evaluates it the
//! way it did before.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use pintail_sql::{BinaryOp, UnaryOp};
use pintail_types::{DataType, Value};

use super::{
    CompiledExpr, compare_utf8_mysql, mirror_comparison, selection, typed_comparison_mask,
};
use crate::array::{StrColumn, StrView, ValidityMask};
use crate::batch::TypedValues;
use crate::collation::Collation;
use crate::{ExecError, RecordBatch, SelectionMask};

/// Distinct texts one comparison remembers its answer for. Past this the
/// remaining distinct texts are compared as they come, still without a
/// value per row.
const REMEMBERED_TEXTS: usize = 4096;

/// One node's answer over the rows it was asked about. Both masks hold no
/// row outside those.
struct Truth {
    truth: Vec<u64>,
    /// Rows whose answer is TRUE or FALSE; `None` when the leaf said only
    /// which rows are TRUE.
    known: Option<Vec<u64>>,
}

fn and_words(left: &[u64], right: &[u64]) -> Vec<u64> {
    left.iter()
        .zip(right)
        .map(|(left, right)| left & right)
        .collect()
}

fn and_not_words(left: &[u64], right: &[u64]) -> Vec<u64> {
    left.iter()
        .zip(right)
        .map(|(left, right)| left & !right)
        .collect()
}

/// The rows of `rows` where `validity` holds.
fn valid_words(rows: &[u64], validity: &ValidityMask) -> Vec<u64> {
    rows.iter()
        .enumerate()
        .map(|(index, word)| word & validity.word(index))
        .collect()
}

/// The rows of `rows` a leaf's TRUE mask keeps.
fn within(mask: SelectionMask, rows: &[u64]) -> Vec<u64> {
    let mut words = mask.into_words();
    for (word, row) in words.iter_mut().zip(rows) {
        *word &= row;
    }
    words
}

impl CompiledExpr {
    /// The rows of `batch`'s selection where this predicate is TRUE, from
    /// packed three-valued answers. `None` when some leaf has no packed
    /// kernel; the caller then evaluates the predicate as before.
    pub(crate) fn evaluate_truth_mask(
        &self,
        batch: &RecordBatch,
    ) -> Result<Option<SelectionMask>, ExecError> {
        let len = batch.row_count();
        let rows = batch.selection().clone().into_words();
        if rows.len() != len.div_ceil(64) {
            return Ok(None);
        }
        let Some(answer) = truth(self, batch, &rows)? else {
            return Ok(None);
        };
        crate::counters::count(|counters| {
            counters.filter_truth_batches = counters.filter_truth_batches.saturating_add(1);
        });
        Ok(Some(SelectionMask::from_words(len, answer.truth)))
    }
}

/// `expr`'s answer over the rows of `rows`.
fn truth(
    expr: &CompiledExpr,
    batch: &RecordBatch,
    rows: &[u64],
) -> Result<Option<Truth>, ExecError> {
    match expr {
        CompiledExpr::Binary {
            op: BinaryOp::And,
            left,
            right,
            ..
        } => conjunction(left, right, batch, rows),
        CompiledExpr::Binary {
            op: BinaryOp::Or,
            left,
            right,
            ..
        } => disjunction(left, right, batch, rows),
        CompiledExpr::Unary {
            op: UnaryOp::Not,
            expr,
            ..
        } => {
            let Some(inner) = truth(expr, batch, rows)? else {
                return Ok(None);
            };
            let Some(known) = inner.known else {
                return Ok(None);
            };
            Ok(Some(Truth {
                truth: and_not_words(&known, &inner.truth),
                known: Some(known),
            }))
        }
        CompiledExpr::Binary {
            op:
                op @ (BinaryOp::Equal
                | BinaryOp::NotEqual
                | BinaryOp::Less
                | BinaryOp::LessOrEqual
                | BinaryOp::Greater
                | BinaryOp::GreaterOrEqual),
            left,
            right,
            collation,
            ..
        } => {
            let leaf = match (left.as_ref(), right.as_ref()) {
                (CompiledExpr::Column(index), CompiledExpr::Literal(value)) => {
                    Some((*index, value, *op))
                }
                (CompiledExpr::Literal(value), CompiledExpr::Column(index)) => {
                    Some((*index, value, mirror_comparison(*op)))
                }
                _ => None,
            };
            if let Some((column, literal, op)) = leaf
                && let Some(answer) = column_truth(batch, column, op, literal, *collation, rows)
            {
                return Ok(Some(answer));
            }
            filter_leaf(expr, batch, rows)
        }
        _ => filter_leaf(expr, batch, rows),
    }
}

/// `left AND right` over the rows of `rows`.
fn conjunction(
    left: &CompiledExpr,
    right: &CompiledExpr,
    batch: &RecordBatch,
    rows: &[u64],
) -> Result<Option<Truth>, ExecError> {
    // A two-sided range on one column reads the column once.
    if let Some(mask) = selection::conjunction_range_mask(batch, left, right) {
        return Ok(Some(Truth {
            truth: within(mask, rows),
            known: None,
        }));
    }
    let Some(left) = truth(left, batch, rows)? else {
        return Ok(None);
    };
    let left_false = left
        .known
        .as_ref()
        .map(|known| and_not_words(known, &left.truth));
    // Rows the right side can still change: not FALSE on the left. Without
    // the left's FALSE rows, only its TRUE rows can end TRUE, and TRUE is
    // all such an answer reports.
    let open = match &left_false {
        Some(left_false) => and_not_words(rows, left_false),
        None => left.truth.clone(),
    };
    skipped(rows, &open);
    let Some(right) = truth(right, batch, &open)? else {
        return Ok(None);
    };
    let answer = and_words(&left.truth, &right.truth);
    // FALSE where either side is FALSE; the right side's FALSE rows all lie
    // in `open`.
    let known = match (left_false, &right.known) {
        (Some(left_false), Some(right_known)) => Some(
            answer
                .iter()
                .zip(&left_false)
                .zip(right_known.iter().zip(&right.truth))
                .map(|((answer, left_false), (known, truth))| {
                    answer | left_false | (known & !truth)
                })
                .collect(),
        ),
        _ => None,
    };
    Ok(Some(Truth {
        truth: answer,
        known,
    }))
}

/// `left OR right` over the rows of `rows`.
fn disjunction(
    left: &CompiledExpr,
    right: &CompiledExpr,
    batch: &RecordBatch,
    rows: &[u64],
) -> Result<Option<Truth>, ExecError> {
    let Some(left) = truth(left, batch, rows)? else {
        return Ok(None);
    };
    // Rows the right side can still change: not TRUE on the left.
    let open = and_not_words(rows, &left.truth);
    skipped(rows, &open);
    let Some(right) = truth(right, batch, &open)? else {
        return Ok(None);
    };
    let answer: Vec<u64> = left
        .truth
        .iter()
        .zip(&right.truth)
        .map(|(left, right)| left | right)
        .collect();
    // FALSE where both sides are FALSE.
    let known = match (&left.known, &right.known) {
        (Some(left_known), Some(right_known)) => Some(
            answer
                .iter()
                .zip(left_known.iter().zip(&left.truth))
                .zip(right_known.iter().zip(&right.truth))
                .map(|((answer, (left_known, left)), (right_known, right))| {
                    answer | ((left_known & !left) & (right_known & !right))
                })
                .collect(),
        ),
        _ => None,
    };
    Ok(Some(Truth {
        truth: answer,
        known,
    }))
}

/// A leaf the packed filter kernels answer, over the whole batch as they
/// always have: they may raise an error, and asking them about fewer rows
/// must not hide one.
fn filter_leaf(
    expr: &CompiledExpr,
    batch: &RecordBatch,
    rows: &[u64],
) -> Result<Option<Truth>, ExecError> {
    Ok(expr.evaluate_filter_mask(batch)?.map(|mask| Truth {
        truth: within(mask, rows),
        known: None,
    }))
}

/// Counts the rows a connective did not ask its second side about.
fn skipped(rows: &[u64], open: &[u64]) {
    let skipped: u32 = rows
        .iter()
        .zip(open)
        .map(|(rows, open)| (rows & !open).count_ones())
        .sum();
    if skipped > 0 {
        crate::counters::count(|counters| {
            counters.filter_truth_rows_skipped = counters
                .filter_truth_rows_skipped
                .saturating_add(u64::from(skipped));
        });
    }
}

/// `column op literal` over a packed column, with the rows where the column
/// is NULL unknown. A comparison of two non-NULL values is TRUE or FALSE.
fn column_truth(
    batch: &RecordBatch,
    column: usize,
    op: BinaryOp,
    literal: &Value,
    collation: Collation,
    rows: &[u64],
) -> Option<Truth> {
    if matches!(literal, Value::Null) {
        return None;
    }
    let vector = batch.column(column)?;
    let (typed, validity) = vector.typed()?;
    let known = valid_words(rows, validity);
    if rows.iter().all(|word| *word == 0) {
        return Some(Truth {
            truth: vec![0; rows.len()],
            known: Some(known),
        });
    }
    if let (TypedValues::Utf8(text), Value::Utf8(needle)) = (typed, literal)
        && vector.data_type() == DataType::Utf8
        && text.dictionary().is_none()
        && text.declared_enum_labels().is_none()
        && text.declared_set_members().is_none()
        && let Some(answer) = text_truth(text, &known, op, needle, collation)
    {
        return Some(Truth {
            truth: answer,
            known: Some(known),
        });
    }
    let mask = typed_comparison_mask(typed, validity, vector.data_type(), op, literal, collation)?;
    Some(Truth {
        truth: within(mask, &known),
        known: Some(known),
    })
}

/// Mixes a view's two words; the views of one column are the keys.
#[derive(Default)]
struct ViewHasher(u64);

impl Hasher for ViewHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = (self.0 ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }

    fn write_u64(&mut self, value: u64) {
        let mixed = (self.0 ^ value).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self.0 = mixed ^ (mixed >> 29);
    }
}

type ViewMap<K> = HashMap<K, bool, BuildHasherDefault<ViewHasher>>;

/// `text op needle` under `collation` for the rows of `rows`, every one of
/// them valid. Each distinct text is compared once: a short text's view
/// holds all of its bytes and is the key, a long one is keyed by its bytes.
fn text_truth(
    column: &StrColumn,
    rows: &[u64],
    op: BinaryOp,
    needle: &str,
    collation: Collation,
) -> Option<Vec<u64>> {
    // Bytes that are not UTF-8 decline: the comparison they reach then is
    // the one they reached before.
    let decide = |candidate: &[u8]| match std::str::from_utf8(candidate) {
        Ok(candidate) => Some({
            let ordering = compare_utf8_mysql(candidate, needle, collation);
            match op {
                BinaryOp::Equal => ordering == Ordering::Equal,
                BinaryOp::NotEqual => ordering != Ordering::Equal,
                BinaryOp::Less => ordering == Ordering::Less,
                BinaryOp::LessOrEqual => ordering != Ordering::Greater,
                BinaryOp::Greater => ordering == Ordering::Greater,
                _ => ordering != Ordering::Less,
            }
        }),
        Err(_) => None,
    };
    let views = column.views();
    let heap = column.heap();
    let mut short: ViewMap<(u64, u64)> = ViewMap::default();
    let mut long: ViewMap<&[u8]> = ViewMap::default();
    let mut answer = vec![0_u64; rows.len()];
    for (index, (word, out)) in rows.iter().zip(answer.iter_mut()).enumerate() {
        let mut pending = *word;
        while pending != 0 {
            let bit = pending.trailing_zeros();
            pending &= pending - 1;
            let view: &StrView = &views[index * 64 + bit as usize];
            let keep = if view.is_inline() {
                let key = view.hash_words();
                if let Some(keep) = short.get(&key) {
                    *keep
                } else {
                    let keep = view.with_bytes(heap, decide)?;
                    if short.len() < REMEMBERED_TEXTS {
                        short.insert(key, keep);
                    }
                    keep
                }
            } else {
                let bytes = view.long_bytes(heap);
                if let Some(keep) = long.get(bytes) {
                    *keep
                } else {
                    let keep = decide(bytes)?;
                    if long.len() < REMEMBERED_TEXTS {
                        long.insert(bytes, keep);
                    }
                    keep
                }
            };
            *out |= u64::from(keep) << bit;
        }
    }
    Some(answer)
}
