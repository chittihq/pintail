mod address;
mod json_table;
pub(crate) use json_table::JsonTableRows;
mod selection;
pub(crate) use selection::{SignedUnits, pair_column_ranges, signed_slice_range_mask};
mod spatial;
mod sql_backtrack;
mod sql_regex;
mod str_to_date;
mod temporal;
mod truth;
pub(crate) mod tuple_key;
mod vector;
pub(crate) use vector::SharedLanes;

use temporal::{
    TO_DAYS_EPOCH_OFFSET, convert_tz, mysql_yearweek, parse_mysql_datetime, timestamp_diff,
};
pub(crate) use temporal::{has_timestamp_offset, shift_temporal_value};

/// The instant, in microseconds since the epoch, of a date and time
/// written in `zone`; UTC without one. `None` for text that is no date.
pub(crate) fn zoned_text_micros(text: &str, zone: Option<&str>) -> Option<i64> {
    let utc = temporal::convert_tz(text, zone.unwrap_or("+00:00"), "+00:00")?;
    pintail_types::parse_datetime_micros(&utc)
}

use std::{cmp::Ordering, fmt::Write as _, sync::Arc};

use crate::collation::Collation;

use chrono::{Datelike, Local, NaiveDate, NaiveDateTime, TimeZone, Timelike, Utc};
use md5::{Digest as _, Md5};
use pintail_sql::{BinaryOp, BoundExpr, BoundExprKind, ScalarFunction, UnaryOp};
use pintail_sql::{DatePart, IntervalUnit};
use pintail_types::{DataType, Value, WideInt};

use crate::array::ValidityMask;
use crate::batch::TypedValues;
use crate::{ExecError, RecordBatch, SelectionMask};

const fn mirror_comparison(op: BinaryOp) -> BinaryOp {
    match op {
        BinaryOp::Less => BinaryOp::Greater,
        BinaryOp::LessOrEqual => BinaryOp::GreaterOrEqual,
        BinaryOp::Greater => BinaryOp::Less,
        BinaryOp::GreaterOrEqual => BinaryOp::LessOrEqual,
        other => other,
    }
}

/// Builds a selection mask from a packed-value comparison. `None` when the
/// literal's physical type doesn't match the column's packed type — mixed-type
/// comparisons keep the row-at-a-time semantics of `evaluate_comparison`.
#[allow(clippy::too_many_lines)]
fn typed_comparison_mask(
    typed: &TypedValues,
    validity: &ValidityMask,
    logical_type: DataType,
    op: BinaryOp,
    literal: &pintail_types::Value,
    collation: Collation,
) -> Option<SelectionMask> {
    fn fill<T: Copy + Sync>(
        values: &[T],
        validity: &ValidityMask,
        keep: impl Fn(T) -> bool + Sync,
    ) -> SelectionMask {
        selection::select_words(values, validity, keep)
    }
    fn ordered<T: Copy + PartialOrd + Sync>(
        values: &[T],
        validity: &ValidityMask,
        op: BinaryOp,
        literal: T,
    ) -> Option<SelectionMask> {
        Some(match op {
            BinaryOp::Equal => fill(values, validity, |v| v == literal),
            BinaryOp::NotEqual => fill(values, validity, |v| v != literal),
            BinaryOp::Less => fill(values, validity, |v| v < literal),
            BinaryOp::LessOrEqual => fill(values, validity, |v| v <= literal),
            BinaryOp::Greater => fill(values, validity, |v| v > literal),
            BinaryOp::GreaterOrEqual => fill(values, validity, |v| v >= literal),
            _ => return None,
        })
    }
    /// Every valid value stands in `relation` to the literal, so the answer
    /// is the same for all of them: keep every valid row or none.
    fn constant<T: Copy + Sync>(
        values: &[T],
        validity: &ValidityMask,
        op: BinaryOp,
        relation: Ordering,
    ) -> Option<SelectionMask> {
        let keep = match op {
            BinaryOp::Equal => false,
            BinaryOp::NotEqual => true,
            BinaryOp::Less | BinaryOp::LessOrEqual => relation == Ordering::Less,
            BinaryOp::Greater | BinaryOp::GreaterOrEqual => relation == Ordering::Greater,
            _ => return None,
        };
        Some(fill(values, validity, |_| keep))
    }
    use pintail_types::Value;
    match (typed, literal) {
        (TypedValues::Int64(values), Value::Int64(lit)) => {
            selection::select_i64(values, validity, op, *lit)
        }
        (TypedValues::UInt64(values), Value::UInt64(lit)) => ordered(values, validity, op, *lit),
        // A signed literal against an unsigned column, and the reverse. The
        // binder types a small integer literal as signed, so `id >= 1` on an
        // unsigned key left the packed path for the row path over every row
        // of a predicate that excluded nothing. A literal outside the
        // column's range compares the same way with every value.
        (TypedValues::UInt64(values), Value::Int64(lit)) => match u64::try_from(*lit) {
            Ok(lit) => ordered(values, validity, op, lit),
            Err(_) => constant(values, validity, op, Ordering::Greater),
        },
        (TypedValues::Int64(values), Value::UInt64(lit)) => match i64::try_from(*lit) {
            Ok(lit) => selection::select_i64(values, validity, op, lit),
            Err(_) => constant(values, validity, op, Ordering::Less),
        },
        (TypedValues::Float64(values), Value::Float64(lit)) => {
            ordered(values, validity, op, lit.get())
        }
        // Packed temporal units compare as integers when the literal is
        // canonical AND (for DateTime64) carries exactly the column's fsp
        // fraction digits — otherwise byte semantics could diverge from unit
        // semantics, so anything else falls back to the row path.
        (TypedValues::Temporal { units, .. }, Value::Utf8(text)) => {
            let literal = match logical_type {
                DataType::Date32 => crate::batch::parse_date_days(text),
                DataType::DateTime64 { fsp } => {
                    let expected_len = if fsp == 0 { 19 } else { 20 + usize::from(fsp) };
                    (text.len() == expected_len)
                        .then(|| crate::batch::parse_datetime_micros(text))
                        .flatten()
                }
                _ => None,
            }?;
            selection::select_i64(units, validity, op, literal)
        }
        // A TIME's text is neither fixed-width (the hours run to three
        // digits) nor ordered by its bytes once a sign leads it, so it
        // compares as signed microseconds. Only a literal already in the
        // column's canonical spelling takes this path; any other spelling
        // is the row path's to interpret.
        (TypedValues::Utf8(column), Value::Utf8(text))
            if matches!(logical_type, DataType::Time64 { .. }) =>
        {
            let fraction_digits = text.split_once('.').map_or(0, |(_, digits)| digits.len());
            let needle = pintail_types::parse_time_micros(text).filter(|micros| {
                u8::try_from(fraction_digits).is_ok_and(|fsp| {
                    fsp <= 6 && pintail_types::format_time_micros(*micros, fsp) == *text
                })
            })?;
            let views = column.views();
            let heap = column.heap();
            let mut mask = SelectionMask::none(views.len());
            for (row, view) in views.iter().enumerate() {
                if validity.is_valid(row) {
                    let cell = view.with_bytes(heap, |bytes| {
                        std::str::from_utf8(bytes)
                            .ok()
                            .and_then(pintail_types::parse_time_micros)
                    })?;
                    let relation = cell.cmp(&needle);
                    let keep = match op {
                        BinaryOp::Equal => relation == Ordering::Equal,
                        BinaryOp::NotEqual => relation != Ordering::Equal,
                        BinaryOp::Less => relation == Ordering::Less,
                        BinaryOp::LessOrEqual => relation != Ordering::Greater,
                        BinaryOp::Greater => relation == Ordering::Greater,
                        _ => relation != Ordering::Less,
                    };
                    if keep {
                        mask.set(row, true).expect("row within mask bounds");
                    }
                }
            }
            Some(mask)
        }
        // Dates and datetimes ride the Utf8 carrier in canonical fixed-width
        // form, where byte order IS chronological order and collation cannot
        // apply (digits, dashes, colons only) — byte-wise kernels are exact.
        (TypedValues::Utf8(column), Value::Utf8(text))
            if matches!(logical_type, DataType::Date32 | DataType::DateTime64 { .. }) =>
        {
            let needle = text.as_bytes();
            let views = column.views();
            let heap = column.heap();
            let mut mask = SelectionMask::none(views.len());
            for (row, view) in views.iter().enumerate() {
                if validity.is_valid(row) {
                    let keep = view.with_bytes(heap, |bytes| match op {
                        BinaryOp::Equal => bytes == needle,
                        BinaryOp::NotEqual => bytes != needle,
                        BinaryOp::Less => bytes < needle,
                        BinaryOp::LessOrEqual => bytes <= needle,
                        BinaryOp::Greater => bytes > needle,
                        _ => bytes >= needle,
                    });
                    if keep {
                        mask.set(row, true).expect("row within mask bounds");
                    }
                }
            }
            Some(mask)
        }
        // Collation-correct string equality over low-cardinality columns:
        // dedup the batch's distinct views byte-exactly, casefold each
        // distinct ONCE against the needle (the same compare_utf8_mysql the
        // row path uses), then match rows by 16-byte view comparison against
        // the matching distincts. Ordering comparisons and high-cardinality
        // batches fall back to the row path.
        // Ordering comparisons take the same per-distinct path over text;
        // a DECIMAL or JSON value on the text carrier does not order by
        // collation, so only plain text qualifies.
        (TypedValues::Utf8(column), Value::Utf8(text))
            if matches!(op, BinaryOp::Equal | BinaryOp::NotEqual)
                || (logical_type == DataType::Utf8
                    && matches!(
                        op,
                        BinaryOp::Less
                            | BinaryOp::LessOrEqual
                            | BinaryOp::Greater
                            | BinaryOp::GreaterOrEqual
                    )) =>
        {
            let keeps = |candidate: &[u8]| match std::str::from_utf8(candidate) {
                Ok(candidate) => {
                    let ordering = compare_utf8_mysql(candidate, text, collation);
                    match op {
                        BinaryOp::Equal => ordering == Ordering::Equal,
                        BinaryOp::NotEqual => ordering != Ordering::Equal,
                        BinaryOp::Less => ordering == Ordering::Less,
                        BinaryOp::LessOrEqual => ordering != Ordering::Greater,
                        BinaryOp::Greater => ordering == Ordering::Greater,
                        _ => ordering != Ordering::Less,
                    }
                }
                Err(_) => op == BinaryOp::NotEqual,
            };
            // Dictionary fast path: casefold each distinct value once,
            // then one code lookup per row (the Q2 profile spent ~25% of
            // the query in per-row view comparisons here).
            if let Some((codes, values)) = column.dictionary() {
                let matching: Vec<bool> =
                    values.iter().map(|value| keeps(value.as_bytes())).collect();
                return Some(selection::select_codes(codes, validity, &matching));
            }
            #[allow(clippy::items_after_statements)]
            const MAX_DISTINCT: usize = 16;
            let views = column.views();
            let heap = column.heap();
            let mut distinct: Vec<crate::array::StrView> = Vec::new();
            for (row, view) in views.iter().enumerate() {
                if !validity.is_valid(row) {
                    continue;
                }
                if !distinct.iter().any(|seen| seen.same_bytes(view, heap)) {
                    if distinct.len() >= MAX_DISTINCT {
                        return None;
                    }
                    distinct.push(*view);
                }
            }
            let decisions: Vec<(crate::array::StrView, bool)> = distinct
                .iter()
                .map(|view| (*view, view.with_bytes(heap, keeps)))
                .collect();
            let mut mask = SelectionMask::none(views.len());
            for (row, view) in views.iter().enumerate() {
                if validity.is_valid(row) {
                    let keep = decisions
                        .iter()
                        .find(|(seen, _)| seen.same_bytes(view, heap))
                        .is_some_and(|(_, keep)| *keep);
                    if keep {
                        mask.set(row, true).expect("row within mask bounds");
                    }
                }
            }
            Some(mask)
        }
        // Remaining Utf8 shapes (high cardinality, non-text carriers) fall
        // back to the collation-aware row path.
        _ => None,
    }
}

/// One side of an exact decimal comparison as a packed mask reads it.
enum DecimalSide<'batch> {
    /// A DECIMAL column held as 64-bit units: the units, the digits its
    /// type holds left of the point, its scale and its validity.
    Units(&'batch [i64], u8, u8, &'batch ValidityMask),
    /// A constant as units at a scale.
    Fixed(i128, u8),
}

/// `expr` as a side of an exact decimal comparison: a DECIMAL column held
/// as 64-bit units, an exact numeric constant, or either under a cast to a
/// DECIMAL type that holds every digit of it - the cast an equality gives
/// both sides to meet at one type, which changes no value. `None` for
/// anything else. A constant spelled as text counts only where the caller
/// knows it for a DECIMAL (`decimal_text`): bare text beside a comparison
/// operator may be a string, which compares by other rules.
fn decimal_side<'batch>(
    batch: &'batch RecordBatch,
    expr: &CompiledExpr,
    decimal_text: bool,
) -> Option<DecimalSide<'batch>> {
    match expr {
        CompiledExpr::Column(index) => {
            let column = batch.column(*index)?;
            let DataType::Decimal { precision, scale } = column.data_type() else {
                // A signed integer column is its own units at scale zero.
                let (TypedValues::Int64(values), validity) = column.typed()? else {
                    return None;
                };
                return (column.data_type().storage_type() == DataType::Int64)
                    .then_some(DecimalSide::Units(values, 19, 0, validity));
            };
            let (
                TypedValues::Decimal128 {
                    values: crate::batch::DecimalUnits::Narrow(units),
                    scale: held,
                    ..
                },
                validity,
            ) = column.typed()?
            else {
                return None;
            };
            (*held == scale).then_some(DecimalSide::Units(
                units,
                precision.saturating_sub(scale),
                scale,
                validity,
            ))
        }
        CompiledExpr::Literal(Value::Int64(value)) => {
            Some(DecimalSide::Fixed(i128::from(*value), 0))
        }
        CompiledExpr::Literal(Value::UInt64(value)) => {
            Some(DecimalSide::Fixed(i128::from(*value), 0))
        }
        CompiledExpr::Literal(value @ Value::Utf8(_)) if decimal_text => {
            decimal_units_of(value).map(|(units, scale)| DecimalSide::Fixed(units, scale))
        }
        CompiledExpr::Scalar {
            function: ScalarFunction::Cast(DataType::Decimal { precision, scale }),
            args,
            ..
        } => {
            let [inner] = args.as_slice() else {
                return None;
            };
            let inner = decimal_side(batch, inner, true)?;
            let room = precision.saturating_sub(*scale);
            let (digits, held) = match &inner {
                DecimalSide::Units(_, digits, held, _) => (u32::from(*digits), *held),
                DecimalSide::Fixed(units, held) => {
                    let whole = units.unsigned_abs() / 10_u128.checked_pow(u32::from(*held))?;
                    (whole.checked_ilog10().map_or(0, |log| log + 1), *held)
                }
            };
            (held <= *scale && digits <= u32::from(room)).then_some(inner)
        }
        _ => None,
    }
}

/// An exact decimal comparison of a DECIMAL column held as 64-bit units
/// with a constant, as one integer comparison over the units: the constant
/// at the column's scale is an integer of the same units. A constant with
/// digits past the column's scale equals no stored value and lies between
/// two neighbouring ones, so it orders as the lower of them does, strictly.
/// `None` for any other shape, which the general kernels answer.
///
/// A decimal literal with a fraction had no packed comparison: `amount >
/// 998.50` went through the kernel that builds an answer per row, or row by
/// row where that declined, tens of times the cost of the comparison.
fn packed_decimal_mask(
    batch: &RecordBatch,
    op: BinaryOp,
    left: &CompiledExpr,
    right: &CompiledExpr,
    decimal_text: bool,
) -> Option<SelectionMask> {
    let sides = (
        decimal_side(batch, left, decimal_text)?,
        decimal_side(batch, right, decimal_text)?,
    );
    let (units, scale, validity, fixed, fixed_scale, op) = match sides {
        (DecimalSide::Units(units, _, scale, validity), DecimalSide::Fixed(fixed, fixed_scale)) => {
            (units, scale, validity, fixed, fixed_scale, op)
        }
        (DecimalSide::Fixed(fixed, fixed_scale), DecimalSide::Units(units, _, scale, validity)) => {
            (
                units,
                scale,
                validity,
                fixed,
                fixed_scale,
                mirror_comparison(op),
            )
        }
        _ => return None,
    };
    let mask = if fixed_scale <= scale {
        let factor = 10_i128.checked_pow(u32::from(scale - fixed_scale))?;
        let literal = i64::try_from(fixed.checked_mul(factor)?).ok()?;
        selection::select_i64(units, validity, op, literal)?
    } else {
        let factor = 10_i128.checked_pow(u32::from(fixed_scale - scale))?;
        let below = i64::try_from(fixed.div_euclid(factor)).ok()?;
        if fixed.rem_euclid(factor) == 0 {
            selection::select_i64(units, validity, op, below)?
        } else {
            match op {
                BinaryOp::Equal => SelectionMask::none(units.len()),
                BinaryOp::Less | BinaryOp::LessOrEqual => {
                    selection::select_i64(units, validity, BinaryOp::LessOrEqual, below)?
                }
                BinaryOp::Greater | BinaryOp::GreaterOrEqual => {
                    selection::select_i64(units, validity, BinaryOp::Greater, below)?
                }
                _ => return None,
            }
        }
    };
    crate::counters::count(|counters| counters.decimal_masks_packed += 1);
    Some(mask)
}

/// `column IN (text literals)` over a text column, answered per distinct
/// value; `None` for any other shape.
/// `column BETWEEN lower AND upper` as a mask: the two packed comparisons
/// intersected. `None` where either declines.
fn between_mask(
    batch: &RecordBatch,
    args: &[CompiledExpr],
    collation: Collation,
) -> Result<Option<SelectionMask>, ExecError> {
    let (CompiledExpr::Literal(lower), CompiledExpr::Literal(upper)) = (&args[1], &args[2]) else {
        return Ok(None);
    };
    let reading;
    let vector = match &args[0] {
        CompiledExpr::Column(column) => {
            if let Some(mask) = selection::between_range_mask(batch, *column, lower, upper) {
                return Ok(Some(mask));
            }
            let Some(vector) = batch.column(*column) else {
                return Ok(None);
            };
            vector
        }
        other => {
            if let (Some(mut mask), Some(upper)) = (
                other.session_comparison_mask(batch, BinaryOp::GreaterOrEqual, lower),
                other.session_comparison_mask(batch, BinaryOp::LessOrEqual, upper),
            ) {
                mask.intersect(&upper)?;
                return Ok(Some(mask));
            }
            let Some(column) = session_reading(batch, other) else {
                return Ok(None);
            };
            reading = column;
            &reading
        }
    };
    let Some((typed, validity)) = vector.typed() else {
        return Ok(None);
    };
    let bound = |op, literal| {
        typed_comparison_mask(typed, validity, vector.data_type(), op, literal, collation)
    };
    let (Some(mut mask), Some(other)) = (
        bound(BinaryOp::GreaterOrEqual, lower),
        bound(BinaryOp::LessOrEqual, upper),
    ) else {
        return Ok(None);
    };
    mask.intersect(&other)?;
    Ok(Some(mask))
}

/// A source `TIMESTAMP` column read in the session's zone, as a packed
/// column a mask can compare: the reading of every row at once, where the
/// row path spells each row, converts the text and spells it again.
///
/// A fixed offset never reaches here - its filter is rewritten onto the
/// stored column - so this is the named zone's filter, which has no single
/// shift to be rewritten by. The reading is a `DATETIME` of the column's
/// own precision with canonical text, so the packed comparison holds it to
/// the same conditions as a stored column. `None` for any other
/// expression, and where the reading has no packed form or raised
/// anything.
fn session_reading(batch: &RecordBatch, expr: &CompiledExpr) -> Option<crate::ColumnVector> {
    let CompiledExpr::Scalar {
        function: ScalarFunction::SessionTimestamp,
        args,
        ..
    } = expr
    else {
        return None;
    };
    if !matches!(args.first(), Some(CompiledExpr::Column(_))) {
        return None;
    }
    expr.evaluate_vector_column_quietly(batch, None)
}

/// `reading op literal`, in either order, for a [`session_reading`].
fn session_reading_mask(
    batch: &RecordBatch,
    left: &CompiledExpr,
    right: &CompiledExpr,
    op: BinaryOp,
    collation: Collation,
) -> Option<SelectionMask> {
    let (reading, literal, op) = match (left, right) {
        (reading, CompiledExpr::Literal(value)) => (reading, value, op),
        (CompiledExpr::Literal(value), reading) => (reading, value, mirror_comparison(op)),
        _ => return None,
    };
    // Most rows of a table sit more than an offset away from the literal
    // and need no offset to be decided; the reading of every row is the
    // answer for what that leaves out (a NULL-laden or far-flung column).
    if let Some(mask) = reading.session_comparison_mask(batch, op, literal) {
        return Some(mask);
    }
    let vector = session_reading(batch, reading)?;
    let (typed, validity) = vector.typed()?;
    typed_comparison_mask(typed, validity, vector.data_type(), op, literal, collation)
}

fn literal_list_mask(
    batch: &RecordBatch,
    args: &[CompiledExpr],
    negated: bool,
    collation: Collation,
) -> Option<SelectionMask> {
    let CompiledExpr::Column(column) = &args[0] else {
        return None;
    };
    let vector = batch.column(*column)?;
    if vector.data_type() == DataType::Utf8 {
        let needles = args[1..]
            .iter()
            .map(|argument| match argument {
                CompiledExpr::Literal(Value::Utf8(needle)) => Some(needle.as_str()),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;
        let (TypedValues::Utf8(text), validity) = vector.typed()? else {
            return None;
        };
        return text_membership_mask(text, validity, &needles, negated, collation);
    }
    if let Some(mask) = temporal_membership_mask(vector, &args[1..], negated) {
        return Some(mask);
    }
    integer_membership_mask(vector, &args[1..], negated)
}

/// `column IN ('2024-01-15 10:00:00', ...)` over a packed temporal column.
///
/// The binder already rewrites every member into the column type's
/// canonical spelling, the same step a binary comparison gets, so the units
/// a member parses to are the instant it names. A member no strict parse
/// accepts, or one whose text is not the column's canonical width, declines
/// the batch - exactly the rule the single comparison uses.
fn temporal_membership_mask(
    vector: &crate::ColumnVector,
    list: &[CompiledExpr],
    negated: bool,
) -> Option<SelectionMask> {
    let logical = vector.data_type();
    let (TypedValues::Temporal { units, .. }, validity) = vector.typed()? else {
        return None;
    };
    let needles = list
        .iter()
        .map(|argument| {
            let CompiledExpr::Literal(Value::Utf8(text)) = argument else {
                return None;
            };
            match logical {
                DataType::Date32 => crate::batch::parse_date_days(text),
                DataType::DateTime64 { fsp } => {
                    let expected = if fsp == 0 { 19 } else { 20 + usize::from(fsp) };
                    (text.len() == expected)
                        .then(|| crate::batch::parse_datetime_micros(text))
                        .flatten()
                }
                _ => None,
            }
        })
        .collect::<Option<Vec<_>>>()?;
    let mut mask = SelectionMask::none(units.len());
    for (row, unit) in units.iter().enumerate() {
        // A NULL row answers NULL to `IN` and to `NOT IN` alike, and a NULL
        // answer drops the row either way.
        if validity.is_valid(row) && needles.contains(unit) != negated {
            mask.set(row, true).ok()?;
        }
    }
    Some(mask)
}

/// `column IN (1, 2, 3)` over a packed integer column, compared as `i128`
/// so a signed column and an unsigned literal meet without either
/// wrapping. `None` for any other column or a list holding anything but
/// integer literals - a NULL among them included, which would make the
/// answer NULL for rows the list does not hold.
fn integer_membership_mask(
    vector: &crate::ColumnVector,
    list: &[CompiledExpr],
    negated: bool,
) -> Option<SelectionMask> {
    let needles = list
        .iter()
        .map(|argument| match argument {
            CompiledExpr::Literal(Value::Int64(value)) => Some(i128::from(*value)),
            CompiledExpr::Literal(Value::UInt64(value)) => Some(i128::from(*value)),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    let (typed, validity) = vector.typed()?;
    let held: Box<dyn Fn(usize) -> i128> = match typed {
        TypedValues::Int64(values) => Box::new(|row| i128::from(values[row])),
        TypedValues::UInt64(values) => Box::new(|row| i128::from(values[row])),
        _ => return None,
    };
    let rows = vector.len();
    let mut mask = SelectionMask::none(rows);
    for row in 0..rows {
        // A NULL row answers NULL to `IN` and to `NOT IN` alike, and a
        // NULL answer drops the row either way.
        if validity.is_valid(row) && needles.contains(&held(row)) != negated {
            mask.set(row, true).ok()?;
        }
    }
    Some(mask)
}

/// `IN` over a dictionary-encoded text column: each distinct value is
/// tested against the literal list once, under the comparison's collation,
/// and rows take their code's answer. Rows that are NULL answer NULL, which
/// a filter drops either way.
fn text_membership_mask(
    column: &crate::array::StrColumn,
    validity: &ValidityMask,
    needles: &[&str],
    negated: bool,
    collation: Collation,
) -> Option<SelectionMask> {
    let (codes, values) = column.dictionary()?;
    let members: Vec<bool> = values
        .iter()
        .map(|value| {
            needles
                .iter()
                .any(|needle| compare_utf8_mysql(value, needle, collation) == Ordering::Equal)
                != negated
        })
        .collect();
    let mut mask = SelectionMask::none(codes.len());
    for (row, code) in codes.iter().enumerate() {
        if validity.is_valid(row) && members[usize::try_from(*code).expect("dict code fits usize")]
        {
            mask.set(row, true).expect("row within mask bounds");
        }
    }
    Some(mask)
}

#[derive(Clone)]
pub(crate) struct CompiledRegex {
    signature: String,
    program: Arc<sql_regex::Program>,
}

impl std::fmt::Debug for CompiledRegex {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CompiledRegex")
            .field("signature", &self.signature)
            .finish_non_exhaustive()
    }
}

impl PartialEq for CompiledRegex {
    fn eq(&self, other: &Self) -> bool {
        self.signature == other.signature
    }
}

impl Eq for CompiledRegex {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum CompiledExpr {
    PreparedIn {
        expr: Box<Self>,
        membership: pintail_sql::PreparedMembership,
        negated: bool,
    },

    Column(usize),
    Literal(Value),
    /// The text a multi-argument `COUNT(DISTINCT)` counts a row by, NULL
    /// when any component is (see [`tuple_key`]).
    TupleKey(Vec<tuple_key::TupleComponent>),
    Unary {
        op: UnaryOp,
        expr: Box<Self>,
        data_type: Option<DataType>,
        /// `MySQL`'s message should this node leave its type's range.
        overflow: Option<std::sync::Arc<str>>,
    },
    Binary {
        op: BinaryOp,
        left: Box<Self>,
        right: Box<Self>,
        data_type: Option<DataType>,
        /// The plan's collation, attached when the node was compiled.
        /// Comparison is the one operation here whose answer depends on it,
        /// and the node is the smallest thing that knows it needs one.
        collation: Collation,
        /// `MySQL`'s message should this node leave its type's range.
        overflow: Option<std::sync::Arc<str>>,
    },
    IsNull {
        expr: Box<Self>,
        negated: bool,
    },
    Scalar {
        function: ScalarFunction,
        args: Vec<Self>,
        argument_types: Vec<Option<DataType>>,
        literal_regex: Option<CompiledRegex>,
        /// Literal session zones are resolved once, including on the row path.
        session_zone: Option<temporal::ZoneReading>,
        variables: Option<pintail_sql::UserVariableWrites>,
        data_type: Option<DataType>,
        /// Needed by `IN`, which compares its needle against every element.
        collation: Collation,
        /// `MySQL`'s message should this node leave its type's range.
        overflow: Option<std::sync::Arc<str>>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DecimalRational {
    numerator: i128,
    denominator: i128,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DecimalChainValue {
    Null,
    Exact(DecimalRational),
}

impl DecimalRational {
    fn new(numerator: i128, denominator: i128) -> Result<Self, ExecError> {
        if denominator == 0 {
            return Err(ExecError::NumericOverflow);
        }
        let (numerator, denominator) = if denominator < 0 {
            (
                numerator.checked_neg().ok_or(ExecError::NumericOverflow)?,
                denominator
                    .checked_neg()
                    .ok_or(ExecError::NumericOverflow)?,
            )
        } else {
            (numerator, denominator)
        };
        if numerator == 0 {
            return Ok(Self {
                numerator: 0,
                denominator: 1,
            });
        }
        let divisor = decimal_gcd(numerator, denominator)?;
        Ok(Self {
            numerator: numerator / divisor,
            denominator: denominator / divisor,
        })
    }

    fn from_value(value: &Value) -> Result<Option<Self>, ExecError> {
        if let Value::DecimalAverage(quotient) = value {
            let factor = 10_i128
                .checked_pow(u32::from(quotient.scale))
                .ok_or(ExecError::NumericOverflow)?;
            let sum = Self::new(quotient.units, factor)?;
            let count = Self::new(i128::from(quotient.count), 1)?;
            return sum
                .divide(count)?
                .map(|exact| exact.truncated(quotient.scale.max(1).div_ceil(9).saturating_mul(9)))
                .transpose();
        }
        let Some((units, scale)) = decimal_units_of(value) else {
            return Ok(None);
        };
        let denominator = 10_i128
            .checked_pow(u32::from(scale))
            .ok_or(ExecError::NumericOverflow)?;
        Self::new(units, denominator).map(Some)
    }

    fn negated(self) -> Result<Self, ExecError> {
        Self::new(
            self.numerator
                .checked_neg()
                .ok_or(ExecError::NumericOverflow)?,
            self.denominator,
        )
    }

    fn add_sub(self, other: Self, subtract: bool) -> Result<Self, ExecError> {
        let shared = decimal_gcd(self.denominator, other.denominator)?;
        let left_factor = other.denominator / shared;
        let right_factor = self.denominator / shared;
        let left = self
            .numerator
            .checked_mul(left_factor)
            .ok_or(ExecError::NumericOverflow)?;
        let right = other
            .numerator
            .checked_mul(right_factor)
            .ok_or(ExecError::NumericOverflow)?;
        let numerator = if subtract {
            left.checked_sub(right)
        } else {
            left.checked_add(right)
        }
        .ok_or(ExecError::NumericOverflow)?;
        let denominator = right_factor
            .checked_mul(other.denominator)
            .ok_or(ExecError::NumericOverflow)?;
        Self::new(numerator, denominator)
    }

    fn multiply(self, other: Self) -> Result<Self, ExecError> {
        // Cross-cancel before multiplying. Decimal chains commonly contain
        // reciprocal factors, and multiplying first would overflow i128 even
        // when the reduced exact result fits comfortably.
        let left_cancel = decimal_gcd(self.numerator, other.denominator)?;
        let right_cancel = decimal_gcd(other.numerator, self.denominator)?;
        Self::new(
            (self.numerator / left_cancel)
                .checked_mul(other.numerator / right_cancel)
                .ok_or(ExecError::NumericOverflow)?,
            (self.denominator / right_cancel)
                .checked_mul(other.denominator / left_cancel)
                .ok_or(ExecError::NumericOverflow)?,
        )
    }

    fn divide(self, other: Self) -> Result<Option<Self>, ExecError> {
        if other.numerator == 0 {
            crate::execution::note_division_by_zero();
            return Ok(None);
        }
        let numerator_cancel = decimal_gcd(self.numerator, other.numerator)?;
        let denominator_cancel = decimal_gcd(other.denominator, self.denominator)?;
        Self::new(
            (self.numerator / numerator_cancel)
                .checked_mul(other.denominator / denominator_cancel)
                .ok_or(ExecError::NumericOverflow)?,
            (self.denominator / denominator_cancel)
                .checked_mul(other.numerator / numerator_cancel)
                .ok_or(ExecError::NumericOverflow)?,
        )
        .map(Some)
    }

    fn truncated(self, scale: u8) -> Result<Self, ExecError> {
        let factor = 10_i128
            .checked_pow(u32::from(scale))
            .ok_or(ExecError::NumericOverflow)?;
        // An already representable fraction needs no expansion. Multiplying
        // a wide exact value by unused trailing zeros can overflow otherwise.
        if factor % self.denominator == 0 {
            return Ok(self);
        }
        let cancel = decimal_gcd(factor, self.denominator)?;
        let numerator = self
            .numerator
            .checked_mul(factor / cancel)
            .ok_or(ExecError::NumericOverflow)?;
        let units = numerator
            .checked_div(self.denominator / cancel)
            .ok_or(ExecError::NumericOverflow)?;
        Self::new(units, factor)
    }

    fn rounded(self, scale: u8) -> Result<Value, ExecError> {
        Ok(Value::Utf8(pintail_types::format_decimal_scaled(
            self.rounded_units(scale)?,
            scale,
        )))
    }

    /// The value rounded half away from zero to `scale` digits, as units
    /// of `10^-scale`.
    fn rounded_units(self, scale: u8) -> Result<i128, ExecError> {
        let factor = 10_i128
            .checked_pow(u32::from(scale))
            .ok_or(ExecError::NumericOverflow)?;
        let cancel = decimal_gcd(factor, self.denominator)?;
        let numerator = self
            .numerator
            .checked_mul(factor / cancel)
            .ok_or(ExecError::NumericOverflow)?;
        let denominator = self.denominator / cancel;
        pintail_types::div_decimal_round_half_up(numerator, denominator)
            .ok_or(ExecError::NumericOverflow)
    }

    /// Materializes at the smallest scale that loses nothing, but never
    /// below `min_scale` — the consumer's render clamps assume the string
    /// carries at least the declared scale's digits, and `MySQL` pads a
    /// ROUND result to its scale (`ROUND(400/100, 2)` is `4.00`, not `4`).
    /// Chain results carry power-of-ten-compatible denominators — every
    /// division was truncated onto one — which the debug assert pins; the
    /// 30 cap is a genuine rounding boundary, not dead code, because a
    /// division declared near the scale cap word-aligns its internal
    /// digits past it (declared 28..=30 truncates onto 10^36).
    fn exact_value(self, min_scale: u8) -> Result<Value, ExecError> {
        debug_assert!(
            {
                let mut remainder = self.denominator;
                while remainder % 2 == 0 {
                    remainder /= 2;
                }
                while remainder % 5 == 0 {
                    remainder /= 5;
                }
                remainder == 1
            },
            "a chain denominator must divide a power of ten, got {}",
            self.denominator
        );
        let mut scale = min_scale.min(30);
        let mut factor = 10_i128
            .checked_pow(u32::from(scale))
            .ok_or(ExecError::NumericOverflow)?;
        while scale < 30 && factor % self.denominator != 0 {
            scale += 1;
            factor = factor.checked_mul(10).ok_or(ExecError::NumericOverflow)?;
        }
        self.rounded(scale)
    }
}

fn decimal_gcd(left: i128, right: i128) -> Result<i128, ExecError> {
    let mut left = left.unsigned_abs();
    let mut right = right.unsigned_abs();
    while right != 0 {
        (left, right) = (right, left % right);
    }
    i128::try_from(left.max(1)).map_err(|_| ExecError::NumericOverflow)
}

impl CompiledExpr {
    pub(crate) const fn column_index(&self) -> Option<usize> {
        match self {
            Self::Column(index) => Some(*index),
            _ => None,
        }
    }

    /// The column and scale of a DECIMAL column read as a double: the
    /// shape the binder gives a statistical aggregate's decimal argument.
    pub(crate) fn decimal_column_as_double(&self) -> Option<(usize, u8)> {
        let Self::Scalar {
            function: ScalarFunction::Cast(DataType::Float64),
            args,
            argument_types,
            ..
        } = self
        else {
            return None;
        };
        let [Self::Column(index)] = args.as_slice() else {
            return None;
        };
        match argument_types.first() {
            Some(Some(DataType::Decimal { scale, .. })) => Some((*index, *scale)),
            _ => None,
        }
    }

    pub(crate) fn evaluate_predicate_direct(
        &self,
        batch: &RecordBatch,
        row: usize,
    ) -> Result<Option<bool>, ExecError> {
        match self {
            Self::Binary {
                op: BinaryOp::And,
                left,
                right,
                ..
            } => Ok(left
                .evaluate_predicate_direct(batch, row)?
                .zip(right.evaluate_predicate_direct(batch, row)?)
                .map(|(left, right)| left && right)),
            Self::Binary {
                op: BinaryOp::Or,
                left,
                right,
                ..
            } => Ok(left
                .evaluate_predicate_direct(batch, row)?
                .zip(right.evaluate_predicate_direct(batch, row)?)
                .map(|(left, right)| left || right)),
            Self::Binary {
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
                let Some((left, right)) = left
                    .direct_value(batch, row)
                    .zip(right.direct_value(batch, row))
                else {
                    return Ok(None);
                };
                Ok(Some(predicate_truth(&evaluate_comparison(
                    *op, left, right, *collation,
                )?)?))
            }
            Self::Scalar {
                function: ScalarFunction::Between { negated },
                args,
                collation,
                ..
            } if args.len() == 3 => {
                let Some((value, lower, upper)) = args[0]
                    .direct_value(batch, row)
                    .zip(args[1].direct_value(batch, row))
                    .zip(args[2].direct_value(batch, row))
                    .map(|((value, lower), upper)| (value, lower, upper))
                else {
                    return Ok(None);
                };
                // Three-valued, as BETWEEN's two comparisons AND-ed: a NULL
                // bound leaves the other comparison able to decide, and NOT
                // of an unknown range stays unknown.
                let lower =
                    evaluate_comparison(BinaryOp::GreaterOrEqual, value, lower, *collation)?;
                let upper = evaluate_comparison(BinaryOp::LessOrEqual, value, upper, *collation)?;
                let range = evaluate_logic(BinaryOp::And, &lower, &upper)?;
                let result = match range {
                    Value::Boolean(in_range) => Value::Boolean(in_range != *negated),
                    unknown => unknown,
                };
                Ok(Some(predicate_truth(&result)?))
            }
            _ => Ok(None),
        }
    }

    fn direct_value<'a>(&'a self, batch: &'a RecordBatch, row: usize) -> Option<&'a Value> {
        match self {
            Self::Column(index) => batch.column(*index)?.value(row),
            Self::Literal(value) => Some(value),
            _ => None,
        }
    }

    /// The predicate over `batch` as a selection mask, evaluated by the
    /// batch kernels.
    ///
    /// [`Self::evaluate_filter_mask`] reads packed comparisons straight from
    /// their buffers and answers nothing else; this reaches the whole kernel
    /// tree, so a function of a column - `DATE(placed_at) = '2024-03-01'`,
    /// `UPPER(name) = 'A'`, an arithmetic or decimal comparison - is answered
    /// a batch at a time instead of row by row. A row survives only where
    /// the answer is TRUE, which is what [`predicate_truth`] decides for the
    /// row path; NULL and FALSE both drop it. `None` when no kernel answers
    /// the expression, and the caller falls to rows.
    pub(crate) fn evaluate_mask(&self, batch: &RecordBatch) -> Option<crate::SelectionMask> {
        mask_of(
            &self.evaluate_column(batch, Some(DataType::Boolean))?,
            batch,
        )
    }

    /// [`Self::evaluate_mask`] for a caller that must not let the answer
    /// change what gets reported.
    ///
    /// Two shapes need this. A pass that only decides which rows to read
    /// has its rows evaluated again by the operator that keeps them, so a
    /// warning counted here would be counted twice. A caller that decides
    /// rows one at a time may never reach them all - a semi join stops at
    /// a probe row's first match - so a warning counted here would be
    /// reported where the row path would have raised nothing.
    ///
    /// Both are answered the same way: a batch whose evaluation raises
    /// anything declines and goes to the row path, and a batch that raises
    /// nothing is the same either way.
    pub(crate) fn evaluate_quiet_mask(&self, batch: &RecordBatch) -> Option<crate::SelectionMask> {
        mask_of(
            &self.evaluate_vector_column_quietly(batch, Some(DataType::Boolean))?,
            batch,
        )
    }

    /// Batch-level typed evaluation for `column <cmp> literal` predicates
    /// (and AND conjunctions of them): one tight loop over packed values
    /// instead of a per-row `Value` walk. Returns `None` when the shape or
    /// physical types don't qualify — the caller falls back to row-at-a-time.
    pub(crate) fn evaluate_filter_mask(
        &self,
        batch: &RecordBatch,
    ) -> Result<Option<crate::SelectionMask>, ExecError> {
        match self {
            Self::Binary {
                op: BinaryOp::And,
                left,
                right,
                ..
            } => {
                // A two-sided range on one column reads the column once.
                if let Some(mask) = selection::conjunction_range_mask(batch, left, right) {
                    return Ok(Some(mask));
                }
                let (Some(mut mask), Some(other)) = (
                    left.evaluate_filter_mask(batch)?,
                    right.evaluate_filter_mask(batch)?,
                ) else {
                    return Ok(None);
                };
                mask.intersect(&other)?;
                Ok(Some(mask))
            }
            // A union matches three-valued `WHERE` semantics exactly: a row
            // survives where either side is TRUE, and NULL beside FALSE or
            // NULL drops, which is what the row path decides. `NOT` and a
            // negated `BETWEEN` are not maskable the same way - the
            // complement of a mask keeps the rows whose answer was NULL,
            // and `WHERE NOT NULL` drops them - so they stay absent, and
            // the rewrite folds a negated `BETWEEN` into a disjunction this
            // arm then covers.
            Self::Binary {
                op: BinaryOp::Or,
                left,
                right,
                ..
            } => {
                let (Some(mut mask), Some(other)) = (
                    left.evaluate_filter_mask(batch)?,
                    right.evaluate_filter_mask(batch)?,
                ) else {
                    return Ok(None);
                };
                mask.union(&other)?;
                Ok(Some(mask))
            }
            Self::Binary {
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
                let (column, literal, op) = match (left.as_ref(), right.as_ref()) {
                    (Self::Column(index), Self::Literal(value)) => (*index, value, *op),
                    (Self::Literal(value), Self::Column(index)) => {
                        (*index, value, mirror_comparison(*op))
                    }
                    _ => {
                        // An equality of exact decimals casts both sides to
                        // one type: a column and a constant under it.
                        if let Some(mask) = packed_decimal_mask(batch, *op, left, right, false) {
                            return Ok(Some(mask));
                        }
                        return Ok(session_reading_mask(batch, left, right, *op, *collation));
                    }
                };
                let Some(vector) = batch.column(column) else {
                    return Ok(None);
                };
                let Some((typed, validity)) = vector.typed() else {
                    return Ok(None);
                };
                Ok(typed_comparison_mask(
                    typed,
                    validity,
                    vector.data_type(),
                    op,
                    literal,
                    *collation,
                ))
            }
            Self::Scalar {
                function: ScalarFunction::DecimalComparison { op },
                args,
                ..
            } if args.len() == 2 => Ok(packed_decimal_mask(batch, *op, &args[0], &args[1], true)),
            Self::Scalar {
                function: ScalarFunction::Between { negated: false },
                args,
                collation,
                ..
            } if args.len() == 3 => between_mask(batch, args, *collation),
            Self::Scalar {
                function: ScalarFunction::InList { negated },
                args,
                collation,
                ..
            } if args.len() > 1 => Ok(literal_list_mask(batch, args, *negated, *collation)),
            _ => Ok(None),
        }
    }

    pub(crate) fn compile(
        expr: &BoundExpr,
        columns: &[pintail_sql::BoundColumn],
        collation: Collation,
    ) -> Result<Self, ExecError> {
        // Each part walks what is below it for its collation, which takes a
        // fraction of a millisecond in a very long expression.
        crate::execution::InterruptCounter::checked().steps(1_024)?;
        match &expr.kind {
            BoundExprKind::PreparedIn {
                expr,
                membership,
                negated,
            } => Ok(Self::PreparedIn {
                expr: Box::new(Self::compile(expr, columns, collation)?),
                membership: membership.clone(),
                negated: *negated,
            }),

            BoundExprKind::Window(_) => Err(ExecError::InvalidPhysicalPlan(
                "window expressions must be lowered before compilation",
            )),
            BoundExprKind::Column(column) => {
                // The relation name is part of the identity, not decoration.
                // A table joined twice under two aliases yields two inputs
                // whose database, table and column ids are all identical, so
                // matching on those alone resolved BOTH aliases to whichever
                // appeared first - `u2.name` silently returned `u1.name`.
                // No error, entirely plausible values, and wrong: reported
                // against a staging table where 605 of 4067 rows attributed
                // an activity to the wrong person.
                let index = columns
                    .iter()
                    .position(|candidate| {
                        candidate.database_id == column.database_id
                            && candidate.table_id == column.table_id
                            && candidate.column_id == column.column_id
                            && candidate
                                .relation_name
                                .eq_ignore_ascii_case(&column.relation_name)
                    })
                    .ok_or_else(|| ExecError::MissingColumn {
                        relation: column.relation_name.clone(),
                        column: column.name.clone(),
                    })?;
                Ok(Self::Column(index))
            }
            BoundExprKind::GroupKey(index) | BoundExprKind::Aggregate(index) => {
                Ok(Self::Column(*index))
            }
            BoundExprKind::Literal(value) => Ok(Self::Literal(value.clone())),
            BoundExprKind::Unary { op, expr: child } => Ok(Self::Unary {
                op: *op,
                expr: Box::new(Self::compile(child, columns, collation)?),
                data_type: expr.data_type,
                overflow: overflow_message(expr),
            }),
            // The node's OWN operands decide how it compares, not the plan.
            // A query may hold a general_ci join beside a 0900_ai_ci grouping;
            // each is internally consistent, and stamping one plan-wide
            // collation onto both would answer one of them under the other's
            // rules. `text_collation` yields None when the operands span two
            // collations - undecidable, and refused at bind time - so falling
            // back to the plan's is only ever reached where no text is read.
            BoundExprKind::Binary { op, left, right } => Ok(Self::Binary {
                op: *op,
                left: Box::new(Self::compile(left, columns, collation)?),
                right: Box::new(Self::compile(right, columns, collation)?),
                data_type: expr.data_type,
                collation: expr
                    .text_collation()
                    .and_then(Collation::from_mysql_name)
                    .unwrap_or(collation),
                overflow: overflow_message(expr),
            }),
            BoundExprKind::IsNull {
                expr: child,
                negated,
            } => Ok(Self::IsNull {
                expr: Box::new(Self::compile(child, columns, collation)?),
                negated: *negated,
            }),
            BoundExprKind::Scalar { function, args } => {
                let scalar_collation = expr
                    .text_collation()
                    .and_then(Collation::from_mysql_name)
                    .unwrap_or(collation);
                let literal_regex = compile_literal_regex(*function, args, scalar_collation)?;
                Ok(Self::Scalar {
                    function: *function,
                    argument_types: args.iter().map(|argument| argument.data_type).collect(),
                    args: args
                        .iter()
                        .map(|argument| Self::compile(argument, columns, collation))
                        .collect::<Result<Vec<_>, _>>()?,
                    literal_regex,
                    session_zone: if *function == ScalarFunction::SessionTimestamp {
                        match args.get(1).map(|argument| &argument.kind) {
                            Some(BoundExprKind::Literal(Value::Utf8(zone))) => {
                                temporal::ZoneReading::of(zone)
                            }
                            _ => None,
                        }
                    } else {
                        None
                    },
                    variables: pintail_sql::user_variable_writes(),
                    data_type: expr.data_type,
                    collation: scalar_collation,
                    overflow: overflow_message(expr),
                })
            }
            BoundExprKind::ScalarSubquery(_)
            | BoundExprKind::InSubquery { .. }
            | BoundExprKind::ExistsSubquery { .. } => Err(ExecError::InvalidPhysicalPlan(
                "unresolved subquery reached expression compilation",
            )),
        }
    }

    /// Whether evaluation can read or change a statement variable.
    pub(super) fn has_variable_effects(&self) -> bool {
        match self {
            Self::Scalar { function, args, .. } => {
                matches!(
                    function,
                    ScalarFunction::UserVariableRead | ScalarFunction::UserVariableAssign
                ) || args.iter().any(Self::has_variable_effects)
            }
            Self::Binary { left, right, .. } => {
                left.has_variable_effects() || right.has_variable_effects()
            }
            Self::Unary { expr, .. }
            | Self::IsNull { expr, .. }
            | Self::PreparedIn { expr, .. } => expr.has_variable_effects(),
            Self::TupleKey(components) => components
                .iter()
                .any(|component| component.expr.has_variable_effects()),
            Self::Column(_) | Self::Literal(_) => false,
        }
    }

    /// Whether this answers from its row alone: the same answer on any
    /// thread, at any time, in any order of rows. No volatile function, no
    /// reading of the clock, no statement variable read or assigned, and no
    /// prepared membership set. What a projection may evaluate on a worker,
    /// away from the query's own thread.
    pub(crate) fn answers_from_row_alone(&self) -> bool {
        match self {
            Self::Column(_) | Self::Literal(_) => true,
            Self::PreparedIn { .. } => false,
            Self::Unary { expr, .. } | Self::IsNull { expr, .. } => expr.answers_from_row_alone(),
            Self::Binary { left, right, .. } => {
                left.answers_from_row_alone() && right.answers_from_row_alone()
            }
            Self::TupleKey(components) => components
                .iter()
                .all(|component| component.expr.answers_from_row_alone()),
            Self::Scalar { function, args, .. } => {
                !matches!(
                    function,
                    ScalarFunction::Now
                        | ScalarFunction::UnixTimestamp
                        | ScalarFunction::CurrentDate
                        | ScalarFunction::Curtime
                        | ScalarFunction::UtcTimestamp
                        | ScalarFunction::UtcDate
                        | ScalarFunction::UtcTime
                        | ScalarFunction::Rand
                        | ScalarFunction::RandSeeded
                        | ScalarFunction::Uuid
                        | ScalarFunction::UuidShort
                        | ScalarFunction::UserVariableRead
                        | ScalarFunction::UserVariableAssign
                ) && args.iter().all(Self::answers_from_row_alone)
            }
        }
    }

    /// A stable textual identity for this expression, or `None` when it
    /// could evaluate differently on identical data (volatile functions).
    /// Column identity is projection-relative; the settled aggregate memo
    /// combines this with the scan's projected column ids.
    pub(crate) fn deterministic_signature(&self) -> Option<String> {
        let mut signature = String::new();
        self.write_signature(&mut signature)?;
        Some(signature)
    }

    /// Writes [`Self::deterministic_signature`] behind what is there: a text
    /// of its own for each part would copy all that is below it once more.
    fn write_signature(&self, signature: &mut String) -> Option<()> {
        match self {
            Self::PreparedIn { .. } => return None,
            Self::TupleKey(components) => {
                signature.push_str("t(");
                for component in components {
                    component.expr.write_signature(signature)?;
                    write!(
                        signature,
                        "{:?}{:?}{:?},",
                        component.data_type, component.units, component.weigh
                    )
                    .ok()?;
                }
                signature.push(')');
            }
            Self::Column(index) => write!(signature, "c{index}").ok()?,
            Self::Literal(value) => write!(signature, "l{value:?}").ok()?,
            Self::Unary {
                op,
                expr,
                data_type,
                overflow: _,
            } => {
                write!(signature, "u{op:?}(").ok()?;
                expr.write_signature(signature)?;
                write!(signature, "){data_type:?}").ok()?;
            }
            Self::Binary {
                op,
                left,
                right,
                data_type,
                collation,
                overflow: _,
            } => {
                write!(signature, "b{op:?}(").ok()?;
                left.write_signature(signature)?;
                signature.push(',');
                right.write_signature(signature)?;
                write!(signature, "){data_type:?}{collation:?}").ok()?;
            }
            Self::IsNull { expr, negated } => {
                write!(signature, "n{negated}(").ok()?;
                expr.write_signature(signature)?;
                signature.push(')');
            }
            Self::Scalar {
                function,
                args,
                argument_types,
                literal_regex: _,
                session_zone: _,
                variables: _,
                data_type,
                collation,
                overflow: _,
            } => {
                if matches!(
                    function,
                    ScalarFunction::Now
                        | ScalarFunction::UnixTimestamp
                        | ScalarFunction::CurrentDate
                        | ScalarFunction::Curtime
                        | ScalarFunction::UtcTimestamp
                        | ScalarFunction::UtcDate
                        | ScalarFunction::UtcTime
                        | ScalarFunction::Rand
                        | ScalarFunction::Pi
                        | ScalarFunction::RandSeeded
                        | ScalarFunction::Uuid
                        | ScalarFunction::UuidShort
                        | ScalarFunction::UserVariableRead
                        | ScalarFunction::UserVariableAssign
                ) {
                    return None;
                }
                write!(signature, "s{function:?}(").ok()?;
                for argument in args {
                    argument.write_signature(signature)?;
                    signature.push(',');
                }
                write!(signature, "){argument_types:?}{data_type:?}{collation:?}").ok()?;
            }
        }
        Some(())
    }

    #[allow(clippy::too_many_lines)] // one arm per expression node
    pub(crate) fn evaluate(&self, batch: &RecordBatch, row: usize) -> Result<Value, ExecError> {
        match self {
            Self::PreparedIn {
                expr,
                membership,
                negated,
            } => {
                let value = expr.evaluate(batch, row)?;
                let result = membership
                    .0
                    .lookup(&value)
                    .map_err(crate::execution::membership::execution_error)?;
                Ok(match result {
                    Value::Boolean(value) => Value::Boolean(value != *negated),
                    other => other,
                })
            }

            Self::Column(index) => batch
                .column(*index)
                .and_then(|column| column.value_owned(row))
                .ok_or(ExecError::InvalidBatch(
                    "compiled column index is outside the input batch",
                )),
            Self::Literal(value) => Ok(value.clone()),
            Self::TupleKey(components) => tuple_key::evaluate(components, batch, row),
            Self::Unary {
                op,
                expr,
                data_type,
                overflow,
            } => {
                let value = expr.evaluate(batch, row)?;
                evaluate_unary(*op, &value, *data_type)
                    .map_err(|error| out_of_range(error, overflow.as_ref()))
            }
            Self::Binary {
                op,
                left,
                right,
                data_type,
                collation,
                overflow,
            } => {
                if let Some(DataType::Decimal { scale, .. }) = data_type
                    && matches!(
                        op,
                        BinaryOp::Add | BinaryOp::Subtract | BinaryOp::Multiply | BinaryOp::Divide
                    )
                {
                    // The chain keeps MySQL's internal precision across nested
                    // decimal operators in i128 fractions. One that outgrows
                    // them is evaluated operator by operator instead, where
                    // each step widens past i128 as it needs to.
                    match self.evaluate_decimal_chain(batch, row) {
                        Ok(Some(DecimalChainValue::Null)) => return Ok(Value::Null),
                        Ok(Some(DecimalChainValue::Exact(value))) => match value.rounded(*scale) {
                            Err(ExecError::NumericOverflow) => {}
                            result => return result,
                        },
                        Ok(None) | Err(ExecError::NumericOverflow) => {}
                        Err(error) => return Err(error),
                    }
                }
                let operand = |expression: &Self| {
                    if (*op == BinaryOp::IntegerDivide
                        || matches!(data_type, Some(DataType::Float32 | DataType::Float64)))
                        && let Some(value) = expression.internal_decimal_value(batch, row)?
                    {
                        return Ok(value);
                    }
                    expression.evaluate(batch, row)
                };
                let left = operand(left)?;
                let right = operand(right)?;
                evaluate_binary(*op, &left, &right, *data_type, *collation)
                    .map_err(|error| out_of_range(error, overflow.as_ref()))
            }
            Self::IsNull { expr, negated } => {
                let is_null = matches!(expr.evaluate(batch, row)?, Value::Null);
                Ok(Value::Boolean(if *negated { !is_null } else { is_null }))
            }
            Self::Scalar {
                function,
                args,
                argument_types,
                literal_regex,
                session_zone,
                variables,
                data_type,
                collation,
                overflow,
            } => {
                if let Some(zone) = session_zone {
                    return zone.read_value(&args[0].evaluate(batch, row)?);
                }
                if matches!(
                    function,
                    ScalarFunction::UserVariableRead | ScalarFunction::UserVariableAssign
                ) {
                    let Some(variables) = variables else {
                        if *function == ScalarFunction::UserVariableRead {
                            return args[1].evaluate(batch, row);
                        }
                        return Err(ExecError::UnsupportedOperator(
                            "user variable assignment requires a connection",
                        ));
                    };
                    let Value::Utf8(name) = args[0].evaluate(batch, row)? else {
                        unreachable!("variable name literal")
                    };
                    if *function == ScalarFunction::UserVariableRead {
                        return variables.get(&name).map_or_else(
                            || args[1].evaluate(batch, row),
                            |value| {
                                // Reads keep the statement's original type category even
                                // when an earlier assignment changes the stored value.
                                // Decimal variables retain the newly assigned precision.
                                if matches!(data_type, None | Some(DataType::Decimal { .. })) {
                                    // A number or truth value assigned earlier
                                    // in the statement is read as the DECIMAL
                                    // it is typed as: DECIMAL values travel as
                                    // text.
                                    Ok(match (data_type, value) {
                                        (Some(DataType::Decimal { .. }), Value::Int64(number)) => {
                                            Value::Utf8(number.to_string())
                                        }
                                        (Some(DataType::Decimal { .. }), Value::UInt64(number)) => {
                                            Value::Utf8(number.to_string())
                                        }
                                        (Some(DataType::Decimal { .. }), Value::Boolean(flag)) => {
                                            Value::Utf8(u8::from(flag).to_string())
                                        }
                                        (
                                            Some(DataType::Decimal { .. }),
                                            Value::Float64(number),
                                        ) if number.get().is_finite() => {
                                            Value::Utf8(number.get().to_string())
                                        }
                                        (_, value) => value,
                                    })
                                } else {
                                    cast_scalar(&value, *data_type)
                                }
                            },
                        );
                    }
                    let value = args[1].evaluate(batch, row)?;
                    variables.set(name, value.clone(), argument_types[1]);
                    return Ok(value);
                }
                if let ScalarFunction::DatePart(part) = function
                    && let [argument] = args.as_slice()
                {
                    // Packed temporal units first: extracting from i64
                    // units never touches the column's lazy text (the
                    // 2026-08-02 phase-0 profile put ~half of Q5 in
                    // formatting 20M dates only to reparse them here).
                    if let Self::Column(index) = argument
                        && let Some(value) = evaluate_units_date_part(batch, *index, row, *part)
                    {
                        return value;
                    }
                    if let Some(value) = argument.direct_value(batch, row)
                        && let Some(value) = evaluate_direct_date_part(value, *part)
                    {
                        return value;
                    }
                }
                evaluate_scalar(
                    *function,
                    args,
                    argument_types,
                    literal_regex.as_ref(),
                    *data_type,
                    batch,
                    row,
                    *collation,
                )
                .map_err(|error| out_of_range(error, overflow.as_ref()))
            }
        }
    }

    /// Evaluates one exact-numeric arithmetic tree as a reduced rational and
    /// rounds only when the tree's result is materialized. `MySQL` exposes a
    /// DECIMAL scale for every division node but retains additional internal
    /// digits for enclosing arithmetic; formatting each child first loses
    /// those digits (`(14620/9432456)/(24250/9432456)` is the manual's
    /// canonical example).
    fn evaluate_decimal_chain(
        &self,
        batch: &RecordBatch,
        row: usize,
    ) -> Result<Option<DecimalChainValue>, ExecError> {
        match self {
            Self::Column(index) => {
                let value = batch
                    .column(*index)
                    .and_then(|column| column.value(row))
                    .ok_or(ExecError::InvalidBatch(
                        "compiled column index is outside the input batch",
                    ))?;
                if matches!(value, Value::Null) {
                    return Ok(Some(DecimalChainValue::Null));
                }
                Ok(DecimalRational::from_value(value)?.map(DecimalChainValue::Exact))
            }
            Self::Literal(Value::Null) => Ok(Some(DecimalChainValue::Null)),
            Self::Literal(value) => {
                Ok(DecimalRational::from_value(value)?.map(DecimalChainValue::Exact))
            }
            Self::Unary {
                op,
                expr,
                data_type: Some(DataType::Decimal { .. }),
                overflow: _,
            } if matches!(op, UnaryOp::Plus | UnaryOp::Minus) => {
                let Some(value) = expr.evaluate_decimal_chain(batch, row)? else {
                    return Ok(None);
                };
                match (op, value) {
                    (_, DecimalChainValue::Null) => Ok(Some(DecimalChainValue::Null)),
                    (UnaryOp::Plus, exact) => Ok(Some(exact)),
                    (UnaryOp::Minus, DecimalChainValue::Exact(exact)) => {
                        Ok(Some(DecimalChainValue::Exact(exact.negated()?)))
                    }
                    (UnaryOp::Not | UnaryOp::IntegerRead, _) => {
                        unreachable!("guard admits the sign operators only")
                    }
                }
            }
            Self::Binary {
                op,
                left,
                right,
                data_type: Some(DataType::Decimal { scale, .. }),
                collation: _,
                overflow: _,
            } if matches!(
                op,
                BinaryOp::Add | BinaryOp::Subtract | BinaryOp::Multiply | BinaryOp::Divide
            ) =>
            {
                let left = match left.evaluate_decimal_chain(batch, row)? {
                    Some(value) => value,
                    None => decimal_chain_boundary(&left.evaluate(batch, row)?)?,
                };
                let right = match right.evaluate_decimal_chain(batch, row)? {
                    Some(value) => value,
                    None => decimal_chain_boundary(&right.evaluate(batch, row)?)?,
                };
                let (DecimalChainValue::Exact(left), DecimalChainValue::Exact(right)) =
                    (left, right)
                else {
                    return Ok(Some(DecimalChainValue::Null));
                };
                let exact = match op {
                    BinaryOp::Add => Some(left.add_sub(right, false)?),
                    BinaryOp::Subtract => Some(left.add_sub(right, true)?),
                    BinaryOp::Multiply => Some(left.multiply(right)?),
                    BinaryOp::Divide => left
                        .divide(right)?
                        .map(|quotient| {
                            // MySQL's decimal library stores fractional digits in
                            // base-1e9 words. A division advertised at scale 4,
                            // for example, retains 9 truncated fractional digits
                            // for its parent; scales 10..=18 retain 18. The outer
                            // expression rounds from that bounded internal value.
                            let internal_scale = scale.max(&1).div_ceil(9).saturating_mul(9);
                            quotient.truncated(internal_scale)
                        })
                        .transpose()?,
                    _ => unreachable!("guard excludes non-decimal arithmetic"),
                };
                Ok(Some(
                    exact.map_or(DecimalChainValue::Null, DecimalChainValue::Exact),
                ))
            }
            _ => Ok(None),
        }
    }

    /// Materializes an exact-numeric arithmetic subtree at its full internal
    /// precision instead of its declared display scale. `MySQL`'s
    /// ROUND/TRUNCATE/CEILING/FLOOR consume a division's bounded internal
    /// digits — a scale-4 division carries 9 truncated fractional digits — so
    /// rounding the display value double-rounds: ROUND(28100/508, 2) is 55.31
    /// from 55.314960629, not 55.32 from the displayed 55.3150.
    fn internal_decimal_value(
        &self,
        batch: &RecordBatch,
        row: usize,
    ) -> Result<Option<Value>, ExecError> {
        // Materialized averages and computed subtrees retain hidden digits.
        // The declared scale floors the materialization so the consumer's render clamp still
        // sees every declared digit when the exact value needs fewer.
        let declared = match self {
            Self::Literal(Value::DecimalAverage(quotient)) => quotient.scale,
            Self::Column(index) => {
                match batch.column(*index).and_then(|column| column.value(row)) {
                    Some(Value::DecimalAverage(quotient)) => quotient.scale,
                    _ => return Ok(None),
                }
            }
            Self::Binary {
                data_type: Some(DataType::Decimal { scale, .. }),
                ..
            }
            | Self::Unary {
                data_type: Some(DataType::Decimal { scale, .. }),
                ..
            } => *scale,
            _ => return Ok(None),
        };
        match self.evaluate_decimal_chain(batch, row) {
            Ok(Some(DecimalChainValue::Null)) => Ok(Some(Value::Null)),
            Ok(Some(DecimalChainValue::Exact(exact))) => match exact.exact_value(declared) {
                Err(ExecError::NumericOverflow) => Ok(None),
                result => result.map(Some),
            },
            Ok(None) | Err(ExecError::NumericOverflow) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// [`Self::upper_bounds`] of an `If`, in a frame of its own: a `CASE` is
    /// a chain of them, each the last operand of the one before.
    fn if_upper_bounds(&self, batch: &RecordBatch, row: usize) -> (usize, usize) {
        let Self::Scalar {
            function: ScalarFunction::If,
            args,
            ..
        } = self
        else {
            return self.upper_bounds(batch, row);
        };
        let [condition, then, otherwise] = args.as_slice() else {
            return (usize::MAX, usize::MAX);
        };
        let (held, text) = otherwise.if_upper_bounds(batch, row);
        let (then_held, then_text) = then.upper_bounds(batch, row);
        let (condition_held, condition_text) = condition.upper_bounds(batch, row);
        let answer = within_packet_bound(ScalarFunction::If, then_text.max(text));
        let each = std::mem::size_of::<Value>() + std::mem::size_of::<String>();
        let held = [
            condition_held,
            condition_text,
            then_held,
            then_text,
            text,
            args.len().saturating_mul(each),
            answer,
        ]
        .into_iter()
        .fold(held, usize::saturating_add);
        (held, answer)
    }

    /// The working memory one row's evaluation takes at most.
    pub(crate) fn allocation_upper_bound(&self, batch: &RecordBatch, row: usize) -> usize {
        // Only a call needs the text of what it reads to know it.
        match self {
            Self::TupleKey(_) | Self::Scalar { .. } => self.upper_bounds(batch, row).0,
            _ => self.held_upper_bound(batch, row),
        }
    }

    /// [`Self::allocation_upper_bound`] of what is no call.
    fn held_upper_bound(&self, batch: &RecordBatch, row: usize) -> usize {
        // The text of a number an operation makes, where it is kept as text.
        let text = |data_type: &Option<DataType>| {
            if *data_type == Some(DataType::Utf8) {
                self.string_value_upper_bound(batch, row)
            } else {
                0
            }
        };
        match self {
            Self::Column(index) => batch
                .column(*index)
                .and_then(|column| column.scalar_heap_bytes(row))
                .unwrap_or(0),
            Self::Literal(value) => value.heap_bytes(),
            Self::Unary {
                expr, data_type, ..
            } => expr
                .allocation_upper_bound(batch, row)
                .saturating_add(text(data_type)),
            Self::Binary {
                left,
                right,
                data_type,
                ..
            } => left
                .allocation_upper_bound(batch, row)
                .saturating_add(right.allocation_upper_bound(batch, row))
                .saturating_add(text(data_type)),
            Self::IsNull { expr, .. } => expr.allocation_upper_bound(batch, row),
            Self::PreparedIn { expr, .. } => {
                expr.allocation_upper_bound(batch, row).saturating_mul(16)
            }
            Self::TupleKey(_) | Self::Scalar { .. } => 0,
        }
    }

    /// [`Self::allocation_upper_bound`] and [`Self::string_value_upper_bound`]
    /// in one walk. The memory a call takes depends on the text of its
    /// arguments: asked for apart, every level would walk all that is below
    /// it once more.
    pub(crate) fn upper_bounds(&self, batch: &RecordBatch, row: usize) -> (usize, usize) {
        #[cfg(test)]
        SIZED.with(|sized| sized.set(sized.get() + 1));
        match self {
            // Each component as a value, and the key that spells it. Only
            // text is as long as its row: a number or a calendar value has
            // one bound, which leaves the bound uniform over a batch.
            Self::TupleKey(components) => {
                components
                    .iter()
                    .fold((0_usize, 0_usize), |(held, text), component| {
                        let (more, longer) = if component.data_type == Some(DataType::Utf8) {
                            let (held, text) = component.expr.upper_bounds(batch, row);
                            (
                                held.saturating_mul(3)
                                    .saturating_add(tuple_key::SEGMENT_BYTES),
                                text.saturating_mul(2)
                                    .saturating_add(tuple_key::SEGMENT_BYTES),
                            )
                        } else {
                            (tuple_key::SEGMENT_BYTES * 3, tuple_key::SEGMENT_BYTES)
                        };
                        (held.saturating_add(more), text.saturating_add(longer))
                    })
            }
            Self::Scalar {
                function: ScalarFunction::If,
                args,
                ..
            } if args.len() == 3 => self.if_upper_bounds(batch, row),
            Self::Scalar { .. } => self.call_upper_bounds(batch, row),
            // The text of these is read off themselves.
            _ => (
                self.held_upper_bound(batch, row),
                self.string_value_upper_bound(batch, row),
            ),
        }
    }

    /// [`Self::upper_bounds`] of a call. Each argument is asked once.
    #[allow(clippy::too_many_lines)] // a flat per-function bound table reads best unsplit
    fn call_upper_bounds(&self, batch: &RecordBatch, row: usize) -> (usize, usize) {
        let Self::Scalar {
            function,
            args,
            literal_regex,
            ..
        } = self
        else {
            return (0, 0);
        };
        // No function asks for the text of an argument past the fourth
        // alone.
        let mut texts = [0_usize; 4];
        let mut string_arguments = 0_usize;
        let mut longest = 0_usize;
        let mut argument_memory = args
            .len()
            .saturating_mul(std::mem::size_of::<Value>() + std::mem::size_of::<String>());
        for (index, argument) in args.iter().enumerate() {
            let (held, text) = argument.upper_bounds(batch, row);
            if let Some(slot) = texts.get_mut(index) {
                *slot = text;
            }
            string_arguments = string_arguments.saturating_add(text);
            longest = longest.max(text);
            argument_memory = argument_memory.saturating_add(held);
        }
        argument_memory = argument_memory.saturating_add(string_arguments);
        let text = self.call_text_upper_bound(batch, row, texts[0], |of| match of {
            TextOf::Argument(index) => texts.get(index).copied().unwrap_or(0),
            TextOf::All => string_arguments,
            TextOf::Longest => longest,
        });
        let first = texts[0];
        let output = match function {
                    ScalarFunction::EncodedCase { .. } | ScalarFunction::TextCharset(_, _) | ScalarFunction::RawText(_, _) | ScalarFunction::DecodeText(_) | ScalarFunction::CoerceText(_) | ScalarFunction::EncodeText(_) => first.saturating_mul(8),
                    ScalarFunction::PadTextBytes(_) => first.saturating_mul(2).saturating_add(4),
                    ScalarFunction::Concat | ScalarFunction::ConcatWs => string_arguments,
                    ScalarFunction::Substring
                    | ScalarFunction::Trim
                    | ScalarFunction::Collate { .. }
                    | ScalarFunction::PlainText
                    | ScalarFunction::JsonText
                    | ScalarFunction::JsonSortKey
                    | ScalarFunction::TrimPattern { .. }
                    | ScalarFunction::Left
                    | ScalarFunction::Right
                    | ScalarFunction::NullIf
                    | ScalarFunction::Utf8Prefix
                    | ScalarFunction::WidePrefix(_)
                    | ScalarFunction::BitNot
                    | ScalarFunction::Reverse
                    | ScalarFunction::Unhex
                    | ScalarFunction::FromBase64
                    | ScalarFunction::RegexpSubstr
                    | ScalarFunction::JsonUnquote
                    | ScalarFunction::JsonRemove
                    // JSON_KEYS is bounded by the document it reads.
                    | ScalarFunction::JsonKeys
                    // JSON_SEARCH renders paths, JSON_VALUE a member: both
                    // are bounded by the document they read.
                    | ScalarFunction::JsonSearch
                    | ScalarFunction::JsonValue
                    | ScalarFunction::SubstringIndex
                    | ScalarFunction::Cast(DataType::Utf8 | DataType::Binary) => first,
                    ScalarFunction::Cast(DataType::Json) => first.saturating_mul(2).max(128),
                    // Numeric and temporal casts can expand compact input
                    // (`'12'` -> `00:00:12`, scaled DECIMAL, and so on).
                    ScalarFunction::Cast(_) | ScalarFunction::DeclaredCast { .. } | ScalarFunction::NormalizeTimestampOffset | ScalarFunction::CalendarBound { .. } => first.max(128),
                    // Member text plus quotes, separators and braces per
                    // argument.
                    ScalarFunction::JsonObject
                    | ScalarFunction::JsonArray
                    // Modification results hold the document plus every
                    // inserted value and separators; a merge holds both docs.
                    | ScalarFunction::JsonModify { .. }
                    | ScalarFunction::JsonArrayModify { .. }
                    | ScalarFunction::JsonMergePreserve
                    | ScalarFunction::JsonMergePatch => string_arguments
                        .saturating_add(args.len().saturating_mul(8).saturating_add(2)),
                    ScalarFunction::JsonQuote => first.saturating_mul(2).saturating_add(2),
                    ScalarFunction::JsonColumnValue { .. } => first.max(24),
                    // Pretty-printing adds an indent per nesting level.
                    ScalarFunction::JsonPretty => first.saturating_mul(8).saturating_add(64),
                    ScalarFunction::JsonExtract { .. } => first
                        .saturating_mul(args.len().saturating_sub(1))
                        .saturating_add(args.len().saturating_mul(2)),
                    // JSON_TYPE returns one of a handful of fixed names.
                    ScalarFunction::JsonType => 16,
                    ScalarFunction::JsonBoolean => 5,
                    ScalarFunction::JsonDepth
                    | ScalarFunction::JsonOverlaps
                    | ScalarFunction::JsonMemberOf | ScalarFunction::FloatString => 24,
                    // Geometry text runs to about three characters per stored byte.
                    ScalarFunction::Spatial(_) => first.saturating_mul(4).saturating_add(64),
                    ScalarFunction::FixedFloatString(_) => 342,
                    ScalarFunction::Lower | ScalarFunction::Upper => first.saturating_mul(12),
                    ScalarFunction::Soundex => first.saturating_add(4),
                    // Three bytes a character is the widest weight; a padded
                    // result is as wide as its declared length.
                    ScalarFunction::WeightString { characters, bytes, .. } => first
                        .max(characters.map_or(0, |characters| characters.get() as usize))
                        .saturating_mul(3)
                        .max(bytes.map_or(0, |bytes| bytes.get() as usize)),
                    ScalarFunction::Locate | ScalarFunction::Instr => string_arguments.saturating_mul(32).saturating_add(8),
                    ScalarFunction::Replace => replace_upper_bound(first, &args[1], texts[2]),
                    ScalarFunction::RegexpReplace => {
                        first.saturating_add(first.saturating_add(1).saturating_mul(texts[2]))
                    }
                    ScalarFunction::If => texts[1].max(texts[2]),
                    ScalarFunction::Coalesce | ScalarFunction::Elt => longest,
                    ScalarFunction::Now
                    | ScalarFunction::CurrentDate
                    | ScalarFunction::Date
                    | ScalarFunction::Time
                    | ScalarFunction::DateInterval { .. }
                    | ScalarFunction::FromUnixTime
                    | ScalarFunction::Abs { .. }
                    | ScalarFunction::Greatest { .. }
                    | ScalarFunction::Least { .. }
                    | ScalarFunction::Format
                    | ScalarFunction::DayName
                    | ScalarFunction::MonthName
                    | ScalarFunction::LastDay
                    | ScalarFunction::FromDays
                    | ScalarFunction::SecToTime
                    | ScalarFunction::AddTime
                    | ScalarFunction::SubTime
                    | ScalarFunction::TimeDiff
                    | ScalarFunction::MakeDate
                    | ScalarFunction::Curtime
                    | ScalarFunction::UtcTimestamp
                    | ScalarFunction::UtcDate
                    | ScalarFunction::UtcTime
                    | ScalarFunction::StrToDate
                    | ScalarFunction::ConvertTz
                    | ScalarFunction::SessionTimestamp
                    | ScalarFunction::Char
                    | ScalarFunction::Rand
                    | ScalarFunction::Pi
                    | ScalarFunction::IntervalQuantity(_)
                    | ScalarFunction::RandSeeded
                    // CONV and MAKETIME render short fixed-width strings,
                    // as do BIN (64 digits at most), OCT and the INET forms.
                    | ScalarFunction::Conv
                    | ScalarFunction::Bin
                    | ScalarFunction::Oct
                    | ScalarFunction::BitCount
                    | ScalarFunction::Crc32
                    | ScalarFunction::InetAton
                    | ScalarFunction::InetNtoa
                    | ScalarFunction::Inet6Aton
                    | ScalarFunction::Inet6Ntoa
                    | ScalarFunction::IsIpv4
                    | ScalarFunction::IsIpv6
                    | ScalarFunction::IsIpv4Compat
                    | ScalarFunction::IsIpv4Mapped
                    | ScalarFunction::IsUuid
                    | ScalarFunction::UuidToBin
                    | ScalarFunction::BinToUuid
                    | ScalarFunction::MakeTime => 64,
                    ScalarFunction::BitBytes(_) => 8,
                    ScalarFunction::DateFormat | ScalarFunction::TimeFormat => {
                        texts[1].saturating_mul(64)
                    }
                    ScalarFunction::Like { .. } => first.saturating_add(texts[1]).saturating_mul(12),
                    ScalarFunction::Length
                    | ScalarFunction::CharLength
                    | ScalarFunction::DecimalComparison { .. }
                    | ScalarFunction::JsonColumnCompare { .. }
                    | ScalarFunction::JsonColumnBetween
                    | ScalarFunction::FixedFloatComparison { .. }
                    | ScalarFunction::InList { .. }
                    | ScalarFunction::Between { .. }
                    | ScalarFunction::DatePart(_)
                    | ScalarFunction::ExtractTime { .. }
                    | ScalarFunction::ExtractMicros { .. }
                    | ScalarFunction::PackedDateParts { .. }
                    | ScalarFunction::DateDiff
                    | ScalarFunction::UnixTimestamp
                    | ScalarFunction::Round { .. }
                    | ScalarFunction::Ceil { .. }
                    | ScalarFunction::Floor { .. }
                    | ScalarFunction::Sign
                    | ScalarFunction::Power
                    | ScalarFunction::Sin
                    | ScalarFunction::Cos
                    | ScalarFunction::Tan
                    | ScalarFunction::Cot
                    | ScalarFunction::Asin
                    | ScalarFunction::Acos
                    | ScalarFunction::Atan
                    | ScalarFunction::Atan2
                    | ScalarFunction::Degrees
                    | ScalarFunction::Radians
                    | ScalarFunction::Sqrt
                    | ScalarFunction::Exp
                    | ScalarFunction::Ln
                    | ScalarFunction::LogBase
                    | ScalarFunction::Log2
                    | ScalarFunction::Log10
                    | ScalarFunction::Truncate { .. }
                    | ScalarFunction::FindInSet
                    | ScalarFunction::Ascii
                    | ScalarFunction::Ord
                    | ScalarFunction::EncodedOrd(_)
                    | ScalarFunction::Field
                    | ScalarFunction::ToDays
                    | ScalarFunction::ToSeconds
                    | ScalarFunction::YearWeek
                    | ScalarFunction::TimeToSec
                    | ScalarFunction::PeriodAdd
                    | ScalarFunction::PeriodDiff
                    | ScalarFunction::RegexpLike { .. }
                    | ScalarFunction::RegexpInstr
                    | ScalarFunction::TimestampDiff { .. }
                    | ScalarFunction::TimestampDiffMicros
                    // The JSON predicates answer numerically and retain
                    // nothing on the heap.
                    | ScalarFunction::JsonValid
                    | ScalarFunction::JsonLength
                    | ScalarFunction::JsonContains
                    | ScalarFunction::JsonContainsPath
                    | ScalarFunction::UuidShort => 0,
                    ScalarFunction::UserVariableRead
                    | ScalarFunction::UserVariableAssign
                    | ScalarFunction::Repeat
                    | ScalarFunction::Insert
                    | ScalarFunction::Space
                    | ScalarFunction::Lpad
                    | ScalarFunction::Rpad => text,
                    ScalarFunction::Md5 => 32,
                    ScalarFunction::Sha1 => 40,
                    // The widest SHA-2 answer (512 bits) in hex.
                    ScalarFunction::Sha2 => 128,
                    ScalarFunction::Uuid => 36,

                    ScalarFunction::Hex | ScalarFunction::ToBase64 => {
                        first.saturating_mul(2).saturating_add(24)
                    }
                };
        let output = within_packet_bound(*function, output);
        let dynamic_regex_memory = if is_regex_function(*function) {
            literal_regex
                .as_ref()
                .map_or(REGEX_PROGRAM_MEMORY_UPPER_BOUND, |compiled| {
                    compiled.program.workspace_upper_bound()
                })
        } else {
            0
        };
        let held = argument_memory
            .saturating_add(output)
            .saturating_add(dynamic_regex_memory);
        (held, text)
    }

    /// One row's [`Self::allocation_upper_bound`] and
    /// [`Self::string_value_upper_bound`] when they are the same for every
    /// row of `batch`, read once instead of once per row.
    ///
    /// Both bounds depend on the row only through the columns the
    /// expression reads. Where each of those answers the same for every
    /// row ([`ColumnVector::row_bounds_are_uniform`]), so does the
    /// expression, and the first row speaks for the batch. `None` for a
    /// batch with no rows, a column whose bound varies, or an expression
    /// that reads a user variable.
    pub(crate) fn uniform_row_bounds(&self, batch: &RecordBatch) -> Option<(usize, usize)> {
        if batch.row_count() == 0 || self.has_variable_effects() || !self.reads_uniform(batch) {
            return None;
        }
        Some(self.upper_bounds(batch, 0))
    }

    fn reads_uniform(&self, batch: &RecordBatch) -> bool {
        match self {
            Self::Column(index) => batch
                .column(*index)
                .is_some_and(crate::ColumnVector::row_bounds_are_uniform),
            Self::Literal(_) => true,
            Self::Unary { expr, .. }
            | Self::IsNull { expr, .. }
            | Self::PreparedIn { expr, .. } => expr.reads_uniform(batch),
            Self::TupleKey(components) => components.iter().all(|component| {
                component.data_type != Some(DataType::Utf8) || component.expr.reads_uniform(batch)
            }),
            Self::Binary { left, right, .. } => {
                left.reads_uniform(batch) && right.reads_uniform(batch)
            }
            Self::Scalar { function, args, .. } => {
                // A count read from a row sizes the bound by its value,
                // which differs between rows even where the bounds of what
                // it reads do not.
                count_argument_index(*function)
                    .and_then(|index| args.get(index))
                    .is_none_or(|count| matches!(count, Self::Literal(_)))
                    && args.iter().all(|argument| argument.reads_uniform(batch))
            }
        }
    }

    /// Upper bound on the text one row's result keeps once it is a value.
    #[allow(clippy::too_many_lines)] // a flat per-function bound table reads best unsplit
    fn string_value_upper_bound(&self, batch: &RecordBatch, row: usize) -> usize {
        #[cfg(test)]
        SIZED.with(|sized| sized.set(sized.get() + 1));
        match self {
            // Read where the value lies: asking the column for a `Value`
            // materialized all its rows to size one of them.
            Self::Column(index) => batch.column(*index).map_or(0, |column| {
                column.cached_value(row).map_or_else(
                    || column.packed_text_upper_bound(row),
                    scalar_string_upper_bound,
                )
            }),
            Self::Literal(value) => scalar_string_upper_bound(value),
            Self::Unary { data_type, .. } | Self::Binary { data_type, .. } => {
                if data_type.is_some_and(|data_type| data_type == DataType::Utf8) {
                    64
                } else {
                    24
                }
            }
            Self::PreparedIn { .. } | Self::IsNull { .. } => 1,
            Self::TupleKey(components) => components.iter().fold(0_usize, |total, component| {
                total.saturating_add(if component.data_type == Some(DataType::Utf8) {
                    component
                        .expr
                        .string_value_upper_bound(batch, row)
                        .saturating_mul(2)
                        .saturating_add(tuple_key::SEGMENT_BYTES)
                } else {
                    tuple_key::SEGMENT_BYTES
                })
            }),
            // Without the condition, which the answer never is.
            Self::Scalar {
                function: ScalarFunction::If,
                args,
                ..
            } => args.iter().skip(1).fold(0, |most, answer| {
                most.max(answer.string_value_upper_bound(batch, row))
            }),
            Self::Scalar { args, .. } => {
                let bound = |index: usize| {
                    args.get(index)
                        .map_or(0, |argument| argument.string_value_upper_bound(batch, row))
                };
                // Sized once: an argument that is a call has arguments of its
                // own, and each time over would double with every level.
                let first = bound(0);
                let rest = || {
                    args.iter()
                        .skip(1)
                        .map(|argument| argument.string_value_upper_bound(batch, row))
                };
                self.call_text_upper_bound(batch, row, first, |of| match of {
                    TextOf::Argument(0) => first,
                    TextOf::Argument(index) => bound(index),
                    TextOf::All => rest().fold(first, usize::saturating_add),
                    TextOf::Longest => rest().fold(first, usize::max),
                })
            }
        }
    }

    /// Upper bound on the text of a call, from its arguments': `first`, and
    /// what else a function asks `of` them.
    #[allow(clippy::too_many_lines)] // a flat per-function bound table reads best unsplit
    fn call_text_upper_bound(
        &self,
        batch: &RecordBatch,
        row: usize,
        first: usize,
        of: impl Fn(TextOf) -> usize,
    ) -> usize {
        let Self::Scalar {
            function,
            args,
            variables,
            argument_types,
            collation,
            ..
        } = self
        else {
            return 0;
        };
        let text = match function {
                    ScalarFunction::UserVariableRead => {
                        let stored = match (variables, args.first()) {
                            (Some(variables), Some(Self::Literal(Value::Utf8(name)))) => variables.with_value(name, scalar_string_upper_bound).unwrap_or(0),
                            _ => 0,
                        };
                        stored.max(of(TextOf::Argument(1)))
                    }
                    ScalarFunction::UserVariableAssign => of(TextOf::Argument(1)),
                    ScalarFunction::BitBytes(_) => 8,
                    ScalarFunction::EncodedCase { .. } | ScalarFunction::TextCharset(_, _) | ScalarFunction::RawText(_, _) | ScalarFunction::DecodeText(_) | ScalarFunction::CoerceText(_) | ScalarFunction::EncodeText(_) => first.saturating_mul(8),
                    ScalarFunction::PadTextBytes(_) => first.saturating_mul(2).saturating_add(4),
                    ScalarFunction::Concat | ScalarFunction::ConcatWs => of(TextOf::All),
                    ScalarFunction::Substring
                    | ScalarFunction::Trim
                    | ScalarFunction::Collate { .. }
                    | ScalarFunction::PlainText
                    | ScalarFunction::JsonText
                    | ScalarFunction::JsonSortKey
                    | ScalarFunction::TrimPattern { .. }
                    | ScalarFunction::Left
                    | ScalarFunction::Right
                    | ScalarFunction::NullIf
                    | ScalarFunction::Utf8Prefix
                    | ScalarFunction::WidePrefix(_)
                    | ScalarFunction::BitNot
                    | ScalarFunction::Reverse
                    | ScalarFunction::Unhex
                    | ScalarFunction::FromBase64
                    | ScalarFunction::RegexpSubstr
                    | ScalarFunction::JsonUnquote
                    | ScalarFunction::JsonRemove
                    // JSON_KEYS is bounded by the document it reads.
                    | ScalarFunction::JsonKeys
                    // JSON_SEARCH renders paths, JSON_VALUE a member: both
                    // are bounded by the document they read.
                    | ScalarFunction::JsonSearch
                    | ScalarFunction::JsonValue
                    | ScalarFunction::SubstringIndex
                    | ScalarFunction::Cast(DataType::Utf8 | DataType::Binary) => first,
                    ScalarFunction::Cast(DataType::Json) => first.saturating_mul(2).max(128),
                    ScalarFunction::Cast(_) | ScalarFunction::DeclaredCast { .. } | ScalarFunction::NormalizeTimestampOffset | ScalarFunction::CalendarBound { .. } => first.max(128),
                    // Modification results hold the document plus every
                    // inserted value and separators; a merge holds both docs.
                    ScalarFunction::JsonObject
                    | ScalarFunction::JsonArray
                    | ScalarFunction::JsonModify { .. }
                    | ScalarFunction::JsonArrayModify { .. }
                    | ScalarFunction::JsonMergePreserve
                    | ScalarFunction::JsonMergePatch => of(TextOf::All)
                        .saturating_add(args.len().saturating_mul(8).saturating_add(2)),
                    ScalarFunction::JsonQuote => first.saturating_mul(2).saturating_add(2),
                    ScalarFunction::JsonColumnValue { .. } => first.max(24),
                    // Pretty-printing adds an indent per nesting level.
                    ScalarFunction::JsonPretty => first.saturating_mul(8).saturating_add(64),
                    ScalarFunction::JsonExtract { .. } => first
                        .saturating_mul(args.len().saturating_sub(1))
                        .saturating_add(args.len().saturating_mul(2)),
                    // JSON_TYPE returns one of a handful of fixed names.
                    ScalarFunction::JsonType => 16,
                    ScalarFunction::JsonBoolean => 5,
                    ScalarFunction::Lower | ScalarFunction::Upper => first.saturating_mul(12),
                    ScalarFunction::Soundex => first.saturating_add(4),
                    // Three bytes a character is the widest weight; a padded
                    // result is as wide as its declared length.
                    ScalarFunction::WeightString { characters, bytes, .. } => first
                        .max(characters.map_or(0, |characters| characters.get() as usize))
                        .saturating_mul(3)
                        .max(bytes.map_or(0, |bytes| bytes.get() as usize)),
                    ScalarFunction::Replace => replace_upper_bound(first, &args[1], of(TextOf::Argument(2))),
                    ScalarFunction::RegexpReplace => {
                        first.saturating_add(first.saturating_add(1).saturating_mul(of(TextOf::Argument(2))))
                    }
                    ScalarFunction::If => of(TextOf::Argument(1)).max(of(TextOf::Argument(2))),
                    ScalarFunction::Coalesce | ScalarFunction::Elt => of(TextOf::Longest),
                    ScalarFunction::Now
                    | ScalarFunction::CurrentDate
                    | ScalarFunction::Date
                    | ScalarFunction::Time
                    | ScalarFunction::DateInterval { .. }
                    | ScalarFunction::DateFormat
                    | ScalarFunction::TimeFormat
                    | ScalarFunction::FromUnixTime
                    | ScalarFunction::Abs { .. }
                    | ScalarFunction::Greatest { .. }
                    | ScalarFunction::Least { .. }
                    | ScalarFunction::Format
                    | ScalarFunction::DayName
                    | ScalarFunction::MonthName
                    | ScalarFunction::LastDay
                    | ScalarFunction::FromDays
                    | ScalarFunction::SecToTime
                    | ScalarFunction::AddTime
                    | ScalarFunction::SubTime
                    | ScalarFunction::TimeDiff
                    | ScalarFunction::MakeDate
                    | ScalarFunction::Curtime
                    | ScalarFunction::UtcTimestamp
                    | ScalarFunction::UtcDate
                    | ScalarFunction::UtcTime
                    | ScalarFunction::StrToDate
                    | ScalarFunction::ConvertTz
                    | ScalarFunction::SessionTimestamp
                    | ScalarFunction::Char
                    | ScalarFunction::Rand
                    | ScalarFunction::Pi
                    | ScalarFunction::IntervalQuantity(_)
                    | ScalarFunction::RandSeeded
                    // CONV and MAKETIME render short fixed-width strings,
                    // as do BIN (64 digits at most), OCT and the INET forms.
                    | ScalarFunction::Conv
                    | ScalarFunction::Bin
                    | ScalarFunction::Oct
                    | ScalarFunction::BitCount
                    | ScalarFunction::Crc32
                    | ScalarFunction::InetAton
                    | ScalarFunction::InetNtoa
                    | ScalarFunction::Inet6Aton
                    | ScalarFunction::Inet6Ntoa
                    | ScalarFunction::IsIpv4
                    | ScalarFunction::IsIpv6
                    | ScalarFunction::IsIpv4Compat
                    | ScalarFunction::IsIpv4Mapped
                    | ScalarFunction::IsUuid
                    | ScalarFunction::UuidToBin
                    | ScalarFunction::BinToUuid
                    | ScalarFunction::MakeTime => 64,
                    ScalarFunction::Length
                    | ScalarFunction::CharLength
                    | ScalarFunction::DecimalComparison { .. }
                    | ScalarFunction::JsonColumnCompare { .. }
                    | ScalarFunction::JsonColumnBetween
                    | ScalarFunction::FixedFloatComparison { .. }
                    | ScalarFunction::Locate
                    | ScalarFunction::Like { .. }
                    | ScalarFunction::InList { .. }
                    | ScalarFunction::Between { .. }
                    | ScalarFunction::DatePart(_)
                    | ScalarFunction::ExtractTime { .. }
                    | ScalarFunction::ExtractMicros { .. }
                    | ScalarFunction::PackedDateParts { .. }
                    | ScalarFunction::DateDiff
                    | ScalarFunction::UnixTimestamp
                    | ScalarFunction::Round { .. }
                    | ScalarFunction::Ceil { .. }
                    | ScalarFunction::Floor { .. }
                    | ScalarFunction::Sign
                    | ScalarFunction::Power
                    | ScalarFunction::Sin
                    | ScalarFunction::Cos
                    | ScalarFunction::Tan
                    | ScalarFunction::Cot
                    | ScalarFunction::Asin
                    | ScalarFunction::Acos
                    | ScalarFunction::Atan
                    | ScalarFunction::Atan2
                    | ScalarFunction::Degrees
                    | ScalarFunction::Radians
                    | ScalarFunction::Sqrt
                    | ScalarFunction::Exp
                    | ScalarFunction::Ln
                    | ScalarFunction::LogBase
                    | ScalarFunction::Log2
                    | ScalarFunction::Log10
                    | ScalarFunction::Truncate { .. }
                    | ScalarFunction::Instr
                    | ScalarFunction::FindInSet
                    | ScalarFunction::Ascii
                    | ScalarFunction::Ord
                    | ScalarFunction::EncodedOrd(_)
                    | ScalarFunction::Field
                    | ScalarFunction::ToDays
                    | ScalarFunction::ToSeconds
                    | ScalarFunction::YearWeek
                    | ScalarFunction::TimeToSec
                    | ScalarFunction::PeriodAdd
                    | ScalarFunction::PeriodDiff
                    | ScalarFunction::RegexpLike { .. }
                    | ScalarFunction::RegexpInstr
                    | ScalarFunction::TimestampDiff { .. }
                    | ScalarFunction::TimestampDiffMicros
                    // The JSON predicates answer numerically; the same
                    // scalar bound covers them.
                    | ScalarFunction::JsonValid
                    | ScalarFunction::JsonLength
                    | ScalarFunction::JsonContains
                    | ScalarFunction::JsonContainsPath
                    | ScalarFunction::JsonDepth
                    | ScalarFunction::JsonOverlaps
                    | ScalarFunction::JsonMemberOf | ScalarFunction::FloatString | ScalarFunction::UuidShort => 24,
                    // Geometry text runs to about three characters per stored byte.
                    ScalarFunction::Spatial(_) => first.saturating_mul(4).saturating_add(64),
                    ScalarFunction::FixedFloatString(_) => 342,
                    ScalarFunction::Repeat
                    | ScalarFunction::Insert
                    | ScalarFunction::Space
                    | ScalarFunction::Lpad
                    | ScalarFunction::Rpad => built_text_upper_bound(
                        *function,
                        args,
                        pad_width_of(argument_types, *collation),
                        (first, &of),
                        batch,
                        row,
                    ),
                    ScalarFunction::Md5 => 32,
                    ScalarFunction::Sha1 => 40,
                    // The widest SHA-2 answer (512 bits) in hex.
                    ScalarFunction::Sha2 => 128,
                    ScalarFunction::Uuid => 36,

                    ScalarFunction::Hex | ScalarFunction::ToBase64 => {
                        first.saturating_mul(2).saturating_add(24)
                    }
                };
        within_packet_bound(*function, text)
    }

    /// The count a `REPEAT`, `SPACE` or pad reads at `row`: a literal, an
    /// integer column's cell, or an expression evaluated quietly - one that
    /// warns, fails or touches a user variable is not known.
    fn known_count(&self, batch: &RecordBatch, row: usize) -> Option<i64> {
        let cell = match self {
            Self::Literal(value) => value.clone(),
            Self::Column(index) => batch.column(*index)?.value_owned(row)?,
            _ if self.has_variable_effects() => return None,
            _ => crate::execution::without_new_warnings(|| self.evaluate(batch, row).ok())??,
        };
        match cell {
            Value::Null => Some(0),
            Value::Int64(count) => Some(count),
            Value::UInt64(count) => Some(i64::try_from(count).unwrap_or(i64::MAX)),
            // Any other number or text counts as the function will read it,
            // give or take the one an exact number's rounding adds.
            other => crate::execution::without_new_warnings(|| {
                lenient_i64(&other, None, PastSigned::Stop).ok()
            })?
            .map(|count| count.saturating_add(1)),
        }
    }
}

/// The argument that sizes a `REPEAT`, `SPACE` or pad result, when the
/// function is one of them.
const fn count_argument_index(function: ScalarFunction) -> Option<usize> {
    match function {
        ScalarFunction::Space => Some(0),
        ScalarFunction::Repeat | ScalarFunction::Lpad | ScalarFunction::Rpad => Some(1),
        _ => None,
    }
}

/// Functions whose result is NULL rather than longer than
/// `max_allowed_packet`, so the packet bounds what they keep.
const fn bounded_by_packet(function: ScalarFunction) -> bool {
    matches!(
        function,
        ScalarFunction::Concat
            | ScalarFunction::ConcatWs
            | ScalarFunction::Replace
            | ScalarFunction::Insert
            | ScalarFunction::ToBase64
            | ScalarFunction::JsonObject
            | ScalarFunction::JsonArray
            | ScalarFunction::JsonModify { .. }
            | ScalarFunction::JsonArrayModify { .. }
            | ScalarFunction::JsonMergePreserve
            | ScalarFunction::JsonMergePatch
            | ScalarFunction::JsonPretty
    )
}

/// `bound` for `function`'s result, no more than the packet where the
/// function answers NULL past it.
fn within_packet_bound(function: ScalarFunction, bound: usize) -> usize {
    if bounded_by_packet(function) {
        bound.min(packet_limit())
    } else {
        bound
    }
}

/// Upper bound on `REPLACE(text, search, replacement)`: with a literal
/// search of `s` bytes, at most `text / s` matches each grow the text by
/// the replacement's excess; any other search is at least one byte long.
fn replace_upper_bound(text: usize, search: &CompiledExpr, replacement: usize) -> usize {
    let search = match search {
        CompiledExpr::Literal(Value::Utf8(search)) => search.len().max(1),
        CompiledExpr::Literal(Value::Binary(search)) => search.len().max(1),
        _ => 1,
    };
    text.saturating_add((text / search).saturating_mul(replacement.saturating_sub(search)))
}

#[cfg(test)]
thread_local! {
    /// How often a part of an expression was asked for its bounds.
    static SIZED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What a call's text depends on beside its first argument's.
#[derive(Clone, Copy)]
enum TextOf {
    Argument(usize),
    /// The text of all arguments together.
    All,
    /// The longest text among them.
    Longest,
}

/// Upper bound on the text `REPEAT`, `SPACE`, `INSERT` and the pads build.
///
/// Each answers NULL past the packet, and the count that sizes it is read
/// where it is known - a literal, or an integer column's cell - so a
/// literal past the packet keeps nothing and `LPAD(name, 10, '0')` keeps
/// ten characters, not the packet.
fn built_text_upper_bound(
    function: ScalarFunction,
    args: &[CompiledExpr],
    pad_width: usize,
    (first, of): (usize, &impl Fn(TextOf) -> usize),
    batch: &RecordBatch,
    row: usize,
) -> usize {
    let packet = packet_limit();
    let count = |index: usize| {
        args.get(index)
            .and_then(|argument| argument.known_count(batch, row))
    };
    match function {
        ScalarFunction::Repeat => {
            match count(1) {
                Some(count) if count <= 0 => 0,
                Some(count) => {
                    let bytes = first.saturating_mul(usize::try_from(count).unwrap_or(usize::MAX));
                    // A literal subject is its own size, so a result past
                    // the packet is NULL and keeps nothing.
                    if bytes > packet && matches!(args.first(), Some(CompiledExpr::Literal(_))) {
                        0
                    } else {
                        bytes.min(packet)
                    }
                }
                None if first == 0 => 0,
                None => packet,
            }
        }
        ScalarFunction::Space => match count(0) {
            Some(count) if count <= 0 => 0,
            Some(count) => {
                let count = usize::try_from(count).unwrap_or(usize::MAX);
                if count > packet { 0 } else { count }
            }
            None => packet,
        },
        ScalarFunction::Lpad | ScalarFunction::Rpad => {
            match count(1) {
                Some(target) if target < 0 => 0,
                // A target the packet cannot hold at the subject's widest
                // character leaves the subject cut short, or NULL.
                Some(target)
                    if usize::try_from(target)
                        .unwrap_or(usize::MAX)
                        .saturating_mul(pad_width)
                        > packet =>
                {
                    first
                }
                // A character is at most four bytes.
                Some(target) => usize::try_from(target)
                    .unwrap_or(usize::MAX)
                    .saturating_mul(4)
                    .min(packet)
                    .max(first),
                None => packet.max(first),
            }
        }
        ScalarFunction::Insert => first.saturating_add(of(TextOf::Argument(3))).min(packet),
        _ => packet,
    }
}

fn decimal_chain_boundary(value: &Value) -> Result<DecimalChainValue, ExecError> {
    if matches!(value, Value::Null) {
        return Ok(DecimalChainValue::Null);
    }
    // A value past what the chain's i128 fractions hold is an overflow of
    // the chain, not of the expression: the caller then evaluates operator
    // by operator, widening as each step needs.
    DecimalRational::from_value(value)?
        .map(DecimalChainValue::Exact)
        .ok_or(ExecError::NumericOverflow)
}

fn scalar_string_upper_bound(value: &Value) -> usize {
    match value {
        Value::Null => 0,
        Value::Boolean(_) => 1,
        Value::Int64(_) | Value::UInt64(_) | Value::Float64(_) => 24,
        Value::Utf8(value) | Value::Enum { label: value, .. } => value.len(),
        Value::DecimalAverage(average) => {
            let value = &average.label;
            value.len()
        }
        Value::Binary(value) => value.len(),
    }
}

/// A date part of a packed column's zero date, which
/// [`evaluate_units_date_part`] leaves out: what the scalar reads from the
/// zero date's text for an argument typed as the column, as the binder
/// types a column argument. `None` for any other row. A date-part key reads
/// each row's units first and asks this only where they gave no answer.
#[cold]
#[inline(never)]
pub(crate) fn zero_date_part_at(
    batch: &RecordBatch,
    column: usize,
    row: usize,
    part: DatePart,
) -> Option<Result<Value, ExecError>> {
    let vector = batch.column(column)?;
    let (crate::batch::TypedValues::Temporal { units, .. }, validity) = vector.typed()? else {
        return None;
    };
    let unit = *units.get(row)?;
    let zero = match vector.data_type() {
        DataType::Date32 => pintail_types::ZERO_DATE_DAYS,
        DataType::DateTime64 { .. } => pintail_types::ZERO_DATETIME_MICROS,
        _ => return None,
    };
    if !validity.is_valid(row) || unit != zero {
        return None;
    }
    Some(evaluate_eager_scalar_typed(
        ScalarFunction::DatePart(part),
        &[vector.value_owned(row)?],
        &[Some(vector.data_type())],
        None,
        Some(DataType::Int64),
        Collation::default(),
    ))
}

/// Date-part extraction straight from packed temporal units. Returns
/// `None` when the column does not carry units, or for a calendar part of
/// the zero date (the caller falls back to the text paths).
pub(crate) fn evaluate_units_date_part(
    batch: &RecordBatch,
    column: usize,
    row: usize,
    part: DatePart,
) -> Option<Result<Value, ExecError>> {
    use crate::batch::TypedValues;
    let vector = batch.column(column)?;
    let (typed, validity) = vector.typed()?;
    let TypedValues::Temporal { units, .. } = typed else {
        return None;
    };
    if !validity.is_valid(row) {
        return Some(Ok(Value::Null));
    }
    let unit = *units.get(row)?;
    let (days, second_of_day) = match vector.data_type() {
        DataType::Date32 => (unit, None),
        DataType::DateTime64 { .. } => {
            const MICROS_PER_DAY: i64 = 86_400_000_000;
            (
                unit.div_euclid(MICROS_PER_DAY),
                Some(unit.rem_euclid(MICROS_PER_DAY) / 1_000_000),
            )
        }
        _ => return None,
    };
    let value = match part {
        DatePart::Year | DatePart::Month | DatePart::Day => {
            let (year, month, day) = pintail_types::civil_from_days(days);
            // Only the zero date, packed as the day before 0000-01-01, has
            // a year before 0. It has no calendar fields: the scalar reads
            // it from its text (see `zero_date_part_at`).
            if year < 0 {
                return None;
            }
            match part {
                DatePart::Year => u64::try_from(year).unwrap_or(0),
                DatePart::Month => u64::try_from(month).unwrap_or(0),
                DatePart::Day => u64::try_from(day).unwrap_or(0),
                _ => unreachable!(),
            }
        }
        DatePart::Hour | DatePart::Minute | DatePart::Second => {
            // MySQL's HOUR/MINUTE/SECOND of a plain DATE are 0, and the
            // zero datetime's clock is midnight.
            let second_of_day = second_of_day.unwrap_or(0);
            let value = match part {
                DatePart::Hour => second_of_day / 3600,
                DatePart::Minute => second_of_day / 60 % 60,
                DatePart::Second => second_of_day % 60,
                _ => unreachable!(),
            };
            u64::try_from(value).unwrap_or(0)
        }
        // Calendar-topology parts take the generic parse path.
        DatePart::Quarter
        | DatePart::DayOfWeek
        | DatePart::WeekDay
        | DatePart::DayOfYear
        | DatePart::Week
        | DatePart::IsoWeek
        | DatePart::WeekMode(_)
        | DatePart::ExtractWeek(_) => return None,
    };
    Some(
        i64::try_from(value)
            .map(Value::Int64)
            .map_err(|_| ExecError::NumericOverflow),
    )
}

fn evaluate_direct_date_part(value: &Value, part: DatePart) -> Option<Result<Value, ExecError>> {
    if matches!(value, Value::Null) {
        return Some(Ok(Value::Null));
    }
    let Value::Utf8(value) = value else {
        return None;
    };
    let bytes = value.as_bytes();
    if bytes.len() < 10 || bytes.get(4) != Some(&b'-') || bytes.get(7) != Some(&b'-') {
        return None;
    }
    let year = ascii_decimal(bytes.get(0..4)?)?;
    let month = ascii_decimal(bytes.get(5..7)?)?;
    let day = ascii_decimal(bytes.get(8..10)?)?;
    let year = i32::try_from(year).ok()?;
    let month = u32::try_from(month).ok()?;
    let day = u32::try_from(day).ok()?;
    // A date the calendar rejects takes the general path, which answers
    // NULL with MySQL's warning (or rolls a stored one forward).
    NaiveDate::from_ymd_opt(year, month, day)?;
    let date_value = match part {
        DatePart::Quarter
        | DatePart::DayOfWeek
        | DatePart::WeekDay
        | DatePart::DayOfYear
        | DatePart::Week
        | DatePart::IsoWeek
        | DatePart::WeekMode(_)
        | DatePart::ExtractWeek(_) => return None,
        DatePart::Year => u64::try_from(year).unwrap_or(0),
        DatePart::Month => u64::from(month),
        DatePart::Day => u64::from(day),
        DatePart::Hour | DatePart::Minute | DatePart::Second => {
            if bytes.len() < 19
                || !matches!(bytes.get(10), Some(b' ' | b'T'))
                || bytes.get(13) != Some(&b':')
                || bytes.get(16) != Some(&b':')
            {
                return None;
            }
            let hour = ascii_decimal(bytes.get(11..13)?)?;
            let minute = ascii_decimal(bytes.get(14..16)?)?;
            let second = ascii_decimal(bytes.get(17..19)?)?;
            if hour > 23 || minute > 59 || second > 59 {
                return None;
            }
            match part {
                DatePart::Hour => hour,
                DatePart::Minute => minute,
                DatePart::Second => second,
                _ => unreachable!(),
            }
        }
    };
    Some(
        i64::try_from(date_value)
            .map(Value::Int64)
            .map_err(|_| ExecError::NumericOverflow),
    )
}

fn ascii_decimal(bytes: &[u8]) -> Option<u64> {
    bytes.iter().try_fold(0_u64, |value, digit| {
        digit
            .is_ascii_digit()
            .then(|| value * 10 + u64::from(digit - b'0'))
    })
}

/// An IF or CASE branch's value as the expression's answer.
///
/// `MySQL` renders an IF or CASE branch at its own scale where the result is
/// a wider DECIMAL: `CASE .. THEN 0 ELSE dec(12,2) END` answers `0`, not
/// `0.00`. The value keeps its exact units at the result scale beside that
/// label, so keys and comparisons still meet `0.00`.
fn if_result(value: &Value, data_type: Option<DataType>) -> Result<Value, ExecError> {
    if let Some(DataType::Decimal { scale, .. }) = data_type
        && let Some(label) = narrower_decimal_label(value, scale)
        && let Some(units) = pintail_types::parse_decimal_rounded(&label, scale)
    {
        return Ok(Value::DecimalAverage(Box::new(
            pintail_types::DecimalQuotient {
                label,
                units,
                count: 1,
                scale,
            },
        )));
    }
    // A JSON branch is already JSON text: re-reading it would lose a
    // decimal's scale (`2.50`).
    if data_type == Some(DataType::Json)
        && let Value::Utf8(text) = value
        && serde_json::from_str::<serde_json::Value>(text).is_ok()
    {
        return Ok(value.clone());
    }
    cast_scalar(value, data_type)
}

/// `NULLIF(left, right)` over the two evaluated arguments.
fn null_if(
    left: &Value,
    right: &Value,
    argument_types: &[Option<DataType>],
    data_type: Option<DataType>,
    collation: Collation,
) -> Result<Value, ExecError> {
    let equal = if !matches!(left, Value::Null)
        && !matches!(right, Value::Null)
        && argument_types.len() == 2
        && argument_types.iter().all(|data_type| {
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
                        | DataType::Decimal { .. }
                )
            )
        })
        && argument_types
            .iter()
            .any(|data_type| matches!(data_type, Some(DataType::Decimal { .. })))
    {
        compare_decimal_values(left, right)? == Ordering::Equal
    } else {
        matches!(
            evaluate_comparison(BinaryOp::Equal, left, right, collation)?,
            Value::Boolean(true)
        )
    };
    if equal {
        Ok(Value::Null)
    } else {
        cast_scalar(left, data_type)
    }
}

// A scalar call carries its function, arguments and their types, any compiled
// regex, its result type, the row it evaluates against, and how text compares.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn evaluate_scalar(
    function: ScalarFunction,
    args: &[CompiledExpr],
    argument_types: &[Option<DataType>],
    literal_regex: Option<&CompiledRegex>,
    data_type: Option<DataType>,
    batch: &RecordBatch,
    row: usize,
    collation: Collation,
) -> Result<Value, ExecError> {
    match function {
        ScalarFunction::If => {
            let condition = args[0].evaluate(batch, row)?;
            let branch = if mysql_truth(&condition)?.unwrap_or(false) {
                &args[1]
            } else {
                &args[2]
            };
            if_result(&branch.evaluate(batch, row)?, data_type)
        }
        ScalarFunction::Coalesce => {
            for argument in args {
                let value = argument.evaluate(batch, row)?;
                if !matches!(value, Value::Null) {
                    return cast_scalar(&value, data_type);
                }
            }
            Ok(Value::Null)
        }
        ScalarFunction::NullIf => {
            let left = args[0].evaluate(batch, row)?;
            let right = args[1].evaluate(batch, row)?;
            null_if(&left, &right, argument_types, data_type, collation)
        }
        ScalarFunction::Round { decimal: true }
        | ScalarFunction::Truncate { decimal: true }
        | ScalarFunction::Ceil { decimal: true }
        | ScalarFunction::Floor { decimal: true }
        | ScalarFunction::Format
        | ScalarFunction::Cast(DataType::Decimal { .. } | DataType::Float32 | DataType::Float64)
        | ScalarFunction::DeclaredCast {
            target: DataType::Decimal { .. } | DataType::Float32 | DataType::Float64,
            ..
        } => {
            // The rounding family reads a computed operand's internal digits,
            // not its declared display scale (see internal_decimal_value);
            // the declared scale still caps the RESULT via argument_types.
            // The internal path is tried FIRST so argument 0 evaluates once.
            let mut values = Vec::with_capacity(args.len());
            for (position, argument) in args.iter().enumerate() {
                let value = if position == 0 {
                    match argument.internal_decimal_value(batch, row)? {
                        Some(internal) => internal,
                        None => argument.evaluate(batch, row)?,
                    }
                } else {
                    argument.evaluate(batch, row)?
                };
                values.push(value);
            }
            evaluate_eager_scalar_typed(
                function,
                &values,
                argument_types,
                literal_regex,
                data_type,
                collation,
            )
        }
        _ => {
            let mut values = args
                .iter()
                .map(|argument| argument.evaluate(batch, row))
                .collect::<Result<Vec<_>, _>>()?;
            // Text read as an integer past the signed range stops there
            // when it is a stored column and wraps when an expression
            // computed it. The two functions that show the difference get
            // the integer here, where the argument's expression is known.
            let integer_text = match function {
                ScalarFunction::MakeTime => Some(0),
                ScalarFunction::DateInterval { unit, .. } if unit != IntervalUnit::Second => {
                    Some(1)
                }
                _ => None,
            };
            if let Some(index) = integer_text
                && !matches!(
                    argument_types.get(index),
                    Some(Some(DataType::Decimal { .. }))
                )
                && integer_text_past_signed(&values[index])
            {
                let past = if matches!(args.get(index), Some(CompiledExpr::Column(_))) {
                    PastSigned::Stop
                } else {
                    PastSigned::Wrap
                };
                values[index] = Value::Int64(lenient_i64(&values[index], None, past)?);
            }
            evaluate_eager_scalar_typed(
                function,
                &values,
                argument_types,
                literal_regex,
                data_type,
                collation,
            )
        }
    }
}

#[cfg(test)]
fn evaluate_eager_scalar(
    function: ScalarFunction,
    values: &[Value],
    data_type: Option<DataType>,
) -> Result<Value, ExecError> {
    let argument_types = vec![None; values.len()];
    evaluate_eager_scalar_typed(
        function,
        values,
        &argument_types,
        None,
        data_type,
        Collation::default(),
    )
}

#[allow(clippy::too_many_lines)]
/// Evaluates one scalar call over materialized arguments. `MySQL` answers an
/// unparseable date or time with NULL and a warning, not an error -
/// DATE('1997-13-31') is NULL - and that mapping lives here, outside the
/// evaluator proper, because its arms return early through `?`.
fn evaluate_eager_scalar_typed(
    function: ScalarFunction,
    values: &[Value],
    argument_types: &[Option<DataType>],
    literal_regex: Option<&CompiledRegex>,
    data_type: Option<DataType>,
    collation: Collation,
) -> Result<Value, ExecError> {
    match evaluate_eager_scalar_inner(
        function,
        values,
        argument_types,
        literal_regex,
        data_type,
        collation,
    ) {
        Err(ExecError::InvalidDateTime) => {
            note_invalid_datetime(function, values);
            Ok(Value::Null)
        }
        other => other,
    }
}

/// The answer of a function that counts, positions or numbers: a BIGINT with
/// a sign, as `MySQL` types it, so that a difference of two may be negative.
fn counted(count: u64) -> Value {
    Value::Int64(i64::try_from(count).unwrap_or(i64::MAX))
}

/// The NULL `STR_TO_DATE` answers for input its format does not read, with
/// `MySQL`'s warning 1411.
fn unmatched_str_to_date(text: &str) -> Value {
    crate::execution::record_statement_warning(crate::ConversionWarning {
        code: 1411,
        sql_state: b"HY000",
        message: format!("Incorrect datetime value: '{text}' for function str_to_date"),
    });
    Value::Null
}

/// The NULL a cast of unreadable text to a date answers, with its warning.
fn unreadable_datetime(text: &str) -> Value {
    crate::execution::record_conversion_warning(format!("Incorrect datetime value: '{text}'"));
    Value::Null
}

/// Records the warning `MySQL` gives beside the NULL an unreadable date
/// answers with: 1292 naming the first argument that is not a date, or
/// 1411 for `STR_TO_DATE` input its format does not match. A failure with no
/// such argument - a result past year 9999 - records nothing here.
fn note_invalid_datetime(function: ScalarFunction, values: &[Value]) {
    if matches!(function, ScalarFunction::StrToDate) {
        if let Some(text) = values.first().and_then(Value::text) {
            unmatched_str_to_date(text);
        }
        return;
    }
    let unreadable = values.iter().find_map(|value| {
        let text = match value {
            Value::Utf8(text) => text.as_str(),
            _ => return None,
        };
        temporal::parse_calendar_cast(text).is_err().then_some(text)
    });
    if let Some(text) = unreadable {
        crate::execution::record_conversion_warning(format!("Incorrect datetime value: '{text}'"));
    }
}

#[allow(clippy::too_many_lines)]
fn evaluate_eager_scalar_inner(
    function: ScalarFunction,
    values: &[Value],
    argument_types: &[Option<DataType>],
    literal_regex: Option<&CompiledRegex>,
    data_type: Option<DataType>,
    collation: Collation,
) -> Result<Value, ExecError> {
    if values.iter().any(|value| matches!(value, Value::Null))
        && !matches!(
            function,
            ScalarFunction::InList { .. }
                // BETWEEN is its two comparisons AND-ed: a NULL bound leaves the
                // other comparison able to decide it.
                | ScalarFunction::Between { .. }
                | ScalarFunction::JsonColumnBetween
                | ScalarFunction::NullIf
                // NULL arguments are data, not poison, for these: CONCAT_WS
                // skips them, ELT/FIELD treat them positionally, CHAR drops
                // them, and the JSON constructors encode them as JSON null.
                | ScalarFunction::ConcatWs
                | ScalarFunction::Elt
                | ScalarFunction::Field
                | ScalarFunction::Char
                | ScalarFunction::JsonObject
                | ScalarFunction::JsonArray
                // A NULL value written into a document is the JSON null;
                // only a NULL document or path makes the result NULL, and
                // each of these decides that for itself.
                | ScalarFunction::JsonModify { .. }
                | ScalarFunction::JsonArrayModify { .. }
                // A patch that is not an object replaces whatever came
                // before it, a NULL included.
                | ScalarFunction::JsonMergePatch
        )
    {
        return Ok(Value::Null);
    }
    match function {
        ScalarFunction::Concat if binary_operand(values) => {
            let mut output = Vec::new();
            for value in values {
                if let Value::Binary(bytes) = value {
                    output.extend_from_slice(bytes);
                } else {
                    output.extend_from_slice(scalar_string(value)?.as_bytes());
                }
                if output.len() > packet_limit() {
                    return Ok(packet_overflow("concat"));
                }
            }
            Ok(Value::Binary(output))
        }
        ScalarFunction::Concat => {
            let parts = values
                .iter()
                .map(scalar_string)
                .collect::<Result<Vec<_>, _>>()?;
            let length = parts
                .iter()
                .map(String::len)
                .fold(0_usize, usize::saturating_add);
            Ok(within_packet("concat", length, || {
                Value::Utf8(parts.concat())
            }))
        }
        ScalarFunction::Substring => {
            let start = saturating_argument(&values[1])?;
            let length = values
                .get(2)
                .map(saturating_argument)
                .transpose()?
                .unwrap_or(i64::MAX);
            // A binary string counts bytes, not characters.
            Ok(if let Value::Binary(bytes) = &values[0] {
                Value::Binary(chars_as_bytes(&mysql_substring(
                    &bytes_as_chars(bytes),
                    start,
                    length,
                )))
            } else {
                Value::Utf8(mysql_substring(&scalar_string(&values[0])?, start, length))
            })
        }
        // MySQL's LOWER/UPPER are ineffective on a binary string: case is a
        // property of a character set, and a binary value has none. Folding
        // it anyway rewrote bytes the caller asked to keep exact.
        ScalarFunction::Lower | ScalarFunction::Upper => {
            if let Value::Binary(bytes) = &values[0] {
                return Ok(Value::Binary(bytes.clone()));
            }
            let text = scalar_string(&values[0])?;
            Ok(Value::Utf8(if function == ScalarFunction::Lower {
                collation.lower(&text)
            } else {
                collation.upper(&text)
            }))
        }
        ScalarFunction::Soundex => Ok(Value::Utf8(mysql_soundex(&scalar_string(&values[0])?))),
        ScalarFunction::WeightString { .. } => weight_string_value(&values[0], function),
        ScalarFunction::WidePrefix(charset) => match &values[0] {
            Value::Binary(bytes) => Ok(Value::Binary(charset.valid_wide_prefix(bytes))),
            _ => Err(ExecError::InvalidExpressionType),
        },
        ScalarFunction::Utf8Prefix => match &values[0] {
            Value::Binary(bytes) => Ok(Value::Binary(pintail_types::utf8_prefix(bytes).to_vec())),
            _ => Err(ExecError::InvalidExpressionType),
        },
        ScalarFunction::BitBytes(width) => {
            let bytes = mysql_u64(&values[0])?.to_be_bytes();
            let first = bytes
                .len()
                .checked_sub(usize::from(width))
                .ok_or(ExecError::InvalidExpressionType)?;
            Ok(Value::Binary(bytes[first..].to_vec()))
        }
        ScalarFunction::FixedFloatString(decimals) => Ok(Value::Utf8(format!(
            "{:.*}",
            usize::from(decimals),
            mysql_f64(&values[0])?
        ))),
        ScalarFunction::FloatString => Ok(Value::Utf8(
            pintail_types::Float64::new(mysql_f64(&values[0])?).mysql_float_string(),
        )),
        ScalarFunction::EncodedCase { charset, upper } => {
            let Value::Binary(bytes) = &values[0] else {
                return Err(ExecError::InvalidExpressionType);
            };
            if let Some(output) = charset.single_byte_case(bytes, upper) {
                return Ok(Value::Binary(output));
            }
            let prefix = charset.decode_prefix(bytes);
            let consumed = charset.encode(&prefix).len();
            let changed = if upper {
                prefix.to_uppercase()
            } else {
                prefix.to_lowercase()
            };
            let mut output = charset.encode(&changed);
            output.extend_from_slice(&bytes[consumed..]);
            Ok(Value::Binary(output))
        }
        ScalarFunction::RawText(charset, _) => match &values[0] {
            Value::Binary(bytes) => Ok(Value::Utf8(charset.decode_prefix(bytes))),
            _ => Err(ExecError::InvalidExpressionType),
        },
        ScalarFunction::TextCharset(charset, _) => {
            let text = scalar_string(&values[0])?;
            charset
                .decode(&charset.encode(&text))
                .map(Value::Utf8)
                .ok_or(ExecError::InvalidExpressionType)
        }
        ScalarFunction::CoerceText(charset) => {
            let Value::Binary(bytes) = &values[0] else {
                return Err(ExecError::InvalidExpressionType);
            };
            charset
                .converted_bytes(bytes)
                .and_then(|bytes| charset.decode(&bytes))
                .map(Value::Utf8)
                .ok_or(ExecError::CharacterConversion(charset))
        }
        ScalarFunction::DecodeText(charset) | ScalarFunction::PadTextBytes(charset) => {
            let Value::Binary(bytes) = &values[0] else {
                return Err(ExecError::InvalidExpressionType);
            };
            let Some(bytes) = charset.converted_bytes(bytes) else {
                return Ok(Value::Null);
            };
            if matches!(function, ScalarFunction::PadTextBytes(_)) {
                Ok(Value::Binary(bytes.into_owned()))
            } else {
                charset
                    .decode(&bytes)
                    .map(Value::Utf8)
                    .ok_or(ExecError::InvalidExpressionType)
            }
        }
        ScalarFunction::EncodeText(charset) => {
            Ok(Value::Binary(charset.encode(&scalar_string(&values[0])?)))
        }
        ScalarFunction::EncodedOrd(charset) => {
            let text = scalar_string(&values[0])?;
            let bytes = text
                .chars()
                .next()
                .map_or_else(Vec::new, |first| charset.encode(&first.to_string()));
            Ok(counted(bytes.iter().fold(0_u64, |total, byte| {
                total.wrapping_mul(256).wrapping_add(u64::from(*byte))
            })))
        }
        ScalarFunction::ExtractTime { leading, trailing } => {
            temporal::extract_time(&values[0], leading, trailing).map(Value::Int64)
        }
        ScalarFunction::ExtractMicros { leading, signed } => {
            // The microseconds of text are those of the TIME it reads as.
            if leading.is_none()
                && let Value::Utf8(text) = &values[0]
                && written_text(argument_types, 0)
            {
                return Ok(cast_text_time(text, 6)
                    .and_then(|time| {
                        let micros = time.rsplit_once('.')?.1.parse::<i64>().ok()?;
                        // EXTRACT keeps a negative time's sign on the field.
                        Some(if signed && time.starts_with('-') {
                            -micros
                        } else {
                            micros
                        })
                    })
                    .map_or(Value::Null, Value::Int64));
            }
            let micros = temporal::extract_micros(&values[0], leading)?;
            let negative = signed
                && leading.is_none()
                && scalar_string(&values[0])?.trim_start().starts_with('-');
            Ok(Value::Int64(if negative { -micros } else { micros }))
        }
        ScalarFunction::Spatial(function) => spatial::evaluate(function, values),
        ScalarFunction::Collate { .. } | ScalarFunction::PackedDateParts { .. } => {
            Ok(values[0].clone())
        }
        ScalarFunction::PlainText => Ok(match &values[0] {
            Value::Enum { label, .. } => Value::Utf8(label.clone()),
            value => value.clone(),
        }),
        ScalarFunction::JsonModify { insert, replace } => {
            if values.iter().any(|value| matches!(value, Value::Null)) {
                // A NULL document or path is NULL; a NULL VALUE argument is
                // the JSON null, which sql_value_to_json handles below - but
                // only paths and the document short-circuit.
                if matches!(values[0], Value::Null)
                    || values[1..]
                        .iter()
                        .step_by(2)
                        .any(|path| matches!(path, Value::Null))
                {
                    return Ok(Value::Null);
                }
            }
            let mut document = parse_json_argument(&values[0])?;
            for pair in values[1..].chunks(2) {
                let steps = json_path_steps(&scalar_string(&pair[0])?)?;
                if steps.iter().any(JsonStep::multi) {
                    return Err(ExecError::InvalidExpressionType);
                }
                let new_value = sql_value_to_json(&pair[1]);
                json_modify_in_place(&mut document, &steps, new_value, insert, replace);
            }
            let function = match (insert, replace) {
                (true, true) => "json_set",
                (true, false) => "json_insert",
                _ => "json_replace",
            };
            Ok(json_text_result(function, mysql_json_text(&document)))
        }
        ScalarFunction::JsonRemove => {
            let mut document = parse_json_argument(&values[0])?;
            for path in &values[1..] {
                let steps = json_path_steps(&scalar_string(path)?)?;
                // Removing the whole document, or a many-target path, is an
                // error in MySQL too.
                if steps.is_empty() || steps.iter().any(JsonStep::multi) {
                    return Err(ExecError::InvalidExpressionType);
                }
                json_remove_in_place(&mut document, &steps);
            }
            Ok(Value::Utf8(mysql_json_text(&document)))
        }
        ScalarFunction::JsonArrayModify { insert } => {
            // A NULL document or path is NULL; a NULL value is the JSON null.
            if matches!(values[0], Value::Null)
                || values[1..]
                    .iter()
                    .step_by(2)
                    .any(|path| matches!(path, Value::Null))
            {
                return Ok(Value::Null);
            }
            let mut document = parse_json_argument(&values[0])?;
            for pair in values[1..].chunks(2) {
                let steps = json_path_steps(&scalar_string(&pair[0])?)?;
                if steps.iter().any(JsonStep::multi) {
                    return Err(ExecError::InvalidExpressionType);
                }
                let new_value = sql_value_to_json(&pair[1]);
                // An insert names the cell it lands before; its target is
                // the array that cell is in. An append targets the path.
                let (target, cell) = match (insert, steps.split_last()) {
                    (false, _) => (steps.as_slice(), None),
                    (true, Some((cell @ (JsonStep::Index(_) | JsonStep::LastIndex(_)), array))) => {
                        (array, Some(cell))
                    }
                    (true, _) => return Err(ExecError::InvalidExpressionType),
                };
                let mut node = Some(&mut document);
                for step in target {
                    node = node.and_then(|node| json_step_into(node, step));
                }
                match (node, cell) {
                    (Some(serde_json::Value::Array(items)), Some(cell)) => {
                        let index = match cell {
                            JsonStep::Index(index) => *index,
                            JsonStep::LastIndex(back) => items.len().saturating_sub(1 + back),
                            _ => items.len(),
                        };
                        items.insert(index.min(items.len()), new_value);
                    }
                    (Some(serde_json::Value::Array(items)), None) => items.push(new_value),
                    // Appending to anything else wraps it as the first cell.
                    (Some(other), None) => {
                        let existing = std::mem::take(other);
                        *other = serde_json::Value::Array(vec![existing, new_value]);
                    }
                    _ => {}
                }
            }
            Ok(json_text_result(
                if insert {
                    "json_array_insert"
                } else {
                    "json_array_append"
                },
                mysql_json_text(&document),
            ))
        }
        ScalarFunction::JsonMergePreserve => {
            let mut merged = parse_json_argument(&values[0])?;
            for next in &values[1..] {
                merged = json_merge_preserve(merged, parse_json_argument(next)?);
            }
            Ok(json_text_result(
                "json_merge_preserve",
                mysql_json_text(&merged),
            ))
        }
        ScalarFunction::JsonMergePatch => {
            // NULL is unknown: it makes the result NULL, and so does every
            // object patched onto it, until a patch that is not an object
            // replaces the document outright.
            let mut merged = match &values[0] {
                Value::Null => None,
                document => Some(parse_json_argument(document)?),
            };
            for patch in &values[1..] {
                if matches!(patch, Value::Null) {
                    merged = None;
                    continue;
                }
                let patch = parse_json_argument(patch)?;
                merged = match merged {
                    Some(document) => Some(json_merge_patch(document, patch)),
                    None if patch.is_object() => None,
                    None => Some(patch),
                };
            }
            Ok(merged.map_or(Value::Null, |merged| {
                json_text_result("json_merge_patch", mysql_json_text(&merged))
            }))
        }
        ScalarFunction::JsonDepth => {
            let parsed = read_json_argument(&values[0])?;
            let parsed: &serde_json::Value = &parsed;
            Ok(Value::Int64(json_depth(parsed)))
        }
        ScalarFunction::JsonQuote => Ok(Value::Utf8(mysql_json_text(&serde_json::Value::String(
            scalar_string(&values[0])?,
        )))),
        ScalarFunction::JsonBoolean => Ok(match mysql_truth(&values[0])? {
            None => Value::Null,
            Some(true) => Value::Utf8("true".to_owned()),
            Some(false) => Value::Utf8("false".to_owned()),
        }),
        ScalarFunction::JsonPretty => {
            let parsed = read_json_argument(&values[0])?;
            let parsed: &serde_json::Value = &parsed;
            Ok(json_text_result("json_pretty", json_pretty(parsed, 0)))
        }
        ScalarFunction::JsonOverlaps => {
            let left = parse_json_argument(&values[0])?;
            let right = parse_json_argument(&values[1])?;
            Ok(Value::Int64(i64::from(json_overlaps(&left, &right)?)))
        }
        ScalarFunction::JsonMemberOf => {
            let candidate = sql_value_to_json(&values[0]);
            let target = parse_json_argument(&values[1])?;
            let key = crate::json_order::value_sort_key(&candidate);
            let found = match &target {
                serde_json::Value::Array(items) => items
                    .iter()
                    .any(|item| crate::json_order::value_sort_key(item) == key),
                other => crate::json_order::value_sort_key(other) == key,
            };
            Ok(Value::Int64(i64::from(found)))
        }
        ScalarFunction::JsonSortKey => match &values[0] {
            Value::Null => Ok(Value::Null),
            // Text that fails to parse (unreachable for real JSON columns)
            // keys as its bytes rather than erroring the whole row.
            Value::Utf8(text) => Ok(Value::Binary(
                crate::json_order::json_sort_key(text).unwrap_or_else(|| text.as_bytes().to_vec()),
            )),
            _ => Err(ExecError::InvalidExpressionType),
        },
        ScalarFunction::TrimPattern { leading, trailing } => {
            let subject = scalar_string(&values[0])?;
            let pattern = scalar_string(&values[1])?;
            let mut result = subject.as_str();
            if !pattern.is_empty() {
                if leading {
                    while let Some(rest) = result.strip_prefix(pattern.as_str()) {
                        result = rest;
                    }
                }
                if trailing {
                    while let Some(rest) = result.strip_suffix(pattern.as_str()) {
                        result = rest;
                    }
                }
            }
            Ok(Value::Utf8(result.to_owned()))
        }
        // MySQL's default TRIM removes the space character only. Rust's trim()
        // removes the whole Unicode whitespace class, so a leading tab used to
        // disappear: HEX(TRIM(CHAR(9))) answered '' where MySQL answers '09'.
        // A binary string trims the 0x20 byte the same way.
        ScalarFunction::Trim => Ok(if let Value::Binary(bytes) = &values[0] {
            Value::Binary(chars_as_bytes(bytes_as_chars(bytes).trim_matches(' ')))
        } else {
            Value::Utf8(scalar_string(&values[0])?.trim_matches(' ').to_owned())
        }),
        // Binary values are counted as raw bytes: LENGTH(geometry) is the
        // stored WKB size (SRID prefix included), and the binary charset
        // makes CHAR_LENGTH the same count. Routing them through the text
        // coercion demanded valid UTF-8 of arbitrary bytes (found by the
        // geometry byte-contract corpus query).
        ScalarFunction::Length => Ok(counted(match &values[0] {
            Value::Binary(bytes) => u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            other => u64::try_from(scalar_string(other)?.len())
                .map_err(|_| ExecError::NumericOverflow)?,
        })),
        ScalarFunction::CharLength => Ok(counted(match &values[0] {
            Value::Binary(bytes) => u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            other => u64::try_from(scalar_string(other)?.chars().count())
                .map_err(|_| ExecError::NumericOverflow)?,
        })),
        ScalarFunction::Replace => {
            let binary = matches!(values[0], Value::Binary(_));
            let string: fn(&Value) -> Result<String, ExecError> =
                if binary { byte_text } else { scalar_string };
            let text = string(&values[0])?;
            let search = string(&values[1])?;
            let replacement = string(&values[2])?;
            if !search.is_empty() && replacement.len() > search.len() {
                // Each match adds the difference, so the result's size is
                // the matches counted before anything is built - counted
                // only when even a match at every position could pass the
                // packet, which keeps the common case at one pass.
                let growth = replacement.len() - search.len();
                let widest = (text.len() / search.len()).saturating_mul(growth);
                if text.len().saturating_add(widest) > packet_limit() {
                    let size = |text: &str| {
                        if binary {
                            text.chars().count()
                        } else {
                            text.len()
                        }
                    };
                    let matches = text.matches(search.as_str()).count();
                    let length = size(&text).saturating_add(
                        matches.saturating_mul(size(&replacement).saturating_sub(size(&search))),
                    );
                    if length > packet_limit() {
                        return Ok(packet_overflow("replace"));
                    }
                }
            }
            let result = if search.is_empty() {
                text
            } else {
                text.replace(&search, &replacement)
            };
            Ok(if binary {
                Value::Binary(chars_as_bytes(&result))
            } else {
                Value::Utf8(result)
            })
        }
        ScalarFunction::Left => {
            let count = saturating_argument(&values[1])?.max(0);
            let count = usize::try_from(count).unwrap_or(usize::MAX);
            if let Value::Binary(bytes) = &values[0] {
                return Ok(Value::Binary(bytes[..count.min(bytes.len())].to_vec()));
            }
            Ok(Value::Utf8(
                scalar_string(&values[0])?.chars().take(count).collect(),
            ))
        }
        ScalarFunction::Right => {
            let count =
                usize::try_from(saturating_argument(&values[1])?.max(0)).unwrap_or(usize::MAX);
            if let Value::Binary(bytes) = &values[0] {
                return Ok(Value::Binary(
                    bytes[bytes.len().saturating_sub(count)..].to_vec(),
                ));
            }
            let value = scalar_string(&values[0])?;
            let skip = value.chars().count().saturating_sub(count);
            Ok(Value::Utf8(value.chars().skip(skip).collect()))
        }
        ScalarFunction::Locate => {
            let binary = matches!(values[1], Value::Binary(_));
            let text = if binary { byte_text } else { scalar_string };
            let needle = text(&values[0])?;
            let haystack = text(&values[1])?;
            let start = values
                .get(2)
                .map(saturating_argument)
                .transpose()?
                .unwrap_or(1);
            Ok(counted(locate_collated(
                &needle, &haystack, start, binary, collation,
            )))
        }
        ScalarFunction::Like { negated, escape } => {
            let binary = binary_operand(&values[0..2]);
            // Binary operands match byte by byte: `_` consumes one byte.
            let (value, pattern) = if binary {
                (byte_text(&values[0])?, byte_text(&values[1])?)
            } else {
                (scalar_string(&values[0])?, scalar_string(&values[1])?)
            };
            // A wildcard pattern can take time quadratic in its operands; the
            // match stops when the statement is cancelled or out of time.
            let matched = like_search(
                &value,
                &pattern,
                escape,
                binary,
                collation,
                &mut crate::execution::InterruptCounter::checked(),
            )?;
            Ok(Value::Boolean(if negated { !matched } else { matched }))
        }
        ScalarFunction::InList { negated } => evaluate_in_list(
            values,
            negated,
            exact_decimal_arguments(argument_types, values.len()),
            collation,
        ),
        ScalarFunction::Between { negated } => evaluate_between(
            values,
            negated,
            exact_decimal_arguments(argument_types, values.len()),
            collation,
        ),
        ScalarFunction::FixedFloatComparison { op, decimals } => {
            let left = mysql_f64(&values[0])?;
            let right = mysql_f64(&values[1])?;
            let threshold = 0.5 * 10_f64.powi(-i32::from(decimals));
            // Equal values compare equal even when subtraction is not finite.
            #[allow(clippy::float_cmp)]
            let equal = left == right || (left - right).abs() < threshold;
            Ok(Value::Boolean(match op {
                BinaryOp::Equal => equal,
                BinaryOp::NotEqual => !equal,
                BinaryOp::Less => !equal && left < right,
                BinaryOp::LessOrEqual => equal || left < right,
                BinaryOp::Greater => !equal && left > right,
                BinaryOp::GreaterOrEqual => equal || left > right,
                _ => return Err(ExecError::InvalidExpressionType),
            }))
        }
        ScalarFunction::JsonColumnCompare { op } => {
            let column = argument_types.first().copied().flatten();
            let Value::Utf8(json) = &values[1] else {
                return Err(ExecError::InvalidExpressionType);
            };
            let ordering = match column
                .and_then(|column| crate::json_field::json_constant_for_column(json, column))
            {
                Some(constant) => crate::json_field::compare_integers(&values[0], &constant),
                None => crate::json_field::integer_json_text(&values[0])
                    .and_then(|text| crate::json_order::json_sort_key(&text))
                    .zip(crate::json_order::json_sort_key(json))
                    .map(|(left, right)| left.cmp(&right)),
            }
            .ok_or(ExecError::InvalidExpressionType)?;
            Ok(Value::Boolean(
                crate::json_field::satisfies(op, ordering)
                    .ok_or(ExecError::InvalidExpressionType)?,
            ))
        }
        ScalarFunction::JsonText => Ok(values[0].clone()),
        ScalarFunction::JsonColumnValue { column } => match &values[0] {
            Value::Utf8(json) => Ok(Value::Utf8(crate::json_field::json_constant_as_stored(
                json, column,
            ))),
            _ => Err(ExecError::InvalidExpressionType),
        },
        ScalarFunction::JsonColumnBetween => {
            // The two comparisons AND-ed, each NULL where its bound or the
            // column is: a NULL bound leaves the other able to decide it.
            if matches!(values[0], Value::Null) {
                return Ok(Value::Null);
            }
            let column = argument_types.first().copied().flatten();
            let stored = |index: usize| match (&values[index], argument_types[index]) {
                (Value::Utf8(json), Some(DataType::Json)) => column
                    .and_then(|column| crate::json_field::json_constant_for_column(json, column)),
                _ => None,
            };
            let real = |index: usize| match (&values[index], argument_types[index]) {
                (Value::Utf8(json), Some(DataType::Json)) => crate::json_field::json_real(json),
                (value, _) => mysql_f64(value).ok(),
            };
            // Both bounds stored: integers. Otherwise all three as doubles,
            // a bound that is stored as what it was stored as (measured:
            // beside YEAR, json 20 is the year 2020 there too).
            let real = |index: usize| {
                stored(index)
                    .and_then(|bound| mysql_f64(&bound).ok())
                    .or_else(|| real(index))
            };
            let integers = !matches!(values[1], Value::Null)
                && !matches!(values[2], Value::Null)
                && stored(1).is_some()
                && stored(2).is_some();
            let side = |index: usize, wanted: fn(Ordering) -> bool| -> Result<Value, ExecError> {
                if matches!(values[index], Value::Null) {
                    return Ok(Value::Null);
                }
                let ordering = if integers {
                    stored(index)
                        .and_then(|bound| crate::json_field::compare_integers(&values[0], &bound))
                } else {
                    real(0)
                        .zip(real(index))
                        .and_then(|(value, bound)| value.partial_cmp(&bound))
                };
                ordering
                    .map(|ordering| Value::Boolean(wanted(ordering)))
                    .ok_or(ExecError::InvalidExpressionType)
            };
            let lower = side(1, Ordering::is_ge)?;
            let upper = side(2, Ordering::is_le)?;
            evaluate_logic(BinaryOp::And, &lower, &upper)
        }
        ScalarFunction::DecimalComparison { op } => {
            let ordering = compare_decimal_values(&values[0], &values[1])?;
            Ok(Value::Boolean(match op {
                BinaryOp::Equal => ordering == Ordering::Equal,
                BinaryOp::NotEqual => ordering != Ordering::Equal,
                BinaryOp::Less => ordering == Ordering::Less,
                BinaryOp::LessOrEqual => ordering != Ordering::Greater,
                BinaryOp::Greater => ordering == Ordering::Greater,
                BinaryOp::GreaterOrEqual => ordering != Ordering::Less,
                _ => return Err(ExecError::InvalidExpressionType),
            }))
        }
        ScalarFunction::Cast(DataType::Year)
        | ScalarFunction::DeclaredCast {
            target: DataType::Year,
            ..
        } => cast_mysql_year(
            &values[0],
            argument_types.first().copied().flatten(),
            values.get(1),
        ),
        ScalarFunction::Cast(target) => {
            if let Some(decimal) = decimal_as_json(target, values, argument_types) {
                return Ok(decimal);
            }
            if let Some(json) = text_as_json(target, values, argument_types) {
                return json;
            }
            if let DataType::Time64 { fsp } = target
                && let Value::Utf8(text) = &values[0]
                && matches!(
                    argument_types.first().copied().flatten(),
                    None | Some(DataType::Utf8 | DataType::Binary)
                )
            {
                return Ok(cast_text_time(text, fsp).map_or(Value::Null, Value::Utf8));
            }
            if let Some(value) = typed_calendar_cast(values, argument_types, target) {
                return Ok(value);
            }
            if let Some(value) = cast_partial_calendar(&values[0], target, values.get(1)) {
                return Ok(value);
            }
            if let Some(value) = cast_temporal_carrier(
                &values[0],
                argument_types.first().copied().flatten(),
                target,
                values.get(1),
            ) {
                return Ok(value);
            }
            if let Some(value) = cast_datetime_precision(&values[0], target, values.get(1)) {
                return Ok(value);
            }
            match cast_scalar(
                &numeric_cast_operand(&values[0], argument_types, target),
                Some(target),
            ) {
                Err(ExecError::NumericOverflow) => saturated_integer_cast(
                    &values[0],
                    argument_types.first().copied().flatten(),
                    target,
                )
                .ok_or(ExecError::NumericOverflow),
                other => other,
            }
        }
        ScalarFunction::DeclaredCast { target, characters } => {
            if let Some(decimal) = decimal_as_json(target, values, argument_types) {
                return Ok(decimal);
            }
            if let Some(json) = text_as_json(target, values, argument_types) {
                return json;
            }
            if let DataType::Time64 { fsp } = target
                && let Value::Utf8(text) = &values[0]
                && matches!(
                    argument_types.first().copied().flatten(),
                    None | Some(DataType::Utf8 | DataType::Binary)
                )
            {
                return Ok(cast_text_time(text, fsp).map_or(Value::Null, Value::Utf8));
            }
            if matches!(target, DataType::Int64 | DataType::UInt64)
                && matches!(argument_types.first(), Some(Some(DataType::Decimal { .. })))
                && !matches!(values[0], Value::Null)
            {
                return cast_decimal_integer(&values[0], target);
            }
            if let Some(value) = typed_calendar_cast(values, argument_types, target) {
                return Ok(value);
            }
            if let Some(value) = cast_partial_calendar(&values[0], target, values.get(1)) {
                return Ok(value);
            }
            if let Some(value) = cast_temporal_carrier(
                &values[0],
                argument_types.first().copied().flatten(),
                target,
                values.get(1),
            ) {
                return Ok(value);
            }
            if let Some(value) = cast_datetime_precision(&values[0], target, values.get(1)) {
                return Ok(value);
            }
            let mut value = match cast_scalar(
                &numeric_cast_operand(&values[0], argument_types, target),
                Some(target),
            ) {
                Err(ExecError::NumericOverflow) => saturated_integer_cast(
                    &values[0],
                    argument_types.first().copied().flatten(),
                    target,
                )
                .ok_or(ExecError::NumericOverflow)?,
                other => other?,
            };
            if let (Some(characters), Value::Utf8(text)) = (characters, &mut value)
                && let Some((offset, _)) = text.char_indices().nth(characters as usize)
            {
                text.truncate(offset);
            }
            // BINARY(n) holds exactly n bytes: a shorter value is padded with
            // zero bytes and a longer one cut. A declared length past the
            // packet cap is NULL, as MySQL answers it - the padding is never
            // built. Without the check, CAST(x AS BINARY(2000000000))
            // allocated two gigabytes for every row it touched.
            if let (Some(bytes), Value::Binary(data)) = (characters, &mut value) {
                if bytes as usize > packet_limit() {
                    return Ok(packet_overflow("cast_as_binary"));
                }
                data.resize(bytes as usize, 0);
            }
            Ok(value)
        }
        ScalarFunction::Abs { decimal } => match &values[0] {
            Value::Int64(signed) => signed
                .checked_abs()
                .map(Value::Int64)
                .ok_or(ExecError::NumericOverflow),
            Value::UInt64(unsigned) => Ok(Value::UInt64(*unsigned)),
            Value::Utf8(text) if decimal => Ok(Value::Utf8(
                text.strip_prefix('-').unwrap_or(text).to_owned(),
            )),
            Value::DecimalAverage(average) if decimal => {
                let text = &average.label;
                Ok(Value::Utf8(
                    text.strip_prefix('-').unwrap_or(text).to_owned(),
                ))
            }
            value => Ok(Value::float64(mysql_f64(value)?.abs())),
        },
        ScalarFunction::Sign => {
            let value = mysql_f64(&values[0])?;
            Ok(Value::Int64(if value > 0.0 {
                1
            } else if value < 0.0 {
                -1
            } else {
                0
            }))
        }
        ScalarFunction::Power => {
            let result = mysql_f64(&values[0])?.powf(mysql_f64(&values[1])?);
            if result.is_finite() {
                Ok(Value::float64(result))
            } else {
                Err(ExecError::NumericOverflow)
            }
        }
        ScalarFunction::Sin
        | ScalarFunction::Cos
        | ScalarFunction::Tan
        | ScalarFunction::Cot
        | ScalarFunction::Asin
        | ScalarFunction::Acos
        | ScalarFunction::Atan
        | ScalarFunction::Atan2
        | ScalarFunction::Degrees
        | ScalarFunction::Radians => {
            let value = mysql_f64(&values[0])?;
            let result = match function {
                ScalarFunction::Sin => value.sin(),
                ScalarFunction::Cos => value.cos(),
                ScalarFunction::Tan => value.tan(),
                ScalarFunction::Cot => 1.0 / value.tan(),
                ScalarFunction::Asin => value.asin(),
                ScalarFunction::Acos => value.acos(),
                ScalarFunction::Atan => value.atan(),
                ScalarFunction::Atan2 => value.atan2(mysql_f64(&values[1])?),
                ScalarFunction::Degrees => value.to_degrees(),
                ScalarFunction::Radians => value.to_radians(),
                _ => unreachable!(),
            };
            if result.is_nan() {
                Ok(Value::Null)
            } else if !result.is_finite() {
                Err(ExecError::NumericOverflow)
            } else {
                Ok(Value::float64(result))
            }
        }
        ScalarFunction::Sqrt => {
            let value = mysql_f64(&values[0])?;
            // MySQL returns NULL outside the domain instead of erroring.
            if value < 0.0 {
                Ok(Value::Null)
            } else {
                Ok(Value::float64(value.sqrt()))
            }
        }
        ScalarFunction::Exp => {
            let result = mysql_f64(&values[0])?.exp();
            if result.is_finite() {
                Ok(Value::float64(result))
            } else {
                Err(ExecError::NumericOverflow)
            }
        }
        ScalarFunction::Ln | ScalarFunction::Log2 | ScalarFunction::Log10 => {
            let value = mysql_f64(&values[0])?;
            if value <= 0.0 {
                return Ok(Value::Null);
            }
            Ok(Value::float64(match function {
                ScalarFunction::Ln => value.ln(),
                ScalarFunction::Log2 => value.log2(),
                _ => value.log10(),
            }))
        }
        ScalarFunction::LogBase => {
            let base = mysql_f64(&values[0])?;
            let value = mysql_f64(&values[1])?;
            if base <= 0.0 || (base - 1.0).abs() < f64::EPSILON || value <= 0.0 {
                return Ok(Value::Null);
            }
            Ok(Value::float64(value.log(base)))
        }
        ScalarFunction::Truncate { decimal } => {
            // An integer keeps its type, and cutting digits left of the point
            // is exact: a double cannot hold every 64-bit integer.
            let integer = match values[0] {
                Value::Int64(value) => Some(i128::from(value)),
                Value::UInt64(value) => Some(i128::from(value)),
                _ => None,
            };
            if let Some(input) = integer {
                let digits = mysql_decimals(&values[1])?;
                let truncated = if digits < 0 {
                    u32::try_from(digits.unsigned_abs())
                        .ok()
                        .and_then(|power| 10_i128.checked_pow(power))
                        .map_or(0, |factor| input / factor * factor)
                } else {
                    input
                };
                return match values[0] {
                    Value::UInt64(_) => u64::try_from(truncated)
                        .map(Value::UInt64)
                        .map_err(|_| ExecError::NumericOverflow),
                    _ => i64::try_from(truncated)
                        .map(Value::Int64)
                        .map_err(|_| ExecError::NumericOverflow),
                };
            }
            if decimal && let Value::Utf8(text) = &values[0] {
                let digits = mysql_decimals(&values[1])?;
                let input_scale = i64::try_from(
                    text.rsplit_once('.')
                        .map_or(0, |(_, fraction)| fraction.len()),
                )
                .map_err(|_| ExecError::NumericOverflow)?;
                // Same declared-scale cap as ROUND: TRUNCATE(1/3, 6) is
                // 0.3333, the argument's scale-4 type bounding the render.
                let declared_cap = declared_render_cap(argument_types, input_scale);
                let render_scale = u8::try_from(digits.clamp(0, declared_cap))
                    .map_err(|_| ExecError::NumericOverflow)?;
                if let Some(wide) = wide_decimal_scale(text, input_scale)? {
                    return round_decimal_wide(text, wide, digits, render_scale, false, data_type);
                }
                let units = pintail_types::parse_decimal_rounded(
                    text,
                    u8::try_from(input_scale).unwrap_or(30),
                )
                .ok_or(ExecError::NumericOverflow)?;
                let drop = u32::try_from(input_scale - i64::from(render_scale))
                    .unwrap_or(0)
                    .min(38);
                let factor = 10_i128
                    .checked_pow(drop)
                    .ok_or(ExecError::NumericOverflow)?;
                // i128 division truncates toward zero — TRUNCATE's contract.
                let mut units = units / factor;
                if digits < 0 {
                    let zeroed = u32::try_from(digits.saturating_neg().min(38)).unwrap_or(38);
                    let zero_factor = 10_i128
                        .checked_pow(zeroed)
                        .ok_or(ExecError::NumericOverflow)?;
                    units = units / zero_factor * zero_factor;
                }
                return rendered_decimal(units, render_scale, data_type);
            }
            let value = mysql_f64(&values[0])?;
            let digits = mysql_i64(&values[1])?;
            // The power of ten as the double nearest it, infinite past the
            // double range in either direction of `digits`.
            let factor = format!("1e{}", digits.unsigned_abs().min(400))
                .parse::<f64>()
                .unwrap_or(f64::INFINITY);
            let truncated = if digits < 0 {
                // Every digit left of the point cut: nothing remains.
                if factor.is_infinite() {
                    0.0
                } else {
                    (value / factor).trunc() * factor
                }
            } else if factor.is_infinite() || (value * factor).is_infinite() {
                // More decimals than the double has.
                value
            } else {
                (value * factor).trunc() / factor
            };
            if truncated.is_finite() {
                Ok(Value::float64(truncated))
            } else {
                Err(ExecError::NumericOverflow)
            }
        }
        ScalarFunction::Greatest { decimal } | ScalarFunction::Least { decimal } => {
            let greatest = matches!(function, ScalarFunction::Greatest { .. });
            let has_time = argument_types
                .iter()
                .any(|ty| matches!(ty, Some(DataType::Time64 { .. })));
            let all_time = has_time
                && argument_types
                    .iter()
                    .all(|ty| ty.is_none() || matches!(ty, Some(DataType::Time64 { .. })));
            let mut best: Option<&Value> = None;
            for value in values {
                if matches!(value, Value::Null) {
                    // MySQL: NULL poisons GREATEST/LEAST.
                    return Ok(Value::Null);
                }
                best = Some(match best {
                    None => value,
                    Some(current) => {
                        let ordering = if all_time {
                            compare_decimal_values(
                                &time_as_number(value),
                                &time_as_number(current),
                            )?
                        } else if has_time {
                            compare_utf8_mysql(
                                &scalar_string(value)?,
                                &scalar_string(current)?,
                                collation,
                            )
                        } else if decimal {
                            compare_decimal_values(value, current)?
                        } else {
                            compare_mysql(value, current, collation)?
                        };
                        if (ordering == Ordering::Greater) == greatest {
                            value
                        } else {
                            current
                        }
                    }
                });
            }
            let best = best.cloned().unwrap_or(Value::Null);
            if has_time && !all_time {
                Ok(Value::Utf8(scalar_string(&best)?))
            } else {
                Ok(best)
            }
        }
        ScalarFunction::ConcatWs => {
            if matches!(values[0], Value::Null) {
                return Ok(Value::Null);
            }
            // A binary argument makes the result a binary string, joined byte
            // for byte.
            let binary = binary_operand(values);
            let text: fn(&Value) -> Result<String, ExecError> =
                if binary { byte_text } else { scalar_string };
            let separator = text(&values[0])?;
            let parts = values[1..]
                .iter()
                .filter(|value| !matches!(value, Value::Null))
                .map(text)
                .collect::<Result<Vec<_>, _>>()?;
            // MySQL measures each join before making it: the first part
            // with a separator after it, then each part with the separator
            // before it. The result is the last of those, except a single
            // part, which is refused when it and one separator would not fit.
            let size = |text: &str| {
                if binary {
                    text.chars().count()
                } else {
                    text.len()
                }
            };
            let separator_size = size(&separator);
            let joined_size = parts
                .iter()
                .map(|part| size(part))
                .fold(0_usize, usize::saturating_add)
                .saturating_add(separator_size.saturating_mul(parts.len().saturating_sub(1)));
            let measured = if parts.len() == 1 {
                joined_size.saturating_add(separator_size)
            } else {
                joined_size
            };
            if measured > packet_limit() {
                return Ok(packet_overflow("concat_ws"));
            }
            let joined = parts.join(&separator);
            Ok(if binary {
                Value::Binary(chars_as_bytes(&joined))
            } else {
                Value::Utf8(joined)
            })
        }
        ScalarFunction::Reverse => Ok(Value::Utf8(
            scalar_string(&values[0])?.chars().rev().collect(),
        )),
        ScalarFunction::Repeat => {
            let text = scalar_string(&values[0])?;
            Ok(mysql_repeat(
                "repeat",
                &text,
                count_argument(&values[1], argument_types.get(1).copied().flatten())?,
            ))
        }
        ScalarFunction::Insert => {
            // The subject determines the charset. The initial position check
            // uses its byte length, then positions address characters. Thus a
            // multibyte subject can accept an append position that ASCII cannot.
            let binary = matches!(values[0], Value::Binary(_));
            let string: fn(&Value) -> Result<String, ExecError> =
                if binary { byte_text } else { scalar_string };
            let result_value = |text: String| {
                if binary {
                    Value::Binary(chars_as_bytes(&text))
                } else {
                    Value::Utf8(text)
                }
            };
            let text = string(&values[0])?;
            let position = saturating_argument(&values[1])?;
            let length = saturating_argument(&values[2])?;
            let replacement = string(&values[3])?;
            let characters: Vec<char> = text.chars().collect();
            let total = i64::try_from(characters.len()).map_err(|_| ExecError::NumericOverflow)?;
            let byte_length = if binary {
                total
            } else {
                i64::try_from(text.len()).map_err(|_| ExecError::NumericOverflow)?
            };
            if position < 1 || position > byte_length || position.saturating_sub(1) > total {
                return Ok(result_value(text));
            }
            let start = position - 1;
            let end = if length < 0 {
                total
            } else {
                start.saturating_add(length).min(total)
            };
            let (start, end) = (
                usize::try_from(start).map_err(|_| ExecError::NumericOverflow)?,
                usize::try_from(end).map_err(|_| ExecError::NumericOverflow)?,
            );
            // A binary string's characters are its bytes.
            let size = |characters: &[char]| -> usize {
                if binary {
                    characters.len()
                } else {
                    characters
                        .iter()
                        .map(|character| character.len_utf8())
                        .sum()
                }
            };
            let replaced = if binary {
                replacement.chars().count()
            } else {
                replacement.len()
            };
            let length = size(&characters[..start])
                .saturating_add(replaced)
                .saturating_add(size(&characters[end..]));
            if length > packet_limit() {
                return Ok(packet_overflow("insert"));
            }
            let mut result: String = characters[..start].iter().collect();
            result.push_str(&replacement);
            result.extend(&characters[end..]);
            Ok(result_value(result))
        }
        ScalarFunction::Space => Ok(mysql_repeat(
            "space",
            " ",
            count_argument(&values[0], argument_types.first().copied().flatten())?,
        )),
        ScalarFunction::Lpad | ScalarFunction::Rpad => {
            // The subject determines whether lengths count bytes or characters.
            let binary = matches!(values[0], Value::Binary(_));
            let text: fn(&Value) -> Result<String, ExecError> =
                if binary { byte_text } else { scalar_string };
            let padded = mysql_pad(
                &text(&values[0])?,
                count_argument(&values[1], argument_types.get(1).copied().flatten())?,
                &text(&values[2])?,
                matches!(function, ScalarFunction::Lpad),
                pad_character_width(&values[0], collation),
            );
            Ok(match padded {
                Value::Utf8(padded) if binary => Value::Binary(chars_as_bytes(&padded)),
                padded => padded,
            })
        }
        ScalarFunction::Instr => {
            let binary = matches!(values[0], Value::Binary(_));
            let text = if binary { byte_text } else { scalar_string };
            let haystack = text(&values[0])?;
            let needle = text(&values[1])?;
            Ok(counted(locate_collated(
                &needle, &haystack, 1, binary, collation,
            )))
        }
        ScalarFunction::FindInSet if binary_operand(values) => {
            let bytes = |value: &Value| -> Result<Vec<u8>, ExecError> {
                match value {
                    Value::Binary(bytes) => Ok(bytes.clone()),
                    _ => Ok(scalar_string(value)?.into_bytes()),
                }
            };
            let needle = bytes(&values[0])?;
            let list = bytes(&values[1])?;
            let position = if needle.contains(&b',') || list.is_empty() {
                0
            } else {
                list.split(|byte| *byte == b',')
                    .position(|entry| entry == needle)
                    .map_or(0, |index| index as u64 + 1)
            };
            Ok(counted(position))
        }
        ScalarFunction::FindInSet => {
            let needle = scalar_string(&values[0])?;
            let list = scalar_string(&values[1])?;
            if needle.contains(',') {
                return Ok(counted(0));
            }
            let position = list
                .split(',')
                .position(|entry| compare_utf8_mysql(entry, &needle, collation) == Ordering::Equal)
                .map_or(0, |index| index as u64 + 1);
            Ok(counted(if list.is_empty() { 0 } else { position }))
        }
        ScalarFunction::Ascii => Ok(counted(match &values[0] {
            Value::Binary(bytes) => bytes.first().copied().map_or(0, u64::from),
            value => scalar_string(value)?.bytes().next().map_or(0, u64::from),
        })),
        ScalarFunction::Ord => {
            let text = scalar_string(&values[0])?;
            let Some(first) = text.chars().next() else {
                return Ok(counted(0));
            };
            // MySQL: the leading character's bytes read big-endian.
            let mut buffer = [0_u8; 4];
            let encoded = first.encode_utf8(&mut buffer).as_bytes();
            Ok(counted(encoded.iter().fold(0_u64, |total, byte| {
                total.wrapping_mul(256).wrapping_add(u64::from(*byte))
            })))
        }
        ScalarFunction::Hex
            if matches!(argument_types.first(), Some(Some(DataType::Decimal { .. }))) =>
        {
            let Value::Int64(integer) = cast_decimal_integer(&values[0], DataType::Int64)? else {
                return Err(ExecError::InvalidExpressionType);
            };
            Ok(Value::Utf8(format!("{integer:X}")))
        }
        ScalarFunction::Hex => match &values[0] {
            Value::Int64(signed) => Ok(Value::Utf8(format!("{signed:X}"))),
            Value::UInt64(unsigned) => Ok(Value::Utf8(format!("{unsigned:X}"))),
            Value::Binary(bytes) => Ok(Value::Utf8(hex_upper(bytes))),
            value => Ok(Value::Utf8(hex_upper(scalar_string(value)?.as_bytes()))),
        },
        ScalarFunction::Sha1 => {
            use sha1::Digest as _;
            let digest = match &values[0] {
                Value::Binary(bytes) => sha1::Sha1::digest(bytes),
                value => sha1::Sha1::digest(scalar_string(value)?.as_bytes()),
            };
            Ok(Value::Utf8(hex_lower(&digest)))
        }
        ScalarFunction::Sha2 => {
            use sha2::Digest as _;
            let input = match &values[0] {
                Value::Binary(bytes) => bytes.clone(),
                value => scalar_string(value)?.into_bytes(),
            };
            let digest = match mysql_i64(&values[1])? {
                224 => hex_lower(&sha2::Sha224::digest(&input)),
                0 | 256 => hex_lower(&sha2::Sha256::digest(&input)),
                384 => hex_lower(&sha2::Sha384::digest(&input)),
                512 => hex_lower(&sha2::Sha512::digest(&input)),
                // MySQL answers NULL for any other width.
                _ => return Ok(Value::Null),
            };
            Ok(Value::Utf8(digest))
        }
        ScalarFunction::BitNot => match &values[0] {
            Value::Binary(bytes) => Ok(Value::Binary(bytes.iter().map(|byte| !byte).collect())),
            value => Ok(bit_pattern(value)?.map_or(Value::Null, |bits| Value::UInt64(!bits))),
        },
        ScalarFunction::BitCount => match &values[0] {
            Value::Binary(bytes) => Ok(counted(
                bytes.iter().map(|byte| u64::from(byte.count_ones())).sum(),
            )),
            value => Ok(bit_pattern(value)?
                .map_or(Value::Null, |bits| counted(u64::from(bits.count_ones())))),
        },
        ScalarFunction::Crc32 => {
            let input = match &values[0] {
                Value::Binary(bytes) => bytes.clone(),
                value => scalar_string(value)?.into_bytes(),
            };
            Ok(Value::UInt64(u64::from(crc32fast::hash(&input))))
        }
        ScalarFunction::UserVariableRead | ScalarFunction::UserVariableAssign => {
            unreachable!("variables evaluate with statement state")
        }
        ScalarFunction::UuidShort => {
            use std::sync::{
                OnceLock,
                atomic::{AtomicU64, Ordering as AtomicOrdering},
            };
            static NEXT: OnceLock<AtomicU64> = OnceLock::new();
            let sequence = NEXT.get_or_init(|| {
                let seconds = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |elapsed| elapsed.as_secs());
                AtomicU64::new((1_u64 << 56) | ((seconds & 0xffff_ffff) << 24))
            });
            sequence
                .try_update(
                    AtomicOrdering::Relaxed,
                    AtomicOrdering::Relaxed,
                    |current| current.checked_add(1),
                )
                .map(Value::UInt64)
                .map_err(|_| ExecError::NumericOverflow)
        }
        ScalarFunction::Uuid => {
            // Version-4 layout from the same generator RAND uses. MySQL
            // emits time-based version-1 values; both are opaque unique
            // identifiers, and nothing byte-exact can hold for either.
            let bytes: [u8; 16] = rand::random();
            let mut bytes = bytes;
            bytes[6] = (bytes[6] & 0x0f) | 0x40;
            bytes[8] = (bytes[8] & 0x3f) | 0x80;
            let hex = hex_lower(&bytes);
            Ok(Value::Utf8(format!(
                "{}-{}-{}-{}-{}",
                &hex[0..8],
                &hex[8..12],
                &hex[12..16],
                &hex[16..20],
                &hex[20..32]
            )))
        }
        ScalarFunction::Bin => Ok(Value::Utf8(format!(
            "{:b}",
            mysql_i64(&values[0])?.cast_unsigned()
        ))),
        ScalarFunction::Oct => Ok(Value::Utf8(format!(
            "{:o}",
            mysql_i64(&values[0])?.cast_unsigned()
        ))),
        ScalarFunction::InetAton => {
            // MySQL accepts the classful 1-4 part shorthands: the LAST part
            // fills the remaining bytes ('1.2.3' is 1.2.0.3), but every
            // written component must still fit in one byte.
            let text = scalar_string(&values[0])?;
            let parts = text.split('.').collect::<Vec<_>>();
            if parts.is_empty() || parts.len() > 4 {
                return Ok(Value::Null);
            }
            let tail_bytes = 4 - (parts.len() - 1);
            let mut address: u64 = 0;
            for (index, part) in parts.iter().enumerate() {
                let last = index == parts.len() - 1;
                if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Ok(Value::Null);
                }
                let Ok(value) = part.parse::<u8>() else {
                    return Ok(Value::Null);
                };
                let value = u64::from(value);
                if last {
                    address = (address << (8 * tail_bytes)) | value;
                } else {
                    address = (address << 8) | value;
                }
            }
            Ok(Value::UInt64(address))
        }
        ScalarFunction::Inet6Aton => {
            Ok(address::address_bytes(&scalar_bytes(&values[0])?)
                .map_or(Value::Null, Value::Binary))
        }
        // Only a binary string is an address; text and numbers are not
        // read as one, whatever their bytes.
        ScalarFunction::Inet6Ntoa => Ok(match &values[0] {
            Value::Binary(bytes) => address::address_text(bytes).map_or(Value::Null, Value::Utf8),
            _ => Value::Null,
        }),
        ScalarFunction::IsIpv4 => Ok(Value::Int64(i64::from(
            address::ipv4_bytes(&scalar_bytes(&values[0])?).is_some(),
        ))),
        ScalarFunction::IsIpv6 => Ok(Value::Int64(i64::from(
            address::ipv6_bytes(&scalar_bytes(&values[0])?).is_some(),
        ))),
        ScalarFunction::IsIpv4Compat => Ok(Value::Int64(i64::from(address::ipv4_compatible(
            &scalar_bytes(&values[0])?,
        )))),
        ScalarFunction::IsIpv4Mapped => Ok(Value::Int64(i64::from(address::ipv4_mapped(
            &scalar_bytes(&values[0])?,
        )))),
        ScalarFunction::IsUuid => Ok(Value::Int64(i64::from(
            uuid_bytes(&scalar_bytes(&values[0])?).is_some(),
        ))),
        ScalarFunction::UuidToBin => {
            let mut bytes = uuid_bytes(&scalar_bytes(&values[0])?)
                .ok_or(ExecError::WrongArguments("uuid_to_bin"))?;
            if values.get(1).map(mysql_f64).transpose()?.unwrap_or(0.0) != 0.0 {
                // Time-high, time-mid, time-low: the slowest-changing first.
                bytes[..8].rotate_left(4);
                bytes[..4].rotate_left(2);
            }
            Ok(Value::Binary(bytes.to_vec()))
        }
        ScalarFunction::BinToUuid => {
            let mut bytes: [u8; 16] = scalar_bytes(&values[0])?
                .as_slice()
                .try_into()
                .map_err(|_| ExecError::WrongArguments("bin_to_uuid"))?;
            if values.get(1).map(mysql_f64).transpose()?.unwrap_or(0.0) != 0.0 {
                bytes[..4].rotate_left(2);
                bytes[..8].rotate_left(4);
            }
            let digits = b"0123456789abcdef";
            let mut text = String::with_capacity(36);
            for (index, byte) in bytes.iter().enumerate() {
                if matches!(index, 4 | 6 | 8 | 10) {
                    text.push('-');
                }
                text.push(char::from(digits[usize::from(byte >> 4)]));
                text.push(char::from(digits[usize::from(byte & 0x0f)]));
            }
            Ok(Value::Utf8(text))
        }
        ScalarFunction::InetNtoa => {
            let number = mysql_i64(&values[0])?;
            let Ok(address) = u32::try_from(number) else {
                return Ok(Value::Null);
            };
            let octets = address.to_be_bytes();
            Ok(Value::Utf8(format!(
                "{}.{}.{}.{}",
                octets[0], octets[1], octets[2], octets[3]
            )))
        }
        ScalarFunction::Md5 => {
            let digest = match &values[0] {
                Value::Binary(bytes) => Md5::digest(bytes),
                value => Md5::digest(scalar_string(value)?.as_bytes()),
            };
            Ok(Value::Utf8(format!("{digest:x}")))
        }
        ScalarFunction::Unhex => {
            let text = scalar_string(&values[0])?;
            Ok(unhex(&text).map_or(Value::Null, Value::Binary))
        }
        ScalarFunction::Elt => {
            let index = mysql_i64(&values[0])?;
            if index < 1 {
                return Ok(Value::Null);
            }
            match values.get(usize::try_from(index).unwrap_or(usize::MAX)) {
                Some(Value::Null) | None => Ok(Value::Null),
                Some(value) => Ok(Value::Utf8(scalar_string(value)?)),
            }
        }
        ScalarFunction::Field => {
            if matches!(values[0], Value::Null) {
                return Ok(counted(0));
            }
            let needle = scalar_string(&values[0])?;
            for (index, value) in values[1..].iter().enumerate() {
                if !matches!(value, Value::Null)
                    && compare_utf8_mysql(&scalar_string(value)?, &needle, collation)
                        == Ordering::Equal
                {
                    return Ok(counted(index as u64 + 1));
                }
            }
            Ok(counted(0))
        }
        ScalarFunction::Format => {
            // MySQL rounds the decimal text half away from zero: FORMAT(4.55, 1)
            // is 4.6, which rounding the nearest double would not give. A
            // DOUBLE is first rendered at fifteen decimals, as MySQL does.
            // The decimals are read as 32 bits, whatever is above them
            // dropped: 4294967298 is 2.
            let decimals = match &values[1] {
                Value::UInt64(decimals) => decimals.cast_signed(),
                // Its digits, where a double would drop those past 2^53.
                Value::Utf8(text) if let Some(whole) = exact_integer_prefix(text) => {
                    let bounds = i128::from(i64::MIN)..=i128::from(i64::MAX);
                    i64::try_from(whole.clamp(*bounds.start(), *bounds.end())).expect("clamped")
                }
                decimals => saturating_argument(decimals)?,
            };
            let decimals = (decimals << 32) >> 32;
            let scale = u8::try_from(decimals.clamp(0, 30)).expect("clamped to u8 range");
            let text = match &values[0] {
                Value::Utf8(text) | Value::Enum { label: text, .. } => text.trim().to_owned(),
                Value::DecimalAverage(average) => {
                    let text = &average.label;
                    text.trim().to_owned()
                }
                Value::Int64(number) => number.to_string(),
                Value::UInt64(number) => number.to_string(),
                Value::Boolean(flag) => u8::from(*flag).to_string(),
                other => double_digits(mysql_f64(other)?),
            };
            let style = match values.get(2) {
                Some(locale) => NumberStyle::of_locale(&scalar_string(locale)?),
                None => NumberStyle::EN_US,
            };
            let units = pintail_types::parse_decimal_rounded(&text, scale).or_else(|| {
                pintail_types::parse_decimal_rounded(
                    &format!("{:.15}", parse_mysql_number(&text)),
                    scale,
                )
            });
            if let Some(units) = units {
                return Ok(Value::Utf8(format_grouped(units, scale, style)));
            }
            // More digits than an integer of units holds: an exact number
            // as it is written, anything else as the double it reads as,
            // which stops at the largest one.
            let plain = text
                .strip_prefix(['-', '+'])
                .unwrap_or(&text)
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'.');
            let text = if plain {
                text
            } else {
                double_digits(parse_mysql_number(&text).clamp(f64::MIN, f64::MAX))
            };
            format_grouped_digits(&text, scale, style)
                .map(Value::Utf8)
                .ok_or(ExecError::NumericOverflow)
        }
        ScalarFunction::ToBase64 => {
            let bytes = match &values[0] {
                Value::Binary(bytes) => bytes.clone(),
                value => scalar_string(value)?.into_bytes(),
            };
            // MySQL breaks the encoding every 76 characters, so a 58-byte
            // subject encodes to 81 characters rather than 80. The length,
            // breaks included, is known before encoding.
            let characters = bytes.len().div_ceil(3).saturating_mul(4);
            let length = characters.saturating_add(characters.saturating_sub(1) / 76);
            if length > packet_limit() {
                return Ok(packet_overflow("to_base64"));
            }
            let encoded = base64_encode(&bytes);
            let mut wrapped = String::with_capacity(encoded.len() + encoded.len() / 76);
            for (index, chunk) in encoded.as_bytes().chunks(76).enumerate() {
                if index > 0 {
                    wrapped.push('\n');
                }
                wrapped.push_str(std::str::from_utf8(chunk).unwrap_or_default());
            }
            Ok(Value::Utf8(wrapped))
        }
        ScalarFunction::FromBase64 => {
            let text = scalar_string(&values[0])?;
            Ok(base64_decode(&text).map_or(Value::Null, Value::Binary))
        }
        ScalarFunction::Round { decimal } => {
            if matches!(values[0], Value::Int64(_) | Value::UInt64(_)) {
                let digits = values.get(1).map(mysql_decimals).transpose()?.unwrap_or(0);
                if digits >= 0 {
                    return Ok(values[0].clone());
                }
                let input = match values[0] {
                    Value::Int64(value) => i128::from(value),
                    Value::UInt64(value) => i128::from(value),
                    _ => unreachable!(),
                };
                let rounded = if let Some(factor) = u32::try_from(digits.saturating_neg())
                    .ok()
                    .and_then(|power| 10_i128.checked_pow(power))
                {
                    let magnitude = (input.abs() + factor / 2) / factor * factor;
                    if input < 0 { -magnitude } else { magnitude }
                } else {
                    0
                };
                return match values[0] {
                    Value::UInt64(_) => u64::try_from(rounded)
                        .map(Value::UInt64)
                        .map_err(|_| ExecError::NumericOverflow),
                    _ => i64::try_from(rounded)
                        .map(Value::Int64)
                        .map_err(|_| ExecError::NumericOverflow),
                };
            }
            if decimal && let Value::Utf8(text) = &values[0] {
                let digits = values.get(1).map(mysql_decimals).transpose()?.unwrap_or(0);
                let input_scale = i64::try_from(
                    text.rsplit_once('.')
                        .map_or(0, |(_, fraction)| fraction.len()),
                )
                .map_err(|_| ExecError::NumericOverflow)?;
                // MySQL keeps min(declared scale, digit count) fraction
                // digits — an operand materialized at its wider internal
                // precision still renders at its declared type's scale;
                // negative digit counts zero whole-number positions.
                let declared_cap = declared_render_cap(argument_types, input_scale);
                let render_scale = u8::try_from(digits.clamp(0, declared_cap))
                    .map_err(|_| ExecError::NumericOverflow)?;
                if let Some(wide) = wide_decimal_scale(text, input_scale)? {
                    return round_decimal_wide(text, wide, digits, render_scale, true, data_type);
                }
                let units = if digits < 0 {
                    let zeroed = u32::try_from(digits.saturating_neg().min(38)).unwrap_or(38);
                    let input_scale =
                        u8::try_from(input_scale).map_err(|_| ExecError::NumericOverflow)?;
                    let raw_units = pintail_types::parse_decimal_rounded(text, input_scale)
                        .ok_or(ExecError::NumericOverflow)?;
                    let Some(factor) = 10_i128.checked_pow(zeroed + u32::from(input_scale)) else {
                        // The rounding quantum is larger than any DECIMAL(38)
                        // magnitude, so the exact result is necessarily zero.
                        return cast_scalar(&Value::Utf8("0".to_owned()), data_type);
                    };
                    let half = factor / 2;
                    let magnitude = raw_units
                        .unsigned_abs()
                        .checked_add(half.unsigned_abs())
                        .ok_or(ExecError::NumericOverflow)?
                        / factor.unsigned_abs()
                        * factor.unsigned_abs();
                    let magnitude =
                        i128::try_from(magnitude).map_err(|_| ExecError::NumericOverflow)?;
                    let scale_factor = 10_i128
                        .checked_pow(u32::from(input_scale))
                        .ok_or(ExecError::NumericOverflow)?;
                    let magnitude = magnitude / scale_factor;
                    if raw_units < 0 { -magnitude } else { magnitude }
                } else {
                    pintail_types::parse_decimal_rounded(text, render_scale)
                        .ok_or(ExecError::NumericOverflow)?
                };
                return rendered_decimal(units, render_scale, data_type);
            }
            let value = mysql_f64(&values[0])?;
            let decimals = values.get(1).map(mysql_decimals).transpose()?.unwrap_or(0);
            let decimals =
                i32::try_from(decimals.clamp(-308, 308)).map_err(|_| ExecError::NumericOverflow)?;
            // MySQL rounds an APPROXIMATE operand to nearest-even, deferring
            // to the C library, and only exact operands round half away from
            // zero. Rust's f64::round is half-away-from-zero, so ROUND(25E-1)
            // answered 3 where MySQL answers 2. The exact path above keeps
            // half-away-from-zero, which is why ROUND(2.5) is still 3.
            let rounded = if decimals >= 0 {
                let factor = 10_f64.powi(decimals);
                let scaled = value * factor;
                if scaled.is_finite() {
                    scaled.round_ties_even() / factor
                } else {
                    value
                }
            } else {
                let factor = 10_f64.powi(-decimals);
                (value / factor).round_ties_even() * factor
            };
            if rounded.is_finite() {
                Ok(Value::float64(rounded))
            } else {
                Err(ExecError::NumericOverflow)
            }
        }
        ScalarFunction::Ceil { decimal } => {
            if matches!(values[0], Value::Int64(_) | Value::UInt64(_)) {
                return Ok(values[0].clone());
            }
            if decimal && let Value::Utf8(text) = &values[0] {
                return decimal_integer_bound(text, true, data_type);
            }
            let value = mysql_f64(&values[0])?.ceil();
            if value.is_finite() {
                Ok(Value::float64(value))
            } else {
                Err(ExecError::NumericOverflow)
            }
        }
        ScalarFunction::Floor { decimal } => {
            if matches!(values[0], Value::Int64(_) | Value::UInt64(_)) {
                return Ok(values[0].clone());
            }
            if decimal && let Value::Utf8(text) = &values[0] {
                return decimal_integer_bound(text, false, data_type);
            }
            let value = mysql_f64(&values[0])?.floor();
            if value.is_finite() {
                Ok(Value::float64(value))
            } else {
                Err(ExecError::NumericOverflow)
            }
        }
        ScalarFunction::TimestampDiff { .. } | ScalarFunction::TimestampDiffMicros => {
            let unit = match function {
                ScalarFunction::TimestampDiff { unit } => Some(unit),
                _ => None,
            };
            // A day past its month's end, stored or written under
            // ALLOW_INVALID_DATES, counts as the day it runs into for days
            // and clock units, and as its own fields for months and years.
            // A zero month or day is refused.
            let written = allows_invalid_dates(values.get(2));
            let moment = |index: usize| {
                let text = scalar_string(&values[index])?;
                match parse_mysql_datetime(&text) {
                    Ok(value) => Ok((value, None)),
                    Err(error) if written || stored_temporal(argument_types, index) => {
                        let rolled = stored_datetime(text.trim()).map_err(|_| error)?;
                        Ok((rolled, temporal::stored_calendar(text.trim())))
                    }
                    Err(error) => Err(error),
                }
            };
            let (from, from_fields) = moment(0)?;
            let (to, to_fields) = moment(1)?;
            let Some(unit) = unit else {
                return Ok(Value::Int64(temporal::elapsed_micros(from, to)));
            };
            if matches!(unit, IntervalUnit::Month | IntervalUnit::Year)
                && (from_fields.is_some() || to_fields.is_some())
            {
                let fields = |value: NaiveDateTime, written: Option<[u32; 7]>| {
                    let [year, month, day] = written.map_or(
                        [
                            u32::try_from(value.year()).unwrap_or(0),
                            value.month(),
                            value.day(),
                        ],
                        |[year, month, day, ..]| [year, month, day],
                    );
                    (i64::from(year) * 12 + i64::from(month), day, value.time())
                };
                let (from, to) = (fields(from, from_fields), fields(to, to_fields));
                let (early, late, sign) = if to >= from {
                    (from, to, 1)
                } else {
                    (to, from, -1)
                };
                let months =
                    sign * (late.0 - early.0 - i64::from((late.1, late.2) < (early.1, early.2)));
                return Ok(Value::Int64(if unit == IntervalUnit::Year {
                    months / 12
                } else {
                    months
                }));
            }
            Ok(Value::Int64(timestamp_diff(from, to, unit)))
        }
        ScalarFunction::Now => Ok(Value::Utf8(
            Local::now()
                .naive_local()
                .format("%Y-%m-%d %H:%M:%S")
                .to_string(),
        )),
        ScalarFunction::CurrentDate => Ok(Value::Utf8(Local::now().format("%Y-%m-%d").to_string())),
        ScalarFunction::Date => {
            // Policy bit 4 marks a source TIMESTAMP column, whose zero value
            // is NULL under NO_ZERO_DATE (bit 0) where a zero DATE or
            // DATETIME column stays the zero date.
            if let Some(Value::UInt64(policy)) = values.get(1)
                && policy & 0b1_0001 == 0b1_0001
                && let Value::Utf8(text) = &values[0]
                && text.starts_with("0000-00-00")
                && !text.bytes().any(|byte| (b'1'..=b'9').contains(&byte))
            {
                return Ok(Value::Null);
            }
            if let Some(value) = cast_temporal_carrier(
                &values[0],
                argument_types.first().copied().flatten(),
                DataType::Date32,
                values.get(1),
            ) {
                return Ok(value);
            }
            if let Some(value) = cast_partial_calendar(&values[0], DataType::Date32, values.get(1))
            {
                return Ok(value);
            }
            let text = scalar_string(&values[0])?;
            if let Some((date, _)) = canonical_temporal(&text) {
                return Ok(Value::Utf8(date.to_owned()));
            }
            Ok(Value::Utf8(
                parse_mysql_datetime(&text)?
                    .date()
                    .format("%Y-%m-%d")
                    .to_string(),
            ))
        }
        ScalarFunction::Time => {
            if let Some(value) = cast_temporal_carrier(
                &values[0],
                argument_types.first().copied().flatten(),
                data_type.unwrap_or(DataType::Time64 { fsp: 0 }),
                None,
            ) {
                return Ok(value);
            }
            let fsp = match data_type {
                Some(DataType::Time64 { fsp }) => fsp,
                _ => 0,
            };
            Ok(cast_text_time(&scalar_string(&values[0])?, fsp).map_or(Value::Null, Value::Utf8))
        }

        ScalarFunction::DatePart(part) => {
            let lenient = stored_temporal(argument_types, 0) || allows_invalid_dates(values.get(1));
            if lenient
                && let Value::Utf8(text) = &values[0]
                && let Some((date, _)) = canonical_temporal_parts_policy(text, true, true)
            {
                let digits = match part {
                    DatePart::Year => Some(&date[..4]),
                    DatePart::Month => Some(&date[5..7]),
                    DatePart::Day => Some(&date[8..]),
                    _ => None,
                };
                if let Some(digits) = digits {
                    return Ok(Value::Int64(
                        digits.parse().map_err(|_| ExecError::InvalidDateTime)?,
                    ));
                }
            }
            // An integer argument is a packed date (YYYYMMDD) or, for the
            // time-of-day parts, a packed time (HHMMSS). A YEAR also arrives as
            // an integer and is not packed.
            let integer = matches!(
                argument_types.first().copied().flatten(),
                None | Some(
                    DataType::Int8
                        | DataType::Int16
                        | DataType::Int32
                        | DataType::Int64
                        | DataType::UInt8
                        | DataType::UInt16
                        | DataType::UInt32
                        | DataType::UInt64
                )
            );
            // The hour, minute and second of text are those of the TIME it
            // reads as.
            if matches!(part, DatePart::Hour | DatePart::Minute | DatePart::Second)
                && let Value::Utf8(text) = &values[0]
                && written_text(argument_types, 0)
            {
                return Ok(text_clock_part(text, part));
            }
            let part_value = match temporal::date_part_of(&values[0], integer, part) {
                Ok(value) => value,
                Err(error) => {
                    let text = scalar_string(&values[0])?;
                    let stored = stored_temporal(argument_types, 0);
                    let policy = match values.get(1) {
                        Some(Value::Int64(policy)) => u64::try_from(*policy).unwrap_or(0),
                        _ => 0,
                    };
                    // The calendar parts of a date with a zero month or
                    // day are its fields as written, and its quarter the
                    // quarter of that month: zero for a zero month.
                    let fields = matches!(
                        part,
                        DatePart::Year
                            | DatePart::Month
                            | DatePart::Day
                            | DatePart::Quarter
                            | DatePart::ExtractWeek(_)
                    )
                    .then(|| {
                        partial_calendar(
                            &text,
                            stored,
                            !stored && matches!(values[0], Value::Utf8(_)),
                            policy,
                        )
                    })
                    .flatten();
                    if let Some([year, month, day, ..]) = fields {
                        u64::from(match part {
                            DatePart::Year => year,
                            DatePart::Month => month,
                            DatePart::Day => day,
                            // EXTRACT(WEEK ...) counts a zero or partial
                            // date where WEEK() refuses it.
                            DatePart::ExtractWeek(mode) => {
                                temporal::week_of_fields(year, month, day, u32::from(mode))
                            }
                            _ => month.div_ceil(3),
                        })
                    } else if lenient {
                        // A stored February 30th counts as the day it runs
                        // into, and so does one written under
                        // ALLOW_INVALID_DATES.
                        let rolled = stored_datetime(&text).map_err(|_| error)?;
                        let rolled =
                            Value::Utf8(rolled.format("%Y-%m-%d %H:%M:%S%.6f").to_string());
                        temporal::date_part_of(&rolled, integer, part)?
                    } else {
                        return Err(error);
                    }
                }
            };
            Ok(Value::Int64(
                i64::try_from(part_value).map_err(|_| ExecError::NumericOverflow)?,
            ))
        }
        ScalarFunction::DateFormat => {
            // After the format come the planner's calendar locale (unsigned)
            // and either a TIME argument's statement date (text) or, for
            // any other argument, the binder's zero-date policy (signed).
            let extras = values.get(2..).unwrap_or_default();
            let statement_date = extras.iter().find(|extra| matches!(extra, Value::Utf8(_)));
            let policy = extras
                .iter()
                .find_map(|extra| match extra {
                    Value::Int64(policy) => u64::try_from(*policy).ok(),
                    _ => None,
                })
                .unwrap_or(0);
            let source = argument_types.first().copied().flatten();
            let calendar = cast_temporal_carrier(
                &values[0],
                source,
                DataType::DateTime64 { fsp: 6 },
                statement_date,
            );
            let text = scalar_string(calendar.as_ref().unwrap_or(&values[0]))?;
            let fields = match parse_mysql_datetime(&text) {
                Ok(value) => [
                    u32::try_from(value.year()).map_err(|_| ExecError::InvalidDateTime)?,
                    value.month(),
                    value.day(),
                    value.hour(),
                    value.minute(),
                    value.second(),
                    value.and_utc().timestamp_subsec_micros(),
                ],
                // MySQL formats a date it holds as fields: a stored
                // February 30th, and a zero day or month written anywhere,
                // print their own parts.
                Err(error) => partial_calendar(
                    &text,
                    stored_temporal(argument_types, 0),
                    calendar.is_none() && matches!(values[0], Value::Utf8(_)),
                    policy,
                )
                .ok_or(error)?,
            };
            let format = scalar_string(&values[1])?;
            let locale = if values.len() > 2 {
                expression_calendar_locale(values, 2)
            } else {
                crate::calendar_locale::locale(0)
            };
            Ok(
                temporal::mysql_date_format_calendar(fields, &format, locale)
                    .map_or(Value::Null, Value::Utf8),
            )
        }
        ScalarFunction::TimeFormat => {
            // The time as TIME() reads the argument: the clock of a date or
            // datetime, a time as it is.
            let time = match cast_temporal_carrier(
                &values[0],
                argument_types.first().copied().flatten(),
                DataType::Time64 { fsp: 6 },
                None,
            ) {
                Some(Value::Utf8(time)) => time,
                Some(_) => return Ok(Value::Null),
                None => match cast_text_time(&scalar_string(&values[0])?, 6) {
                    Some(time) => time,
                    None => return Ok(Value::Null),
                },
            };
            let parsed = parse_temporal_micros(&time).ok_or(ExecError::InvalidDateTime)?;
            let format = scalar_string(&values[1])?;
            Ok(
                temporal::mysql_time_format(parsed.micros, &format)
                    .map_or(Value::Null, Value::Utf8),
            )
        }
        ScalarFunction::DateInterval { unit, subtract } => {
            let input = scalar_string(&values[0])?;
            if let Some(DataType::Time64 { fsp }) = data_type {
                let Some(time) = parse_temporal_micros(&input).filter(|time| !time.datetime) else {
                    return Ok(Value::Null);
                };
                let seconds = match unit {
                    IntervalUnit::Hour => 3_600,
                    IntervalUnit::Minute => 60,
                    IntervalUnit::Second => 1,
                    _ => return Ok(Value::Null),
                };
                let amount = if unit == IntervalUnit::Second {
                    interval_second_micros(&values[1], argument_types.get(1).copied().flatten())?
                } else {
                    i128::from(lenient_i64(
                        &values[1],
                        argument_types.get(1).copied().flatten(),
                        PastSigned::Ask,
                    )?) * seconds
                        * 1_000_000
                };
                let total = time.micros + if subtract { -amount } else { amount };
                // Interval arithmetic rejects an out-of-range TIME; ADDTIME
                // uses the same duration carrier but clamps its result.
                return Ok(if total.abs() > MAX_TIME_MICROS {
                    Value::Null
                } else {
                    Value::Utf8(render_time_micros(total, fsp))
                });
            }
            let input = cast_temporal_carrier(
                &values[0],
                argument_types.first().copied().flatten(),
                data_type.unwrap_or(DataType::DateTime64 { fsp: 0 }),
                values.get(2),
            )
            .map_or(Ok(input), |value| scalar_string(&value))?;
            // A date that other text follows moves as the date alone, so
            // it still answers a date where it moves by whole days.
            let input = match temporal::leading_datetime_text(input.trim()) {
                Some(leading) if parse_mysql_datetime(leading).is_ok() => {
                    temporal::note_text_after_datetime(input.trim());
                    leading.to_owned()
                }
                _ => input,
            };
            let lenient = stored_temporal(argument_types, 0) || allows_invalid_dates(values.get(2));
            let by_month = matches!(unit, IntervalUnit::Year | IntervalUnit::Month);
            let date_only = input.len() <= 10
                && matches!(
                    unit,
                    IntervalUnit::Year | IntervalUnit::Month | IntervalUnit::Day
                );
            // A day past its month's end, stored or written under
            // ALLOW_INVALID_DATES, moves by months as fields: the day is
            // kept unless the month it lands in is shorter.
            if lenient
                && by_month
                && parse_mysql_datetime(&input).is_err()
                && let Some(fields) = temporal::stored_calendar(input.trim())
                    .filter(|[_, month, day, ..]| *month != 0 && *day != 0)
            {
                let fsp = match data_type {
                    Some(DataType::DateTime64 { fsp }) => Some(fsp),
                    _ => None,
                };
                return Ok(month_interval_of_fields(
                    fields,
                    lenient_i64(
                        &values[1],
                        argument_types.get(1).copied().flatten(),
                        PastSigned::Ask,
                    )?,
                    unit == IntervalUnit::Year,
                    subtract,
                    date_only,
                    fsp,
                ));
            }
            let original = if lenient {
                stored_datetime(&input)?
            } else {
                parse_mysql_datetime(&input)?
            };
            let shifted = if unit == IntervalUnit::Second {
                let amount =
                    interval_second_micros(&values[1], argument_types.get(1).copied().flatten())?;
                let signed = if subtract { -amount } else { amount };
                let micros = i64::try_from(signed).map_err(|_| ExecError::InvalidDateTime)?;
                original.checked_add_signed(chrono::Duration::microseconds(micros))
            } else {
                temporal::shift_interval(
                    original,
                    lenient_i64(
                        &values[1],
                        argument_types.get(1).copied().flatten(),
                        PastSigned::Ask,
                    )?,
                    unit,
                    subtract,
                )?
            };
            let mut value = shifted.ok_or(ExecError::InvalidDateTime)?;
            // Days and clock units count on MySQL's day numbers, in which
            // the year zero has no leap day and no date of its own: a
            // result inside it is the zero date, keeping its clock, and
            // one before it is NULL.
            let mut zero_date = false;
            if !by_month {
                let moved = value
                    .date()
                    .signed_duration_since(original.date())
                    .num_days();
                let daynr = temporal::mysql_daynr(original.date()) + moved;
                if daynr < 0 {
                    return Err(ExecError::InvalidDateTime);
                }
                if daynr < 366 {
                    zero_date = true;
                } else if original.year() == 0 && original.month() <= 2 {
                    value = value
                        .checked_add_signed(chrono::Duration::days(1))
                        .ok_or(ExecError::InvalidDateTime)?;
                }
            }
            if !zero_date && !(0..=9999).contains(&value.year()) {
                return Err(ExecError::InvalidDateTime);
            }
            if date_only {
                return Ok(Value::Utf8(if zero_date {
                    "0000-00-00".to_owned()
                } else {
                    value.format("%Y-%m-%d").to_string()
                }));
            }
            // The result keeps the input's fractional seconds, at the
            // precision the binder declared for it. A text result has no
            // declared precision: it shows six digits when the instant has a
            // fraction and none otherwise.
            let fsp = match data_type {
                Some(DataType::DateTime64 { fsp }) => fsp,
                _ if value.nanosecond() != 0 => 6,
                _ => 0,
            };
            if zero_date {
                return Ok(Value::Utf8(format!(
                    "0000-00-00 {}",
                    format_with_fraction(value, fsp, "%H:%M:%S")
                )));
            }
            Ok(Value::Utf8(format_with_fraction(
                value,
                fsp,
                "%Y-%m-%d %H:%M:%S",
            )))
        }
        ScalarFunction::DateDiff => {
            let allow_invalid = matches!(values.get(2), Some(Value::Boolean(true)));
            // A stored date a calendar rejects counts as the day it runs
            // into whatever the session allows; a literal follows the session.
            let left = datediff_date(
                &scalar_string(&values[0])?,
                allow_invalid || stored_temporal(argument_types, 0),
            )?;
            let right = datediff_date(
                &scalar_string(&values[1])?,
                allow_invalid || stored_temporal(argument_types, 1),
            )?;
            // MySQL's own day count, in which the year zero has no leap day.
            Ok(Value::Int64(
                temporal::mysql_daynr(left) - temporal::mysql_daynr(right),
            ))
        }
        ScalarFunction::DayName => {
            let text = scalar_string(&values[0])?;
            let value = if stored_temporal(argument_types, 0)
                || values
                    .iter()
                    .skip(1)
                    .any(|extra| allows_invalid_dates(Some(extra)))
            {
                stored_datetime(&text)?
            } else {
                parse_mysql_datetime(&text)?
            };
            Ok(Value::Utf8(
                expression_calendar_locale(values, 1).days
                    [temporal::mysql_weekday(value.date()) as usize]
                    .to_owned(),
            ))
        }
        ScalarFunction::MonthName => {
            let text = scalar_string(&values[0])?;
            let month = if let Some((date, _)) = canonical_temporal_parts_policy(
                &text,
                true,
                stored_temporal(argument_types, 0)
                    || values
                        .iter()
                        .skip(1)
                        .any(|extra| allows_invalid_dates(Some(extra))),
            ) {
                date[5..7]
                    .parse::<usize>()
                    .map_err(|_| ExecError::InvalidDateTime)?
            } else if let Some([_, month, ..]) =
                matches!(values[0], Value::Int64(_) | Value::UInt64(_))
                    .then(|| temporal::numeric_calendar(text.parse().ok()?))
                    .flatten()
            {
                // A packed number keeps a zero day: 20240200 is February.
                month as usize
            } else {
                parse_mysql_datetime(&text)?.month() as usize
            };
            Ok(month
                .checked_sub(1)
                .and_then(|month| expression_calendar_locale(values, 1).months.get(month))
                .map_or(Value::Null, |name| Value::Utf8((*name).to_owned())))
        }
        ScalarFunction::LastDay => {
            let text = scalar_string(&values[0])?;
            let (year, month) = if let Some((date, _)) = canonical_temporal_parts_policy(
                &text,
                true,
                matches!(
                    argument_types.first().copied().flatten(),
                    Some(DataType::Date32 | DataType::DateTime64 { .. })
                ),
            ) {
                (
                    date[..4]
                        .parse::<u32>()
                        .map_err(|_| ExecError::InvalidDateTime)?,
                    date[5..7]
                        .parse::<u32>()
                        .map_err(|_| ExecError::InvalidDateTime)?,
                )
            } else if let Ok(date) = parse_mysql_datetime(&text) {
                (
                    u32::try_from(date.year()).map_err(|_| ExecError::InvalidDateTime)?,
                    date.month(),
                )
            } else {
                // A packed number with a zero day, or a day past its
                // month's end written under ALLOW_INVALID_DATES, still
                // names its month.
                let policy = match values.get(1) {
                    Some(Value::Int64(policy)) => u64::try_from(*policy).unwrap_or(0),
                    _ => 0,
                };
                let [year, month, ..] =
                    partial_calendar(&text, false, matches!(values[0], Value::Utf8(_)), policy)
                        .ok_or(ExecError::InvalidDateTime)?;
                (year, month)
            };
            let days = mysql_month_days(year, month).ok_or(ExecError::InvalidDateTime)?;
            return Ok(Value::Utf8(format!("{year:04}-{month:02}-{days:02}")));
        }
        ScalarFunction::ToDays => {
            // MySQL's own day count, in which the year zero has no leap day.
            let value = counted_date(values, argument_types, values.get(1))?;
            let days = temporal::calc_daynr(
                u32::try_from(value.year()).map_err(|_| ExecError::InvalidDateTime)?,
                value.month(),
                value.day(),
            );
            Ok(Value::Int64(days))
        }
        ScalarFunction::ToSeconds => {
            // Whole days as TO_DAYS counts them, then the clock. A zero
            // month or day is refused, as it is for TO_DAYS.
            let text = scalar_string(&values[0])?;
            let value = match parse_mysql_datetime(&text) {
                Ok(value) => value,
                Err(error)
                    if stored_temporal(argument_types, 0)
                        || allows_invalid_dates(values.get(1)) =>
                {
                    stored_datetime(&text).map_err(|_| error)?
                }
                Err(error) => return Err(error),
            };
            let days = temporal::mysql_daynr(value.date());
            Ok(Value::Int64(
                days * 86_400 + i64::from(value.num_seconds_from_midnight()),
            ))
        }
        ScalarFunction::FromDays => {
            let number = mysql_i64(&values[0])?;
            if number <= 365 {
                return Ok(Value::Utf8("0000-00-00".to_owned()));
            }
            // Past the last day of 9999 MySQL answers NULL for the days
            // that would still fall in the year 10000's first weeks, and the
            // zero date beyond them.
            if number > 3_652_499 {
                return Ok(Value::Utf8("0000-00-00".to_owned()));
            }
            if number > 3_652_424 {
                return Ok(Value::Null);
            }
            let days = number - TO_DAYS_EPOCH_OFFSET;
            let date = chrono::NaiveDate::from_ymd_opt(1970, 1, 1)
                .expect("epoch is valid")
                .checked_add_signed(chrono::Duration::days(days))
                .ok_or(ExecError::InvalidDateTime)?;
            Ok(Value::Utf8(date.format("%Y-%m-%d").to_string()))
        }
        ScalarFunction::YearWeek => {
            let value = counted_date(values, argument_types, values.get(2))?;
            // The binder keeps a written mode; YEARWEEK(date) is mode 0.
            let mode = match values.get(1) {
                Some(mode) => u32::try_from(mysql_i64(mode)?.rem_euclid(8)).unwrap_or(0),
                None => 0,
            };
            Ok(counted(mysql_yearweek(value, mode)))
        }
        ScalarFunction::PeriodAdd | ScalarFunction::PeriodDiff => {
            period_arithmetic(function, values, argument_types)
        }
        ScalarFunction::TimeToSec => {
            let text = scalar_string(&values[0])?;
            // A stored date or datetime with a zero month or day still has
            // its clock: midnight for a date.
            let text = if stored_temporal(argument_types, 0)
                && parse_mysql_datetime(&text).is_err()
                && temporal::stored_calendar(&text).is_some()
            {
                text.get(11..).unwrap_or("00:00:00").to_owned()
            } else {
                text
            };
            let time = if stored_temporal(argument_types, 0) {
                cast_mysql_time(&text, 6)
            } else {
                cast_text_time(&text, 6)
            };
            let Some(time) = time else {
                return Ok(Value::Null);
            };
            let parsed = parse_temporal_micros(&time).ok_or(ExecError::InvalidDateTime)?;
            Ok(Value::Int64(
                i64::try_from(parsed.micros / 1_000_000).map_err(|_| ExecError::NumericOverflow)?,
            ))
        }
        ScalarFunction::AddTime | ScalarFunction::SubTime => {
            let left =
                match temporal_argument(&values[0], argument_types.first().copied().flatten())? {
                    Some(left) => Some(left),
                    None => partial_datetime_micros(&values[0], argument_types),
                };
            let (Some(left), Some(right)) = (
                left,
                temporal_argument(&values[1], argument_types.get(1).copied().flatten())?,
            ) else {
                return Ok(Value::Null);
            };
            // The second argument is a time; a datetime there is NULL in MySQL.
            if right.datetime {
                return Ok(Value::Null);
            }
            let sign = if matches!(function, ScalarFunction::SubTime) {
                -1
            } else {
                1
            };
            let total = left.micros + sign * right.micros;
            // A TIME past the type's range is the range's end, whole.
            let total = if left.datetime {
                total
            } else {
                total.clamp(-MAX_TIME_MICROS, MAX_TIME_MICROS)
            };
            let fsp = if matches!(
                argument_types.first(),
                Some(Some(
                    DataType::Time64 { .. } | DataType::Date32 | DataType::DateTime64 { .. }
                ))
            ) {
                left.fsp.max(right.fsp)
            } else {
                // Untyped temporal arguments produce variable-width text: a
                // nonzero fraction has six digits, an exact second has none.
                if total % 1_000_000 == 0 { 0 } else { 6 }
            };
            Ok(if left.datetime {
                // A datetime that leaves the years 1 to 9999 is NULL.
                let within = i64::try_from(total)
                    .ok()
                    .and_then(chrono::DateTime::from_timestamp_micros)
                    .is_some_and(|moment| (1..=9999).contains(&moment.naive_utc().year()));
                if within {
                    render_datetime_micros(total, fsp).map_or(Value::Null, Value::Utf8)
                } else {
                    Value::Null
                }
            } else {
                Value::Utf8(render_time_micros(total, fsp))
            })
        }
        ScalarFunction::TimeDiff => {
            // Beside a date or datetime, text is read as a datetime, and
            // under NO_ZERO_DATE the zero date is none.
            if matches!(values.get(2), Some(Value::Int64(policy)) if policy & 1 != 0)
                && values.iter().take(2).enumerate().any(|(index, value)| {
                    written_text(argument_types, index)
                        && matches!(value, Value::Utf8(text)
                            if temporal::text_time_of(text)
                                .is_some_and(|time| time.calendar == Some([0, 0, 0])))
                })
            {
                return Ok(Value::Null);
            }
            let (Some(left), Some(right)) = (
                temporal_argument(&values[0], argument_types.first().copied().flatten())?,
                temporal_argument(&values[1], argument_types.get(1).copied().flatten())?,
            ) else {
                return Ok(Value::Null);
            };
            // Both times or both datetimes; MySQL answers NULL for a mix.
            if left.datetime != right.datetime {
                return Ok(Value::Null);
            }
            Ok(Value::Utf8(render_time_micros(
                left.micros - right.micros,
                left.fsp.max(right.fsp),
            )))
        }
        ScalarFunction::SecToTime => {
            // MySQL keeps the argument's fractional seconds: SEC_TO_TIME(1.5)
            // is '00:00:01.5', not '00:00:01'. The fraction is rendered from
            // the original text so its digit count survives.
            let fraction = match &values[0] {
                Value::Utf8(text) => text
                    .split_once('.')
                    .map(|(_, digits)| digits.trim_end_matches('0').to_owned())
                    .filter(|digits| !digits.is_empty()),
                Value::Float64(number) => {
                    let rendered = format!("{}", number.get());
                    rendered
                        .split_once('.')
                        .map(|(_, digits)| digits.trim_end_matches('0').to_owned())
                        .filter(|digits| !digits.is_empty())
                }
                _ => None,
            };
            // A count no integer holds is past the clamp on its own side.
            let seconds = match mysql_i64(&values[0]) {
                Err(ExecError::NumericOverflow) => {
                    let negative = match &values[0] {
                        Value::Float64(number) => number.get() < 0.0,
                        other => other
                            .text()
                            .is_some_and(|text| text.trim_start().starts_with('-')),
                    };
                    if negative { i64::MIN } else { i64::MAX }
                }
                seconds => seconds?,
            };
            // MySQL clamps TIME to +/- 838:59:59.
            let clamped = seconds.clamp(-3_020_399, 3_020_399);
            let magnitude = clamped.unsigned_abs();
            let sign = if clamped < 0 { "-" } else { "" };
            let suffix = fraction.map_or_else(String::new, |digits| format!(".{digits}"));
            Ok(Value::Utf8(format!(
                "{sign}{:02}:{:02}:{:02}{suffix}",
                magnitude / 3600,
                magnitude / 60 % 60,
                magnitude % 60
            )))
        }
        ScalarFunction::MakeDate => {
            let year = lenient_i64(
                &values[0],
                argument_types.first().copied().flatten(),
                PastSigned::Stop,
            )?;
            // A year below 100 takes the nearest century, as a two-digit year does.
            let year = match year {
                0..=69 => year + 2000,
                70..=99 => year + 1900,
                _ => year,
            };
            let day_of_year = lenient_i64(
                &values[1],
                argument_types.get(1).copied().flatten(),
                PastSigned::Stop,
            )?;
            if day_of_year < 1 || year < 0 {
                return Ok(Value::Null);
            }
            let Ok(year) = i32::try_from(year) else {
                return Ok(Value::Null);
            };
            let start = chrono::NaiveDate::from_ymd_opt(year, 1, 1);
            // A date past year 9999 is NULL, as in MySQL.
            let date = start
                .and_then(|start| {
                    chrono::Duration::try_days(day_of_year - 1)
                        .and_then(|days| start.checked_add_signed(days))
                })
                .filter(|date| date.year() <= 9999);
            Ok(date.map_or(Value::Null, |date| {
                Value::Utf8(date.format("%Y-%m-%d").to_string())
            }))
        }
        ScalarFunction::Curtime => Ok(Value::Utf8(
            Local::now().naive_local().format("%H:%M:%S").to_string(),
        )),
        ScalarFunction::UtcTimestamp => Ok(Value::Utf8(
            chrono::Utc::now()
                .naive_utc()
                .format("%Y-%m-%d %H:%M:%S")
                .to_string(),
        )),
        ScalarFunction::UtcDate => Ok(Value::Utf8(
            chrono::Utc::now()
                .naive_utc()
                .format("%Y-%m-%d")
                .to_string(),
        )),
        ScalarFunction::UtcTime => Ok(Value::Utf8(
            chrono::Utc::now()
                .naive_utc()
                .format("%H:%M:%S")
                .to_string(),
        )),
        ScalarFunction::StrToDate => {
            let text = scalar_string(&values[0])?;
            let format = scalar_string(&values[1])?;
            let policy = values.get(2).map(mysql_u64).transpose()?.unwrap_or(0);
            Ok(str_to_date::parse(&text, &format, data_type, policy)
                .map_or_else(|| unmatched_str_to_date(&text), Value::Utf8))
        }
        ScalarFunction::ConvertTz => {
            let text = scalar_string(&values[0])?;
            let from = scalar_string(&values[1])?;
            let to = scalar_string(&values[2])?;
            let converted = temporal::convert_tz_bounded(&text, &from, &to);
            // Under ALLOW_INVALID_DATES a day past its month's end is the
            // day it runs into, and the answer carries six fraction digits.
            if converted.is_none()
                && allows_invalid_dates(values.get(3))
                && let Some(rolled) = temporal::rolled_calendar_text(&text)
            {
                return Ok(temporal::convert_tz_bounded(&rolled, &from, &to)
                    .map_or(Value::Null, Value::Utf8));
            }
            Ok(converted.map_or(Value::Null, Value::Utf8))
        }
        ScalarFunction::CalendarBound {
            date_only,
            fsp,
            strict,
            shapeless,
        } => {
            let text = scalar_string(&values[0])?;
            match pintail_sql::calendar_comparison_text(&text, date_only, fsp, strict, shapeless) {
                Ok(Some(bound)) => Ok(Value::Utf8(bound)),
                Ok(None) => Ok(Value::Utf8(text)),
                Err(message) => {
                    // MySQL's own wording starts with a capital.
                    let mut message = message;
                    if let Some(first) = message.get_mut(..1) {
                        first.make_ascii_uppercase();
                    }
                    Err(ExecError::IncorrectValue(message))
                }
            }
        }
        ScalarFunction::NormalizeTimestampOffset => {
            let text = scalar_string(&values[0])?;
            let zone = scalar_string(&values[1])?;
            Ok(temporal::normalize_timestamp_offset(&text, &zone).map_or(Value::Null, Value::Utf8))
        }
        ScalarFunction::SessionTimestamp => {
            if matches!(values[0], Value::Null) {
                return Ok(Value::Null);
            }
            let text = scalar_string(&values[0])?;
            // The zero TIMESTAMP is no instant, and every session zone reads
            // it as it is stored. Converted, it had no calendar day to move
            // and came back NULL.
            if text.starts_with("0000-00-00") {
                return Ok(Value::Utf8(text));
            }
            let zone = scalar_string(&values[1])?;
            Ok(convert_tz(&text, "+00:00", &zone).map_or(Value::Null, Value::Utf8))
        }
        ScalarFunction::Char => {
            let mut bytes = Vec::with_capacity(values.len() * 4);
            for value in values {
                if matches!(value, Value::Null) {
                    continue;
                }
                // MySQL wraps each code point to u32 and emits its minimal
                // big-endian bytes; zero is a single 0x00 byte.
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let point = mysql_i64(value)? as u32;
                let encoded = point.to_be_bytes();
                let start = encoded
                    .iter()
                    .position(|byte| *byte != 0)
                    .unwrap_or(encoded.len() - 1);
                bytes.extend_from_slice(&encoded[start..]);
            }
            Ok(Value::Binary(bytes))
        }
        ScalarFunction::Rand => Ok(Value::float64(rand::random::<f64>())),
        ScalarFunction::Pi => Ok(Value::float64(std::f64::consts::PI)),
        // A microsecond qualifier's quantity is seconds with a fraction,
        // which only text carries exactly.
        ScalarFunction::IntervalQuantity(unit) => Ok(unit
            .quantity(&scalar_string(&values[0])?)
            .map_or(Value::Null, |quantity| {
                if unit.counts_microseconds() {
                    Value::Utf8(unit.render(quantity))
                } else {
                    Value::Int64(quantity)
                }
            })),
        ScalarFunction::RandSeeded => {
            // MySQL's generator (sql/item_func.cc): two 30-bit seeds derived
            // from the argument, stepped once. A statement calling RAND(seed)
            // per row continues the sequence in MySQL; each call here starts it.
            const MAX: u64 = 0x3FFF_FFFF;
            let seed = u64::from_ne_bytes(mysql_i64(&values[0])?.to_ne_bytes());
            let seed1 = seed.wrapping_mul(0x10001).wrapping_add(55_555_555) % MAX;
            let seed2 = seed.wrapping_mul(0x1000_0001) % MAX;
            let seed1 = (seed1 * 3 + seed2) % MAX;
            #[allow(clippy::cast_precision_loss)]
            let value = seed1 as f64 / MAX as f64;
            Ok(Value::float64(value))
        }
        ScalarFunction::RegexpLike { negated } => {
            let text = scalar_string(&values[0])?;
            let match_type = values.get(2).map(scalar_string).transpose()?;
            let text = if match_type.as_deref().unwrap_or("").contains('u') {
                text
            } else {
                normalize_mysql_regex_line_endings(&text)
            };
            let program = regex_program(
                literal_regex,
                &scalar_string(&values[1])?,
                match_type.as_deref().unwrap_or(""),
                collation,
            )?;
            let matched =
                program.is_match(&text, &mut crate::execution::InterruptCounter::checked())?;
            Ok(Value::Boolean(matched != negated))
        }
        ScalarFunction::RegexpSubstr | ScalarFunction::RegexpInstr => {
            let text = scalar_string(&values[0])?;
            // REGEXP_INSTR alone refuses a start just past the subject.
            let from = regex_start(
                &text,
                values.get(2),
                matches!(function, ScalarFunction::RegexpSubstr),
            )?;
            let occurrence = regex_occurrence(values.get(3))?.max(1);
            let match_type = values
                .get(regex_match_type_index(function))
                .map(scalar_string)
                .transpose()?;
            let program = regex_program(
                literal_regex,
                &scalar_string(&values[1])?,
                match_type.as_deref().unwrap_or(""),
                collation,
            )?;
            let found = program.nth_match(
                &text,
                from,
                occurrence,
                &mut crate::execution::InterruptCounter::checked(),
            )?;
            if matches!(function, ScalarFunction::RegexpSubstr) {
                return Ok(
                    found.map_or(Value::Null, |found| Value::Utf8(found.as_str().to_owned()))
                );
            }
            let after = match values.get(4).map(mysql_i64).transpose()? {
                None | Some(0) => false,
                Some(1) => true,
                Some(_) => return Err(ExecError::InvalidExpressionType),
            };
            Ok(counted(found.map_or(0, |found| {
                let at = if after { found.end() } else { found.start() };
                text[..at].chars().count() as u64 + 1
            })))
        }
        ScalarFunction::RegexpReplace => {
            let text = scalar_string(&values[0])?;
            let replacement = scalar_string(&values[2])?;
            let from = regex_start(&text, values.get(3), true)?;
            // Absent or zero replaces every match; a negative occurrence the
            // first.
            let occurrence = match values.get(4) {
                None => 0,
                occurrence => regex_occurrence(occurrence)?,
            };
            let match_type = values.get(5).map(scalar_string).transpose()?;
            let replaced = regex_program(
                literal_regex,
                &scalar_string(&values[1])?,
                match_type.as_deref().unwrap_or(""),
                collation,
            )?
            .replace_from(
                &text,
                from,
                occurrence,
                &replacement,
                &mut crate::execution::InterruptCounter::checked(),
            )?;
            Ok(Value::Utf8(replaced))
        }
        ScalarFunction::JsonExtract { unquote } => {
            // A document written as text is read as MySQL's parser reads it.
            let normalized;
            let document = match (&values[0], argument_types.first().copied().flatten()) {
                (Value::Utf8(text), Some(DataType::Utf8)) => {
                    match pintail_sql::json_field::with_mysql_numbers(text) {
                        std::borrow::Cow::Owned(text) => {
                            normalized = Value::Utf8(text);
                            &normalized
                        }
                        std::borrow::Cow::Borrowed(_) => &values[0],
                    }
                }
                (value, _) => value,
            };
            let parsed = read_json_argument(document)?;
            // MySQL wraps the result as an array exactly when it COULD hold
            // several values: several paths, or any wildcard/descent/range
            // step - even when only one value actually matched.
            let mut wrap = values.len() > 2;
            let mut found: Vec<&serde_json::Value> = Vec::new();
            for path in &values[1..] {
                let steps = json_path_steps(&scalar_string(path)?)?;
                wrap |= steps.iter().any(JsonStep::multi);
                let before = found.len();
                collect_json_matches(&parsed, &steps, &mut found);
                // A descent reaches a scalar both as a cell and as itself
                // read as a one-cell array; one path selects a value once.
                if steps.contains(&JsonStep::Descent) {
                    let mut seen = std::collections::HashSet::new();
                    let mut position = 0_usize;
                    found.retain(|value| {
                        let keep = position < before || seen.insert(std::ptr::from_ref(*value));
                        position += 1;
                        keep
                    });
                }
            }
            if wrap {
                return Ok(if found.is_empty() {
                    Value::Null
                } else {
                    Value::Utf8(mysql_json_text(&serde_json::Value::Array(
                        found.into_iter().cloned().collect(),
                    )))
                });
            }
            let Some(found) = found.first() else {
                return Ok(Value::Null);
            };
            Ok(Value::Utf8(match found {
                serde_json::Value::String(text) if unquote => text.clone(),
                other => mysql_json_text(other),
            }))
        }
        ScalarFunction::SubstringIndex => {
            let text = scalar_string(&values[0])?;
            let delimiter = scalar_string(&values[1])?;
            let count = mysql_i64(&values[2])?;
            Ok(Value::Utf8(substring_index(&text, &delimiter, count)))
        }
        ScalarFunction::Conv => {
            let subject = scalar_string(&values[0])?;
            let from = mysql_i64(&values[1])?;
            let to = mysql_i64(&values[2])?;
            Ok(conv_base(&subject, from, to).map_or(Value::Null, Value::Utf8))
        }
        ScalarFunction::MakeTime => {
            // Hours out of range clamp on their own side; text past the
            // unsigned range reads as the signed integer of the same bits.
            let hour = lenient_i64(
                &values[0],
                argument_types.first().copied().flatten(),
                if matches!(values[0], Value::UInt64(_)) {
                    PastSigned::Stop
                } else {
                    PastSigned::Ask
                },
            )?;
            let minute = lenient_i64(
                &values[1],
                argument_types.get(1).copied().flatten(),
                PastSigned::Stop,
            )?;
            let truncate = matches!(values.get(3), Some(Value::Boolean(true)));
            Ok(make_time(
                hour,
                minute,
                &values[2],
                argument_types.get(2).copied().flatten(),
                truncate,
            )
            .map_or(Value::Null, Value::Utf8))
        }
        ScalarFunction::JsonValue => {
            // JSON_VALUE extracts and unquotes; a RETURNING type is lowered
            // to a CAST around this, so the extraction stays one job.
            let document = read_json_argument(&values[0])?;
            let path = scalar_string(&values[1])?;
            let steps = json_path_steps(&path)?;
            // A path that can reach several values answers the one it
            // reaches; none is NULL, and so is more than one, which is the
            // error JSON_VALUE turns into NULL unless told otherwise.
            let found = if steps.iter().any(JsonStep::multi) {
                let mut found = Vec::new();
                collect_json_matches(&document, &steps, &mut found);
                // A descent can reach one value along two routes.
                let first = found.first().copied();
                first.filter(|first| found.iter().all(|other| std::ptr::eq(*other, *first)))
            } else {
                json_path_lookup(&document, &path)?
            };
            // The JSON null literal is the SQL NULL here, not its text.
            Ok(found.map_or(Value::Null, |found| match found {
                serde_json::Value::Null => Value::Null,
                serde_json::Value::String(text) => Value::Utf8(text.clone()),
                other => Value::Utf8(mysql_json_text(other)),
            }))
        }
        ScalarFunction::JsonSearch => {
            let document = parse_json_argument(&values[0])?;
            let mode = scalar_string(&values[1])?;
            let all = if mode.eq_ignore_ascii_case("all") {
                true
            } else if mode.eq_ignore_ascii_case("one") {
                false
            } else {
                return Err(ExecError::InvalidExpressionType);
            };
            let pattern = scalar_string(&values[2])?;
            let escape = match values.get(3) {
                None | Some(Value::Null) => Some('\\'),
                Some(value) => scalar_string(value)?.chars().next().or(Some('\\')),
            };
            let mut search = JsonSearch {
                pattern: &pattern,
                escape,
                all,
                collation,
                found: Vec::new(),
                steps: crate::execution::InterruptCounter::checked(),
            };
            search.search(&document, "$")?;
            let mut found = std::mem::take(&mut search.found);
            Ok(match found.len() {
                // MySQL answers NULL when nothing matches, one bare path for
                // a single hit, and an array once there are several.
                0 => Value::Null,
                1 => Value::Utf8(mysql_json_text(&serde_json::Value::String(found.remove(0)))),
                _ => {
                    if !all {
                        found.truncate(1);
                    }
                    let paths = found.into_iter().map(serde_json::Value::String).collect();
                    Value::Utf8(mysql_json_text(&serde_json::Value::Array(paths)))
                }
            })
        }
        ScalarFunction::JsonValid => {
            // JSON_VALID answers 0 or 1 for any non-NULL input rather than
            // raising, which is what makes it usable as a guard ahead of the
            // functions below.
            let text = scalar_string(&values[0])?;
            Ok(Value::Int64(i64::from(
                serde_json::from_str::<serde_json::Value>(&text).is_ok(),
            )))
        }
        ScalarFunction::JsonType => {
            let parsed = read_json_argument(&values[0])?;
            let parsed: &serde_json::Value = &parsed;
            Ok(Value::Utf8(json_type_name(parsed).to_owned()))
        }
        ScalarFunction::JsonLength => {
            let parsed = read_json_argument(&values[0])?;
            let parsed: &serde_json::Value = &parsed;
            // A scalar has length 1; only containers count members.
            let length = |value: &serde_json::Value| match value {
                serde_json::Value::Array(items) => items.len() as u64,
                serde_json::Value::Object(members) => members.len() as u64,
                _ => 1,
            };
            let measured = match values.get(1) {
                None => Some(length(parsed)),
                Some(path) => {
                    let path = scalar_string(path)?;
                    let steps = json_path_steps(&path)?;
                    if steps.iter().any(JsonStep::multi) {
                        // A path that can select several targets is measured
                        // as the array its matches make: their count, or
                        // NULL when it selects nothing.
                        let mut matches = Vec::new();
                        collect_json_matches(parsed, &steps, &mut matches);
                        (!matches.is_empty()).then_some(matches.len() as u64)
                    } else {
                        json_path_lookup(parsed, &path)?.map(length)
                    }
                }
            };
            Ok(measured.map_or(Value::Null, Value::UInt64))
        }
        ScalarFunction::JsonKeys => {
            let parsed = read_json_argument(&values[0])?;
            let parsed: &serde_json::Value = &parsed;
            let found = match values.get(1) {
                None => Some(parsed),
                Some(path) => json_path_lookup(parsed, &scalar_string(path)?)?,
            };
            // MySQL answers NULL rather than raising when the target is not
            // an object.
            Ok(match found {
                Some(serde_json::Value::Object(members)) => {
                    // MySQL's binary JSON stores object keys shortest-first,
                    // then bytewise, and JSON_KEYS reports that order —
                    // ["b", "aa"], not ["aa", "b"]. mysql_json_text already
                    // sorts this way when rendering an object; the key
                    // extractor has to agree with it.
                    let mut keys = members.keys().cloned().collect::<Vec<_>>();
                    keys.sort_by(|left, right| {
                        left.len().cmp(&right.len()).then_with(|| left.cmp(right))
                    });
                    let keys = keys.into_iter().map(serde_json::Value::String).collect();
                    Value::Utf8(mysql_json_text(&serde_json::Value::Array(keys)))
                }
                _ => Value::Null,
            })
        }
        ScalarFunction::JsonContains => {
            let target = parse_json_argument(&values[0])?;
            let candidate = parse_json_argument(&values[1])?;
            let scoped = match values.get(2) {
                None => Some(&target),
                Some(path) => json_path_lookup(&target, &scalar_string(path)?)?,
            };
            let Some(scoped) = scoped else {
                return Ok(Value::Null);
            };
            let mut steps = crate::execution::InterruptCounter::checked();
            Ok(Value::Int64(i64::from(json_contains(
                scoped, &candidate, &mut steps,
            )?)))
        }
        ScalarFunction::JsonContainsPath => {
            let parsed = read_json_argument(&values[0])?;
            let parsed: &serde_json::Value = &parsed;
            let mode = scalar_string(&values[1])?;
            let require_all = if mode.eq_ignore_ascii_case("all") {
                true
            } else if mode.eq_ignore_ascii_case("one") {
                false
            } else {
                return Err(ExecError::InvalidExpressionType);
            };
            let mut found = 0_usize;
            let paths = &values[2..];
            for path in paths {
                // JSON_CONTAINS_PATH is a match-exists question, so MySQL
                // allows wildcards here where single-target functions refuse
                // them.
                let steps = json_path_steps(&scalar_string(path)?)?;
                let mut matches: Vec<&serde_json::Value> = Vec::new();
                collect_json_matches(parsed, &steps, &mut matches);
                if !matches.is_empty() {
                    found += 1;
                }
            }
            Ok(Value::Int64(i64::from(if require_all {
                found == paths.len()
            } else {
                found > 0
            })))
        }
        ScalarFunction::JsonObject => {
            let mut members: Vec<(String, JsonScalar)> = Vec::new();
            for (index, pair) in values.as_chunks::<2>().0.iter().enumerate() {
                // MySQL rejects NULL member names, coerces other key types
                // to text, and keeps the LAST occurrence of a duplicate key
                // (verified against 8.4).
                if matches!(pair[0], Value::Null) {
                    return Err(ExecError::InvalidExpressionType);
                }
                let key = scalar_string(&pair[0])?;
                let entry = json_value_of_typed(
                    &pair[1],
                    argument_types.get(index * 2 + 1).copied().flatten(),
                )?;
                if let Some(slot) = members.iter_mut().find(|(existing, _)| *existing == key) {
                    slot.1 = entry;
                } else {
                    members.push((key, entry));
                }
            }
            Ok(json_text_result(
                "json_object",
                mysql_json_object_text(&members),
            ))
        }
        ScalarFunction::JsonArray => Ok(json_text_result(
            "json_array",
            mysql_json_array_text(
                &values
                    .iter()
                    .enumerate()
                    .map(|(index, value)| {
                        json_value_of_typed(value, argument_types.get(index).copied().flatten())
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            ),
        )),
        ScalarFunction::JsonUnquote => {
            let text = scalar_string(&values[0])?;
            match serde_json::from_str::<serde_json::Value>(&text) {
                Ok(serde_json::Value::String(inner)) => Ok(Value::Utf8(inner)),
                _ => Ok(Value::Utf8(text)),
            }
        }
        ScalarFunction::UnixTimestamp => {
            let zone = values.get(1).map(scalar_string).transpose()?;
            let micros = if values.is_empty() {
                Some(Utc::now().timestamp_micros())
            } else {
                let text = scalar_string(&values[0])?;
                // The text is read to the microsecond, a seventh fractional
                // digit rounding the sixth.
                parse_mysql_datetime(&text).ok().and_then(|value| {
                    if let Some(zone) = &zone {
                        let utc = convert_tz(
                            &value.format("%Y-%m-%d %H:%M:%S%.6f").to_string(),
                            zone,
                            "+00:00",
                        )?;
                        Some(
                            parse_mysql_datetime(&utc)
                                .ok()?
                                .and_utc()
                                .timestamp_micros(),
                        )
                    } else {
                        Local
                            .from_local_datetime(&value)
                            .earliest()
                            .map(|value| value.timestamp_micros())
                    }
                })
            };
            let micros = micros
                .filter(|micros| (0..=UNIX_TIMESTAMP_MAX_MICROS).contains(micros))
                .unwrap_or(0);
            // Invalid inputs return zero; NULL was handled before dispatch.
            Ok(Value::Utf8(pintail_types::format_decimal_scaled(
                i128::from(micros),
                6,
            )))
        }
        ScalarFunction::FromUnixTime => {
            let operand = numeric_cast_operand(
                &values[0],
                argument_types,
                DataType::Decimal {
                    precision: 20,
                    scale: 6,
                },
            );
            let numeric = mysql_f64(&operand)?;
            if !numeric.is_finite() || numeric < 0.0 {
                return Ok(Value::Null);
            }
            let text = scalar_string(&operand)?;
            let truncate = matches!(values.get(1), Some(Value::Boolean(true)));
            let micros = if truncate {
                let text = text.trim();
                let end = text
                    .find('.')
                    .map_or(text.len(), |dot| (dot + 7).min(text.len()));
                let plain = text
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || matches!(byte, b'.' | b'+' | b'-'));
                plain
                    .then(|| pintail_types::parse_decimal_scaled(&text[..end], 6))
                    .flatten()
                    .or_else(|| {
                        format!("{:.0}", (numeric * 1_000_000.0).trunc())
                            .parse::<i128>()
                            .ok()
                    })
            } else {
                pintail_types::parse_decimal_rounded(&text, 6)
                    .or_else(|| pintail_types::parse_decimal_scaled(&format!("{numeric:.6}"), 6))
            };
            let Some(micros) = micros
                .and_then(|micros| i64::try_from(micros).ok())
                .filter(|micros| (0..=UNIX_TIMESTAMP_MAX_MICROS).contains(micros))
            else {
                return Ok(Value::Null);
            };
            let utc = chrono::DateTime::from_timestamp_micros(micros)
                .ok_or(ExecError::InvalidDateTime)?;
            let fsp = match data_type {
                Some(DataType::DateTime64 { fsp }) => fsp,
                _ => 0,
            };
            let value = if let Some(zone) = values.get(2) {
                convert_tz(
                    &format_with_fraction(utc.naive_utc(), fsp, "%Y-%m-%d %H:%M:%S"),
                    "+00:00",
                    &scalar_string(zone)?,
                )
                .ok_or(ExecError::InvalidDateTime)?
            } else {
                format_with_fraction(
                    utc.with_timezone(&Local).naive_local(),
                    fsp,
                    "%Y-%m-%d %H:%M:%S",
                )
            };
            Ok(Value::Utf8(value))
        }
        ScalarFunction::If | ScalarFunction::Coalesce | ScalarFunction::NullIf => {
            Err(ExecError::InvalidExpressionType)
        }
    }
    .and_then(|value| match function {
        // The JSON constructors already emit canonical MySQL text. Re-casting
        // would round-trip it through serde_json, whose Number cannot hold a
        // DECIMAL's scale, so {"d": 10.50} would come back as {"d": 10.5}.
        ScalarFunction::JsonObject | ScalarFunction::JsonArray | ScalarFunction::StrToDate => {
            Ok(value)
        }
        _ => cast_scalar(&value, data_type),
    })
}

/// The last second `MySQL`'s `UNIX_TIMESTAMP` and `FROM_UNIXTIME` accept:
/// 3001-01-18 23:59:59 UTC.
const UNIX_TIMESTAMP_MAX: i64 = 32_536_771_199;
const UNIX_TIMESTAMP_MAX_MICROS: i64 = UNIX_TIMESTAMP_MAX * 1_000_000 + 999_999;

/// Text cast to JSON, its numbers read as `MySQL`'s JSON parser reads them
/// (see `pintail_sql::json_field::mysql_json_double`): the one place text
/// becomes a JSON document here, so every later reading is `MySQL`'s.
fn text_as_json(
    target: DataType,
    values: &[Value],
    argument_types: &[Option<DataType>],
) -> Option<Result<Value, ExecError>> {
    match (&values[0], argument_types.first().copied().flatten()) {
        (Value::Utf8(text) | Value::Enum { label: text, .. }, None | Some(DataType::Utf8))
            if target == DataType::Json =>
        {
            let text = pintail_sql::json_field::with_mysql_numbers(text);
            Some(cast_scalar(
                &Value::Utf8(text.into_owned()),
                Some(DataType::Json),
            ))
        }
        _ => None,
    }
}

/// A DECIMAL cast to JSON is a JSON decimal with its own digits (`2.50`,
/// `9007199254740993.00`), as `MySQL` prints it, not the double its text
/// parses to.
fn decimal_as_json(
    target: DataType,
    values: &[Value],
    argument_types: &[Option<DataType>],
) -> Option<Value> {
    match (&values[0], argument_types.first().copied().flatten()) {
        (Value::Utf8(text), Some(DataType::Decimal { .. }))
            if target == DataType::Json
                && serde_json::from_str::<serde_json::Number>(text).is_ok() =>
        {
            Some(Value::Utf8(text.clone()))
        }
        _ => None,
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        hex.push(char::from(b"0123456789abcdef"[usize::from(byte >> 4)]));
        hex.push(char::from(b"0123456789abcdef"[usize::from(byte & 0x0f)]));
    }
    hex
}

/// A binary string's bytes as one character each, so the character-counting
/// string functions count bytes for it, as `MySQL`'s binary charset does.
/// [`chars_as_bytes`] reverses it.
fn bytes_as_chars(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}

fn chars_as_bytes(text: &str) -> Vec<u8> {
    text.chars()
        .map(|character| u8::try_from(character).unwrap_or(b'?'))
        .collect()
}

/// An operand of a binary string function, one character per byte: a text
/// operand contributes its UTF-8 bytes.
fn byte_text(value: &Value) -> Result<String, ExecError> {
    Ok(match value {
        Value::Binary(bytes) => bytes_as_chars(bytes),
        other => bytes_as_chars(scalar_string(other)?.as_bytes()),
    })
}

/// A DATE or DATETIME in the canonical text every stored value carries -
/// `YYYY-MM-DD`, or that and ` HH:MM:SS` with up to six fraction digits -
/// split into its date and its time, when it names a real day and a clock
/// time. Any other spelling takes the general parser.
fn canonical_temporal(text: &str) -> Option<(&str, Option<&str>)> {
    canonical_temporal_parts(text, false)
}

fn canonical_temporal_parts(text: &str, allow_zero: bool) -> Option<(&str, Option<&str>)> {
    canonical_temporal_parts_policy(text, allow_zero, false)
}

fn canonical_temporal_parts_policy(
    text: &str,
    allow_zero: bool,
    allow_invalid: bool,
) -> Option<(&str, Option<&str>)> {
    let bytes = text.as_bytes();
    let digits = |from: usize, to: usize| {
        bytes
            .get(from..to)
            .is_some_and(|part| part.iter().all(u8::is_ascii_digit))
    };
    let number = |from: usize, to: usize| {
        bytes[from..to]
            .iter()
            .fold(0_u32, |total, digit| total * 10 + u32::from(digit - b'0'))
    };
    if !(digits(0, 4)
        && bytes.get(4) == Some(&b'-')
        && digits(5, 7)
        && bytes.get(7) == Some(&b'-')
        && digits(8, 10))
    {
        return None;
    }
    let (year, month, day) = (number(0, 4), number(5, 7), number(8, 10));
    let month_days = if (month == 0 && allow_zero) || (allow_invalid && month <= 12) {
        31
    } else {
        mysql_month_days(year, month)?
    };
    if (!allow_zero && (year == 0 || day == 0)) || day > month_days {
        return None;
    }
    if bytes.len() == 10 {
        return Some((&text[..10], None));
    }
    if allow_zero
        && bytes.len() == 16
        && bytes[10] == b' '
        && digits(11, 13)
        && bytes[13] == b':'
        && digits(14, 16)
        && number(11, 13) < 24
        && number(14, 16) < 60
    {
        return Some((&text[..10], Some(&text[11..])));
    }
    let clock = bytes.len() >= 19
        && bytes[10] == b' '
        && digits(11, 13)
        && bytes[13] == b':'
        && digits(14, 16)
        && bytes[16] == b':'
        && digits(17, 19)
        && number(11, 13) < 24
        && number(14, 16) < 60
        && number(17, 19) < 60;
    let fraction = match bytes.len() {
        19 => true,
        21..=26 => bytes[19] == b'.' && digits(20, bytes.len()),
        _ => false,
    };
    (clock && fraction).then(|| (&text[..10], Some(&text[11..])))
}

/// Invalid day-of-month combinations contribute their nominal day number
/// only when the statement opted into `ALLOW_INVALID_DATES`.
fn datediff_date(text: &str, allow_invalid: bool) -> Result<chrono::NaiveDate, ExecError> {
    match parse_mysql_datetime(text) {
        Ok(value) => Ok(value.date()),
        Err(error) if !allow_invalid => Err(error),
        Err(_) => {
            let (date, _) = canonical_temporal_parts_policy(text, false, true)
                .ok_or(ExecError::InvalidDateTime)?;
            let year = date[..4].parse().map_err(|_| ExecError::InvalidDateTime)?;
            let month = date[5..7].parse().map_err(|_| ExecError::InvalidDateTime)?;
            let day = date[8..10]
                .parse::<i64>()
                .map_err(|_| ExecError::InvalidDateTime)?;
            chrono::NaiveDate::from_ymd_opt(year, month, 1)
                .and_then(|first| first.checked_add_signed(chrono::Duration::days(day - 1)))
                .ok_or(ExecError::InvalidDateTime)
        }
    }
}

/// Whether argument `index` is a stored DATE or DATETIME value.
///
/// A lenient source can hold dates a calendar rejects, such as February
/// 30th. `MySQL` computes with such a stored value as the day it runs into -
/// March 1st - whatever the session's mode, while the same text written as
/// a literal follows the mode and is usually refused.
/// `PERIOD_ADD` and `PERIOD_DIFF`. A period is YYMM or YYYYMM. Both
/// arguments are read as integers, and the unsigned 64-bit month count
/// wraps as `MySQL`'s does.
#[inline(never)]
fn period_arithmetic(
    function: ScalarFunction,
    values: &[Value],
    argument_types: &[Option<DataType>],
) -> Result<Value, ExecError> {
    // A period is YYMM or YYYYMM. Both arguments are read as
    // integers; the unsigned 64-bit month count wraps as MySQL's does.
    let name = if matches!(function, ScalarFunction::PeriodAdd) {
        "period_add"
    } else {
        "period_diff"
    };
    let integer = |index: usize| {
        let value = &values[index];
        let argument_type = argument_types.get(index).copied().flatten();
        // A fraction rounds; text is read by its integer prefix.
        if let Some(rounded) = rounded_integer_operand(value, argument_type) {
            return mysql_i64(&rounded);
        }
        match value {
            // An unsigned value past the signed range reads as its
            // two's-complement negative, which is no period.
            Value::UInt64(number) => Ok(i64::from_ne_bytes(number.to_ne_bytes())),
            Value::Utf8(_) | Value::Binary(_) => {
                mysql_i64(&cast_scalar(value, Some(DataType::Int64))?)
            }
            other => mysql_i64(other),
        }
    };
    let valid = |period: i64| period > 0 && (1..=12).contains(&(period % 100));
    let months = |period: i64| {
        let period = u64::try_from(period).unwrap_or(0);
        let year = match period / 100 {
            year @ 0..=69 => year + 2000,
            year @ 70..=99 => year + 1900,
            year => year,
        };
        year.wrapping_mul(12)
            .wrapping_add(period % 100)
            .wrapping_sub(1)
    };
    let first = integer(0)?;
    let second = integer(1)?;
    if !valid(first) || (matches!(function, ScalarFunction::PeriodDiff) && !valid(second)) {
        return Err(ExecError::WrongArguments(name));
    }
    if matches!(function, ScalarFunction::PeriodDiff) {
        let difference = months(first).wrapping_sub(months(second));
        return Ok(Value::Int64(i64::from_ne_bytes(difference.to_ne_bytes())));
    }
    let moved = months(first).wrapping_add(u64::from_ne_bytes(second.to_ne_bytes()));
    let period = if moved == 0 {
        0
    } else {
        let year = match moved / 12 {
            year @ 0..=69 => year + 2000,
            year @ 70..=99 => year + 1900,
            year => year,
        };
        year.wrapping_mul(100).wrapping_add(moved % 12 + 1)
    };
    Ok(Value::Int64(i64::from_ne_bytes(period.to_ne_bytes())))
}

/// The hour, minute or second of the TIME that text reads as; NULL when
/// it reads as none.
#[inline(never)]
fn text_clock_part(text: &str, part: DatePart) -> Value {
    // The fraction is dropped, not rounded.
    let Some(time) = cast_text_time(text, 6) else {
        return Value::Null;
    };
    let whole = time
        .split_once('.')
        .map_or(time.as_str(), |(whole, _)| whole);
    let mut fields = whole.trim_start_matches('-').split(':');
    let mut field = || fields.next().and_then(|field| field.parse::<i64>().ok());
    let (hour, minute, second) = (field(), field(), field());
    match part {
        DatePart::Hour => hour,
        DatePart::Minute => minute,
        _ => second,
    }
    .map_or(Value::Null, Value::Int64)
}

/// Whether the argument is text as it was written or stored, not a
/// temporal or a number rendered as text.
fn written_text(argument_types: &[Option<DataType>], index: usize) -> bool {
    matches!(
        argument_types.get(index).copied().flatten(),
        None | Some(DataType::Utf8 | DataType::Binary)
    )
}

fn stored_temporal(argument_types: &[Option<DataType>], index: usize) -> bool {
    matches!(
        argument_types.get(index).copied().flatten(),
        Some(DataType::Date32 | DataType::DateTime64 { .. })
    )
}

/// A stored date or datetime, with a day past its month's end carried into
/// the months after it, as `MySQL` counts a stored February 30th.
fn stored_datetime(text: &str) -> Result<NaiveDateTime, ExecError> {
    if let Ok(value) = parse_mysql_datetime(text) {
        return Ok(value);
    }
    let date = datediff_date(text, true)?;
    let time = match text.get(11..).filter(|clock| !clock.is_empty()) {
        Some(clock) => chrono::NaiveTime::parse_from_str(clock, "%H:%M:%S%.f")
            .map_err(|_| ExecError::InvalidDateTime)?,
        None => chrono::NaiveTime::MIN,
    };
    Ok(date.and_time(time))
}

/// `DATE_ADD` by months or years of a date kept as fields, as `MySQL`
/// moves a day past its month's end: the day stays as written unless the
/// month it lands in is shorter, and a year step shortens only a February
/// 29th. NULL outside the years a date can hold.
fn month_interval_of_fields(
    [year, month, day, hour, minute, second, micros]: [u32; 7],
    amount: i64,
    years: bool,
    subtract: bool,
    date_only: bool,
    fsp: Option<u8>,
) -> Value {
    let amount = if subtract {
        amount.checked_neg()
    } else {
        Some(amount)
    };
    let moved = amount.and_then(|amount| {
        if years {
            let year = u32::try_from(i64::from(year).checked_add(amount)?).ok()?;
            let day = if month == 2 && day == 29 && mysql_month_days(year, 2) != Some(29) {
                28
            } else {
                day
            };
            Some((year, month, day))
        } else {
            let period = (i64::from(year) * 12 + i64::from(month) - 1).checked_add(amount)?;
            let year = u32::try_from(period.div_euclid(12)).ok()?;
            let month = u32::try_from(period.rem_euclid(12)).ok()? + 1;
            (period >= 0).then_some(())?;
            Some((year, month, day.min(mysql_month_days(year, month)?)))
        }
    });
    let Some((year, month, day)) = moved.filter(|(year, ..)| *year <= 9999) else {
        return Value::Null;
    };
    let date = format!("{year:04}-{month:02}-{day:02}");
    if date_only {
        return Value::Utf8(date);
    }
    let digits = usize::from(fsp.unwrap_or(if micros == 0 { 0 } else { 6 }).min(6));
    let fraction = format!(".{micros:06}");
    Value::Utf8(format!(
        "{date} {hour:02}:{minute:02}:{second:02}{}",
        if digits == 0 {
            ""
        } else {
            &fraction[..=digits]
        }
    ))
}

/// The date a day-counting function counts from: a stored date past its
/// month's end counts as the day it runs into, as `MySQL` counts a stored
/// February 30th, and so does one written as text under
/// `ALLOW_INVALID_DATES` (`policy`).
fn counted_date(
    values: &[Value],
    argument_types: &[Option<DataType>],
    policy: Option<&Value>,
) -> Result<chrono::NaiveDate, ExecError> {
    let text = scalar_string(&values[0])?;
    match parse_mysql_datetime(&text) {
        Ok(value) => Ok(value.date()),
        Err(error) if stored_temporal(argument_types, 0) || allows_invalid_dates(policy) => {
            stored_datetime(&text)
                .map(|value| value.date())
                .map_err(|_| error)
        }
        Err(error) => Err(error),
    }
}

/// Whether the binder marked a date argument written as text as read under
/// `ALLOW_INVALID_DATES`: a signed policy literal with bit 2 set, appended
/// only in that mode and only after an argument that is not a stored
/// temporal. Such text may name a day past its month's end, which `MySQL`
/// then counts as the day it runs into, as it counts a stored one.
fn allows_invalid_dates(policy: Option<&Value>) -> bool {
    matches!(policy, Some(Value::Int64(policy)) if policy & 4 != 0)
}

/// The calendar fields of a date no calendar holds, as `MySQL` keeps them
/// for `DATE_FORMAT`: a zero month or day in any spelling it reads as a
/// date (`2024-02-00`, `20240200`), and a day past its month's end when
/// stored (only `ALLOW_INVALID_DATES` could have written it) or written
/// under `ALLOW_INVALID_DATES` (policy bit 2). A zero date written as text
/// is refused under `NO_ZERO_DATE` (bit 0); the number zero, and a stored
/// zero date, are not. Year, month, day, hour, minute, second and
/// microsecond; `None` for anything else.
fn partial_calendar(text: &str, stored: bool, written: bool, policy: u64) -> Option<[u32; 7]> {
    let text = text.trim();
    let calendar = temporal::stored_calendar(text).or_else(|| {
        let parts = if text.bytes().all(|byte| byte.is_ascii_digit()) {
            temporal::numeric_calendar(text.parse().ok()?)
        } else {
            temporal::loose_calendar(text)
        };
        parts
            .filter(|[_, month, day, ..]| *month == 0 || *day == 0)
            .map(|[year, month, day, hour, minute, second]| {
                [year, month, day, hour, minute, second, 0]
            })
    })?;
    let [year, month, day, ..] = calendar;
    // Zero only when the clock is zero too: '0000-00-00 10:11:12' formats.
    if written && policy & 1 != 0 && calendar.iter().all(|part| *part == 0) {
        return None;
    }
    (stored
        || policy & 4 != 0
        || month == 0
        || day == 0
        || mysql_month_days(year, month).is_some_and(|days| day <= days))
    .then_some(calendar)
}

fn mysql_month_days(year: u32, month: u32) -> Option<u32> {
    Some(match month {
        2 if year != 0
            && ((year.is_multiple_of(4) && !year.is_multiple_of(100))
                || year.is_multiple_of(400)) =>
        {
            29
        }
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return None,
    })
}

/// A calendar cast validates zero components separately from invalid civil
/// dates. Its policy was captured at binding, before execution moves threads.
/// Calendar fields a cast to `DATE` or `DATETIME(fsp)` answers with, under
/// the session's zero-date policy; a fraction the source did not carry is
/// zeros.
fn zero_calendar_cast(parts: [u32; 6], policy: u64, target: DataType) -> Value {
    match (
        temporal::policy_calendar(parts, policy, target != DataType::Date32),
        target,
    ) {
        (Value::Utf8(mut text), DataType::DateTime64 { fsp }) if fsp > 0 => {
            text.push('.');
            text.extend(std::iter::repeat_n('0', usize::from(fsp)));
            Value::Utf8(text)
        }
        (answer, _) => answer,
    }
}

fn cast_partial_calendar(value: &Value, target: DataType, policy: Option<&Value>) -> Option<Value> {
    if !matches!(target, DataType::Date32 | DataType::DateTime64 { .. }) {
        return None;
    }
    let Some(Value::UInt64(policy)) = policy else {
        return None;
    };
    let text = scalar_string(value).ok()?;
    let text = if matches!(text.len(), 8 | 14) && text.bytes().all(|byte| byte.is_ascii_digit()) {
        let date = format!("{}-{}-{}", &text[..4], &text[4..6], &text[6..8]);
        if text.len() == 14 {
            format!("{date} {}:{}:{}", &text[8..10], &text[10..12], &text[12..])
        } else {
            date
        }
    } else {
        text
    };
    let Some((date, clock)) = canonical_temporal_parts_policy(&text, true, true) else {
        // Any punctuation between the parts, as MySQL reads a date:
        // '12:00:00-12.34.56' is 2012-00-00 12:34:56.
        // Only a zero month or day needs this reading; any other date keeps
        // the paths that round its fraction.
        return temporal::loose_calendar(&text)
            .filter(|[_, month, day, ..]| *month == 0 || *day == 0)
            .map(|parts| zero_calendar_cast(parts, *policy, target));
    };
    let year: u32 = date[..4].parse().ok()?;
    let month: u32 = date[5..7].parse().ok()?;
    let day: u32 = date[8..].parse().ok()?;
    // A zero date with a clock is not the zero date NO_ZERO_DATE refuses.
    let clockless =
        clock.is_none_or(|clock| !clock.bytes().any(|byte| (b'1'..=b'9').contains(&byte)));
    if (policy & 1 != 0 && year == 0 && month == 0 && day == 0 && clockless)
        || (policy & 2 != 0
            && (year != 0 || month != 0 || day != 0 || !clockless)
            && (month == 0 || day == 0))
        || (policy & 4 == 0 && month != 0 && day > mysql_month_days(year, month)?)
    {
        return Some(Value::Null);
    }
    // Civil dates use the ordinary rounding and carry path.
    if canonical_temporal(&text).is_some() {
        return None;
    }
    match target {
        DataType::Date32 => Some(Value::Utf8(date.to_owned())),
        DataType::DateTime64 { fsp } => {
            let clock = cast_mysql_time(clock.unwrap_or("00:00:00"), fsp)?;
            if clock.starts_with("24:") {
                return Some(Value::Null);
            }
            Some(Value::Utf8(format!("{date} {clock}")))
        }
        _ => None,
    }
}

/// A DATE or DATETIME value cast to a calendar type, which keeps what it
/// holds - a zero date, a zero month or day, a day past its month's end -
/// in every mode: `MySQL` validates text it parses, not a value that is
/// already a date. The one exception is a `TIMESTAMP` column's zero
/// (policy bit 4), which reads as no date at all under `NO_ZERO_DATE`.
/// `None` for any other source, and for a civil date, which takes the
/// ordinary rounding path.
fn typed_calendar_cast(
    values: &[Value],
    argument_types: &[Option<DataType>],
    target: DataType,
) -> Option<Value> {
    if !matches!(target, DataType::Date32 | DataType::DateTime64 { .. }) {
        return None;
    }
    let source = argument_types.first().copied().flatten();
    if !matches!(source, Some(DataType::Date32 | DataType::DateTime64 { .. })) {
        return None;
    }
    let value = values.first()?;
    if let Some(Value::UInt64(policy)) = values.get(1)
        && policy & pintail_sql::CALENDAR_COPY_CHECK != 0
    {
        return Some(copied_calendar(value, *policy, target));
    }
    if let Some(Value::UInt64(policy)) = values.get(1)
        && policy & 0b1_0001 == 0b1_0001
        && let Value::Utf8(text) = value
        && text.starts_with("0000-00-00")
        && !text.bytes().any(|byte| (b'1'..=b'9').contains(&byte))
    {
        return Some(Value::Null);
    }
    cast_temporal_carrier(value, source, target, None)
}

/// A calendar value as `MySQL` writes it into a grouping, deduplication or
/// union result: the zero date in place of a day past its month's end
/// (unless the policy allows invalid dates, bit 2) and of a zero month or
/// day under `NO_ZERO_IN_DATE` (bit 1); any other value as it is.
fn copied_calendar(value: &Value, policy: u64, target: DataType) -> Value {
    let Value::Utf8(text) = value else {
        return value.clone();
    };
    let Some((date, _)) = canonical_temporal_parts_policy(text, true, true) else {
        return value.clone();
    };
    let field = |range: std::ops::Range<usize>| date[range].parse::<u32>().unwrap_or(0);
    let (year, month, day) = (field(0..4), field(5..7), field(8..10));
    let zero = year == 0 && month == 0 && day == 0;
    let past_end = month != 0 && mysql_month_days(year, month).is_some_and(|days| day > days);
    let rejected =
        (policy & 4 == 0 && past_end) || (policy & 2 != 0 && !zero && (month == 0 || day == 0));
    if !rejected {
        return value.clone();
    }
    Value::Utf8(match target {
        DataType::Date32 => "0000-00-00".to_owned(),
        DataType::DateTime64 { fsp: 0 } => "0000-00-00 00:00:00".to_owned(),
        DataType::DateTime64 { fsp } => {
            format!("0000-00-00 00:00:00.{}", "0".repeat(usize::from(fsp)))
        }
        _ => return value.clone(),
    })
}

/// Stored and typed temporal values already passed their producer's validity
/// rules. A cast must preserve their zero components rather than parse them
/// again as untyped strings under civil-calendar rules.
#[allow(clippy::too_many_lines)]
fn cast_temporal_carrier(
    value: &Value,
    source: Option<DataType>,
    target: DataType,
    statement_date: Option<&Value>,
) -> Option<Value> {
    if matches!(target, DataType::Date32 | DataType::DateTime64 { .. })
        && matches!(
            source,
            Some(
                DataType::Int8
                    | DataType::Int16
                    | DataType::Int32
                    | DataType::Int64
                    | DataType::UInt8
                    | DataType::UInt16
                    | DataType::UInt32
                    | DataType::UInt64
                    | DataType::Float32
                    | DataType::Float64
                    | DataType::Decimal { .. }
            )
        )
    {
        let text = scalar_string(value).ok()?;
        let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
        if let Some(datetime) = whole.parse().ok().and_then(temporal::numeric_datetime) {
            let clocked = !fraction.is_empty() && whole.parse::<i128>().ok()? >= 101_000_000;
            if target == DataType::Date32 {
                // The number is a DATETIME first: a fraction that rounds
                // past the last microsecond of its day is the next day.
                if clocked
                    && let Some(Value::Utf8(rounded)) = cast_datetime_precision(
                        &Value::Utf8(format!(
                            "{}.{fraction}",
                            datetime.format("%Y-%m-%d %H:%M:%S")
                        )),
                        DataType::DateTime64 { fsp: 6 },
                        statement_date,
                    )
                    && let Some(date) = rounded.get(..10)
                {
                    return Some(Value::Utf8(date.to_owned()));
                }
                return Some(Value::Utf8(datetime.format("%Y-%m-%d").to_string()));
            }
            let mut calendar = datetime.format("%Y-%m-%d %H:%M:%S").to_string();
            // A numeric date has no clock to which a fraction can belong.
            if !fraction.is_empty() && whole.parse::<i128>().ok()? >= 101_000_000 {
                calendar.push('.');
                calendar.push_str(fraction);
            }
            return cast_datetime_precision(&Value::Utf8(calendar), target, statement_date);
        }
        // A zero month or day has no civil date; read the fields as MySQL does
        // and let the session's zero-date policy decide.
        if let Some(Value::UInt64(policy)) = statement_date
            && let Some(parts) = whole
                .trim()
                .parse::<i128>()
                .ok()
                .and_then(temporal::numeric_calendar)
        {
            return Some(zero_calendar_cast(parts, *policy, target));
        }
    }
    if matches!(target, DataType::Time64 { .. })
        && matches!(
            source,
            Some(
                DataType::Int8
                    | DataType::Int16
                    | DataType::Int32
                    | DataType::Int64
                    | DataType::UInt8
                    | DataType::UInt16
                    | DataType::UInt32
                    | DataType::UInt64
                    | DataType::Float32
                    | DataType::Float64
                    | DataType::Decimal { .. }
            )
        )
    {
        let text = scalar_string(value).ok()?;
        let whole = text.trim_start_matches(['-', '+']).split('.').next()?;
        // A number shaped like a DATETIME is its time of day, and a
        // fraction rounds within that time: the last instant of a day
        // rounds to 24:00:00, never to midnight of the next.
        if let DataType::Time64 { fsp } = target
            && let Some((_, fraction)) = text.split_once('.')
            && whole.parse::<i128>().ok()? >= 101_000_000
            && let Some(datetime) = whole.parse().ok().and_then(temporal::numeric_datetime)
        {
            let clock = format!("{}.{fraction}", datetime.format("%H:%M:%S"));
            return Some(cast_mysql_time(&clock, fsp).map_or(Value::Null, Value::Utf8));
        }
        if whole.parse::<u64>().ok()? > 8_385_959 && parse_mysql_datetime(&text).is_err() {
            return Some(Value::Null);
        }
    }
    if matches!(source, Some(DataType::Time64 { .. }))
        && matches!(target, DataType::Date32 | DataType::DateTime64 { .. })
    {
        let time = parse_temporal_micros(&scalar_string(value).ok()?)?;
        let date = statement_date
            .map(scalar_string)
            .transpose()
            .ok()?
            .unwrap_or_else(|| Local::now().format("%Y-%m-%d").to_string());
        let midnight = parse_mysql_datetime(&date)
            .ok()?
            .and_utc()
            .timestamp_micros();
        let datetime = render_datetime_micros(i128::from(midnight) + time.micros, 6)?;
        return Some(cast_scalar(&Value::Utf8(datetime), Some(target)).unwrap_or(Value::Null));
    }
    if !matches!(source, Some(DataType::Date32 | DataType::DateTime64 { .. })) {
        return None;
    }
    let Value::Utf8(text) = value else {
        return None;
    };
    let (date, time) = canonical_temporal_parts_policy(text, true, true)?;
    let clock = time.unwrap_or("00:00:00");
    match target {
        DataType::Date32 => Some(Value::Utf8(date.to_owned())),
        DataType::Time64 { fsp } => {
            Some(cast_mysql_time(clock, fsp).map_or(Value::Null, Value::Utf8))
        }
        DataType::DateTime64 { fsp } if canonical_temporal(text).is_none() => {
            let clock = cast_mysql_time(clock, fsp)?;
            if clock.starts_with("24:") {
                return Some(Value::Null);
            }
            Some(Value::Utf8(format!("{date} {clock}")))
        }
        _ => None,
    }
}

/// A canonical DATE or DATETIME rendered as `DATETIME(fsp)` by padding, when
/// no fraction digit has to be rounded away.
fn canonical_datetime_at(text: &str, fsp: u8) -> Option<String> {
    let (date, time) = canonical_temporal(text)?;
    let time = time.unwrap_or("00:00:00");
    let digits = time.len().saturating_sub(9);
    let fsp = usize::from(fsp);
    if digits > fsp {
        return None;
    }
    let mut rendered = String::with_capacity(20 + fsp);
    rendered.push_str(date);
    rendered.push(' ');
    rendered.push_str(time);
    if fsp > 0 {
        if digits == 0 {
            rendered.push('.');
        }
        rendered.extend(std::iter::repeat_n('0', fsp - digits));
    }
    Some(rendered)
}

/// A whole-second TIME in its canonical text, `[-]HH:MM:SS` with two or
/// three hour digits and no fraction beyond zeros, as its number `[-]HHMMSS`.
fn whole_second_time_number(text: &str) -> Option<i64> {
    let (negative, body) = text
        .strip_prefix('-')
        .map_or((false, text), |body| (true, body));
    let (clock, fraction) = body.split_once('.').unwrap_or((body, ""));
    if !fraction.bytes().all(|digit| digit == b'0') || fraction.len() > 6 {
        return None;
    }
    let mut parts = clock.split(':');
    let (hours, minutes, seconds) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some()
        || !(2..=3).contains(&hours.len())
        || minutes.len() != 2
        || seconds.len() != 2
    {
        return None;
    }
    let parse = |part: &str| {
        part.bytes()
            .all(|digit| digit.is_ascii_digit())
            .then(|| part.parse::<i64>().ok())
            .flatten()
    };
    let (hours, minutes, seconds) = (parse(hours)?, parse(minutes)?, parse(seconds)?);
    if hours > 838 || minutes > 59 || seconds > 59 {
        return None;
    }
    let number = hours * 10_000 + minutes * 100 + seconds;
    Some(if negative { -number } else { number })
}

/// A TIME read as a number is `[-]HHMMSS[.ffffff]` in `MySQL`: `TIME + 0`,
/// `CAST(t AS DECIMAL)` and a comparison between TIME values all see that
/// number. It keeps the time order, since minutes and seconds stay below
/// 60, where the text form does not: `-100:00:00` sorts below `-00:00:01`.
fn time_as_number(value: &Value) -> Value {
    let parsed = match value {
        Value::Utf8(text) => parse_temporal_micros(text),
        _ => None,
    };
    let Some(parsed) = parsed.filter(|parsed| !parsed.datetime) else {
        return value.clone();
    };
    let magnitude = parsed.micros.unsigned_abs();
    let seconds = magnitude / 1_000_000;
    let number = seconds / 3600 * 10_000 + seconds / 60 % 60 * 100 + seconds % 60;
    let sign = if parsed.micros < 0 { "-" } else { "" };
    Value::Utf8(format!("{sign}{number}.{:06}", magnitude % 1_000_000))
}

/// A DATE or DATETIME read as a number is its digits, YYYYMMDD or
/// YYYYMMDDHHMMSS[.fraction]; an integer target rounds the fraction.
fn date_as_number(value: &Value, target: DataType) -> Option<Value> {
    let Value::Utf8(text) = value else {
        return None;
    };
    let bytes = text.as_bytes();
    if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    let digits = whole
        .bytes()
        .filter(u8::is_ascii_digit)
        .map(char::from)
        .collect::<String>();
    if !matches!(digits.len(), 8 | 14) {
        return None;
    }
    if matches!(target, DataType::Int64 | DataType::UInt64) {
        let number = digits.parse::<i64>().ok()?;
        let round_up = fraction
            .as_bytes()
            .first()
            .is_some_and(|digit| *digit >= b'5');
        return Some(Value::Int64(number + i64::from(round_up)));
    }
    Some(Value::Utf8(if fraction.is_empty() {
        digits
    } else {
        format!("{digits}.{fraction}")
    }))
}

/// The operand a numeric cast reads: a TIME, DATE or DATETIME argument as
/// its number.
fn numeric_cast_operand<'a>(
    value: &'a Value,
    argument_types: &[Option<DataType>],
    target: DataType,
) -> std::borrow::Cow<'a, Value> {
    let numeric = matches!(
        target,
        DataType::Decimal { .. }
            | DataType::Int64
            | DataType::UInt64
            | DataType::Float32
            | DataType::Float64
    );
    // Bytes cast to an integer spell it as characters do, so they take the
    // text's path whole: its integer prefix, its sign, its saturation.
    if matches!(target, DataType::Int64 | DataType::UInt64)
        && let Value::Binary(bytes) = value
    {
        return std::borrow::Cow::Owned(Value::Utf8(numeric_bytes_text(bytes).to_owned()));
    }
    // A JSON scalar converts as the value it holds: a string as its text, a
    // boolean as 1 or 0. A JSON null, an array and an object are 0.
    if numeric
        && matches!(argument_types.first(), Some(Some(DataType::Json)))
        && let Value::Utf8(text) = value
        && let Ok(document) = serde_json::from_str::<serde_json::Value>(text)
    {
        match document {
            serde_json::Value::String(text) => {
                return std::borrow::Cow::Owned(Value::Utf8(text));
            }
            serde_json::Value::Bool(truth) => {
                return std::borrow::Cow::Owned(Value::Int64(i64::from(truth)));
            }
            serde_json::Value::Number(_) => {}
            _ => return std::borrow::Cow::Owned(Value::Int64(0)),
        }
    }
    if numeric && matches!(argument_types.first(), Some(Some(DataType::Time64 { .. }))) {
        // An integer target reads a whole-second TIME straight from its
        // text; the general path renders the number only to parse it back.
        if matches!(target, DataType::Int64 | DataType::UInt64)
            && let Value::Utf8(text) = value
        {
            if let Some(number) = whole_second_time_number(text) {
                return std::borrow::Cow::Owned(Value::Int64(number));
            }
            if let Some(time) = parse_temporal_micros(text).filter(|time| !time.datetime) {
                let seconds = (time.micros.unsigned_abs() + 500_000) / 1_000_000;
                let packed = seconds / 3600 * 10_000 + seconds / 60 % 60 * 100 + seconds % 60;
                if let Ok(number) = i64::try_from(packed) {
                    return std::borrow::Cow::Owned(Value::Int64(if time.micros < 0 {
                        -number
                    } else {
                        number
                    }));
                }
            }
        }
        std::borrow::Cow::Owned(time_as_number(value))
    } else if numeric
        && matches!(
            argument_types.first(),
            Some(Some(DataType::Date32 | DataType::DateTime64 { .. }))
        )
        && let Some(number) = date_as_number(value, target)
    {
        std::borrow::Cow::Owned(number)
    } else if matches!(target, DataType::Int64 | DataType::UInt64)
        && let Some(rounded) =
            rounded_integer_operand(value, argument_types.first().copied().flatten())
    {
        std::borrow::Cow::Owned(rounded)
    } else {
        std::borrow::Cow::Borrowed(value)
    }
}

fn expression_calendar_locale(
    values: &[Value],
    index: usize,
) -> &'static crate::calendar_locale::CalendarLocale {
    let locale = match values.get(index) {
        Some(Value::UInt64(id)) => usize::try_from(*id).unwrap_or(0),
        _ => 0,
    };
    crate::calendar_locale::locale(locale)
}

/// A fractional number rounded to the integer `CAST AS SIGNED`/`UNSIGNED`
/// answers, which the integer readers would otherwise truncate. `MySQL`
/// rounds a float half to even (`CAST(2.5e0 AS SIGNED)` is 2) and an exact
/// decimal half away from zero (`CAST(2.5 AS SIGNED)` is 3). Text is read
/// by its integer prefix and is left alone: `CAST('2.5' AS SIGNED)` is 2.
fn rounded_integer_operand(value: &Value, argument_type: Option<DataType>) -> Option<Value> {
    match value {
        Value::Float64(number) if number.get().fract() != 0.0 => {
            Some(Value::float64(number.get().round_ties_even()))
        }
        Value::DecimalAverage(average) if average.label.contains('.') => {
            pintail_types::parse_decimal_rounded(&average.label, 0)
                .map(|units| Value::Utf8(units.to_string()))
        }
        Value::Utf8(text)
            if matches!(argument_type, Some(DataType::Decimal { .. })) && text.contains('.') =>
        {
            pintail_types::parse_decimal_rounded(text, 0)
                .map(|units| Value::Utf8(units.to_string()))
        }
        _ => None,
    }
}

fn scalar_string(value: &Value) -> Result<String, ExecError> {
    match value {
        Value::Null => Ok(String::new()),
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

/// Renders a parsed datetime at `MySQL`'s fractional-second precision. A
/// zero `fsp` prints no decimal point at all, which is what `MySQL` does for
/// `CAST(x AS DATETIME)` without an explicit precision.
fn format_with_fraction(value: NaiveDateTime, fsp: u8, pattern: &str) -> String {
    let base = value.format(pattern).to_string();
    if fsp == 0 {
        return base;
    }
    let micros = format!("{:06}", value.and_utc().timestamp_subsec_micros());
    format!("{base}.{}", &micros[..usize::from(fsp).min(6)])
}

/// An exact number's own text when it carries fewer fraction digits than
/// `scale`: an integer, or decimal text at a narrower scale.
fn narrower_decimal_label(value: &Value, scale: u8) -> Option<String> {
    let fraction = |text: &str| {
        text.split_once('.')
            .map_or(0, |(_, fraction)| fraction.len())
    };
    match value {
        Value::Int64(value) if scale > 0 => Some(value.to_string()),
        Value::UInt64(value) if scale > 0 => Some(value.to_string()),
        Value::Boolean(value) if scale > 0 => Some(u8::from(*value).to_string()),
        Value::Utf8(text) if fraction(text) < usize::from(scale) => Some(text.clone()),
        Value::DecimalAverage(average) if fraction(&average.label) < usize::from(scale) => {
            Some(average.label.clone())
        }
        _ => None,
    }
}

fn cast_datetime_precision(
    value: &Value,
    target: DataType,
    policy: Option<&Value>,
) -> Option<Value> {
    let DataType::DateTime64 { fsp } = target else {
        return None;
    };
    let text = scalar_string(value).ok()?;
    let parsed = temporal::parse_calendar_cast(&text).ok()?.and_utc();
    let nanos = i128::from(parsed.timestamp()) * 1_000_000_000
        + i128::from(parsed.timestamp_subsec_nanos());
    let quantum = 10_i128.pow(u32::from(9 - fsp.min(6)));
    let truncate = matches!(policy, Some(Value::UInt64(bits)) if bits & 8 != 0);
    // The text is read to the microsecond first and the cast rounds that:
    // `.1234995` is `.123500` and then `.124` at three digits.
    let nanos = if truncate {
        nanos
    } else {
        (nanos + 500).div_euclid(1_000) * 1_000
    };
    let rounded = (nanos + if truncate { 0 } else { quantum / 2 }).div_euclid(quantum) * quantum;
    let micros = i64::try_from(rounded / 1_000).ok()?;
    Some(pintail_types::format_datetime_micros(micros, fsp).map_or(Value::Null, Value::Utf8))
}

fn cast_scalar(value: &Value, data_type: Option<DataType>) -> Result<Value, ExecError> {
    if matches!(value, Value::Null) {
        return Ok(Value::Null);
    }
    // Exact decimal coercion runs before the storage-type collapse: decimals
    // store as canonical text, so collapsing first would lose the scale.
    if let Some(DataType::Decimal { precision, scale }) = data_type {
        return cast_decimal(value, precision, scale);
    }
    // Temporal targets likewise collapse to the Utf8 carrier, so without
    // this they would pass their input through untouched — `CAST(ts AS DATE)`
    // has to truncate the time, not merely relabel the column. MySQL answers
    // NULL for a value it cannot interpret rather than raising.
    match data_type {
        Some(DataType::Float32) => {
            // Narrow once; subsequent numeric consumers read the narrowed bits.
            #[allow(clippy::cast_possible_truncation)]
            let narrowed = mysql_f64(value)? as f32;
            return if narrowed.is_finite() {
                Ok(Value::float64(f64::from(narrowed)))
            } else {
                Err(ExecError::NumericOverflow)
            };
        }
        Some(DataType::Date32) => {
            let text = scalar_string(value)?;
            if let Some((date, _)) = canonical_temporal(&text) {
                return Ok(Value::Utf8(date.to_owned()));
            }
            // A value this coerces is already a date: the branch of a
            // COALESCE, IF or GREATEST over calendar columns, whose zero or
            // partial date MySQL passes through unchanged.
            if let Some(kept) =
                cast_temporal_carrier(value, Some(DataType::Date32), DataType::Date32, None)
            {
                return Ok(kept);
            }
            // The date of the value the text reads as: a last microsecond
            // rounded up is the next day.
            return Ok(parse_mysql_datetime(&text)
                .or_else(|_| temporal::parse_calendar_cast(&text))
                .map_or_else(
                    |_| unreadable_datetime(&text),
                    |parsed| Value::Utf8(parsed.date().format("%Y-%m-%d").to_string()),
                ));
        }
        Some(DataType::DateTime64 { fsp }) => {
            let text = scalar_string(value)?;
            if let Some(widened) = canonical_datetime_at(&text, fsp) {
                return Ok(Value::Utf8(widened));
            }
            if let Some(kept) = cast_temporal_carrier(
                value,
                Some(DataType::DateTime64 { fsp: 6 }),
                DataType::DateTime64 { fsp },
                None,
            ) {
                return Ok(kept);
            }
            return Ok(temporal::parse_calendar_cast(&text).map_or_else(
                |_| unreadable_datetime(&text),
                |parsed| Value::Utf8(format_with_fraction(parsed, fsp, "%Y-%m-%d %H:%M:%S")),
            ));
        }
        Some(DataType::Time64 { fsp }) => {
            return Ok(
                cast_mysql_time(&scalar_string(value)?, fsp).map_or(Value::Null, Value::Utf8)
            );
        }
        Some(DataType::Json) => {
            // A DOUBLE is a JSON double whatever it prints as: 1e0 is the
            // document `1.0`, where its text `1` would parse as an integer.
            if matches!(value, Value::Float64(_)) {
                return Ok(Value::Utf8(mysql_json_text(&json_value_of(value))));
            }
            let text = scalar_string(value)?;
            // `-0` is the integer 0 to MySQL's JSON parser, not a double.
            if text.trim() == "-0" {
                return Ok(Value::Utf8("0".to_owned()));
            }
            let document =
                serde_json::from_str(&text).map_err(|_| ExecError::InvalidExpressionType)?;
            return Ok(Value::Utf8(mysql_json_text(&document)));
        }
        _ => {}
    }
    match data_type.map(DataType::storage_type) {
        None => Ok(Value::Null),
        Some(DataType::Boolean) => Ok(mysql_truth(value)?.map_or(Value::Null, Value::Boolean)),
        // CAST AS SIGNED wraps a value above i64::MAX back down through
        // two's complement, so CAST(CAST(-1 AS UNSIGNED) AS SIGNED) is -1.
        Some(DataType::Int64) => Ok(Value::Int64(match value {
            Value::UInt64(unsigned) if *unsigned > i64::MAX.cast_unsigned() => {
                (*unsigned).cast_signed()
            }
            other => mysql_i64(other)?,
        })),
        // CAST AS UNSIGNED wraps a negative through two's complement, as
        // MySQL does: CAST(-1 AS UNSIGNED) is 18446744073709551615, not an
        // overflow (conformance suite). A negative decimal STRING wraps the
        // same way. Only the explicit cast wraps - arithmetic coercions
        // elsewhere still refuse.
        Some(DataType::UInt64) => Ok(Value::UInt64(match value {
            Value::Int64(signed) if *signed < 0 => (*signed).cast_unsigned(),
            // A float converts through a signed integer, as MySQL's does:
            // -1.5 wraps to 18446744073709551614 and 1e19 stops at the
            // signed maximum (the overflow is answered by the caller).
            Value::Float64(_) => mysql_i64(value)?.cast_unsigned(),
            Value::Utf8(text) | Value::Enum { label: text, .. }
                if text.trim_start().starts_with('-') =>
            {
                mysql_i64(value)?.cast_unsigned()
            }
            Value::DecimalAverage(average) if average.label.trim_start().starts_with('-') => {
                mysql_i64(value)?.cast_unsigned()
            }
            other => mysql_u64(other)?,
        })),
        Some(DataType::Float64) => Ok(Value::float64(mysql_f64(value)?)),
        Some(DataType::Utf8) => Ok(Value::Utf8(scalar_string(value)?)),
        // Bytes shaped to bytes pass through: a JSON sort key (or any real
        // binary result) is not UTF-8 and must not detour through text.
        Some(DataType::Binary) => Ok(match value {
            Value::Binary(bytes) => Value::Binary(bytes.clone()),
            other => Value::Binary(scalar_string(other)?.into_bytes()),
        }),
        Some(_) => unreachable!("storage_type returns a physical scalar type"),
    }
}

/// An explicit `CAST` to an integer whose operand does not fit, as `MySQL`
/// answers it rather than refusing. Text reads its leading integer and
/// saturates to the unsigned range, then `SIGNED` reinterprets the bits:
/// `CAST('18446744073709551616' AS SIGNED)` is -1. A number saturates to
/// the signed range instead - `CAST(18446744073709551616 AS SIGNED)` is
/// 9223372036854775807 - except that an exact decimal above it still reaches
/// the top of the unsigned range under `UNSIGNED`. A negative that does not
/// fit stops at `i64::MIN` either way, reinterpreted under `UNSIGNED`.
/// `None` for any other target, or a value with no number to read.
fn saturated_integer_cast(
    value: &Value,
    argument_type: Option<DataType>,
    target: DataType,
) -> Option<Value> {
    let unsigned = match target.storage_type() {
        DataType::Int64 => false,
        DataType::UInt64 => true,
        _ => return None,
    };
    let exact = matches!(argument_type, Some(DataType::Decimal { .. }));
    let numeric = exact
        || matches!(
            argument_type,
            Some(
                DataType::Float32
                    | DataType::Float64
                    | DataType::Boolean
                    | DataType::Int8
                    | DataType::Int16
                    | DataType::Int32
                    | DataType::Int64
                    | DataType::UInt8
                    | DataType::UInt16
                    | DataType::UInt32
                    | DataType::UInt64
            )
        );
    // Bytes spell a number as characters do.
    let spelled = |value: &'_ Value| match value {
        Value::Binary(bytes) => Some(numeric_bytes_text(bytes).to_owned()),
        other => other.text().map(str::to_owned),
    };
    let negative = match value {
        Value::Float64(number) => number.get() < 0.0,
        other => spelled(other)?.trim_start().starts_with('-'),
    };
    if negative {
        return Some(if unsigned {
            Value::UInt64(i64::MIN.cast_unsigned())
        } else {
            Value::Int64(i64::MIN)
        });
    }
    let top = if numeric {
        if unsigned && exact {
            u64::MAX
        } else {
            i64::MAX.cast_unsigned()
        }
    } else {
        let digits = spelled(value)?
            .trim_start()
            .trim_start_matches('+')
            .bytes()
            .take_while(u8::is_ascii_digit)
            .fold(0_u128, |total, digit| {
                total
                    .saturating_mul(10)
                    .saturating_add(u128::from(digit - b'0'))
            });
        u64::try_from(digits).unwrap_or(u64::MAX)
    };
    Some(if unsigned {
        Value::UInt64(top)
    } else {
        Value::Int64(top.cast_signed())
    })
}

/// Converts `MySQL`'s interval-shaped `TIME` syntax without routing through a
/// civil clock type. Hours may exceed 23, optional day prefixes are folded
/// into hours, compact numerics are read as HHMMSS, and the declared FSP is
/// rounded before the documented +/-838:59:59 clamp.
fn cast_decimal_integer(value: &Value, target: DataType) -> Result<Value, ExecError> {
    let text = scalar_string(value)?;
    let rounded =
        pintail_types::parse_decimal_wide_rounded(&text, 0).ok_or(ExecError::NumericOverflow)?;
    let minimum = pintail_types::WideInt::from_i128(i128::from(i64::MIN));
    let maximum = pintail_types::WideInt::from_i128(if target == DataType::UInt64 {
        i128::from(u64::MAX)
    } else {
        i128::from(i64::MAX)
    });
    let clamped = rounded.clamp(minimum, maximum);
    if clamped != rounded {
        crate::execution::record_conversion_warning(format!(
            "Truncated incorrect DECIMAL value: '{text}'"
        ));
    }
    let integer = clamped.to_i128().ok_or(ExecError::NumericOverflow)?;
    if target == DataType::UInt64 {
        Ok(Value::UInt64(
            u64::try_from(integer.rem_euclid(1_i128 << 64))
                .map_err(|_| ExecError::NumericOverflow)?,
        ))
    } else {
        Ok(Value::Int64(
            i64::try_from(integer).map_err(|_| ExecError::NumericOverflow)?,
        ))
    }
}

/// Text read as a TIME and rendered with `fsp` fraction digits, rounded
/// and clamped to the type's range.
fn cast_text_time(text: &str, fsp: u8) -> Option<String> {
    let time = temporal::text_time_of(text)?;
    // The text is read to the microsecond first, rounding there, and that
    // value is then rounded to `fsp`: `.2324995` at three digits is
    // `.232500` and so `.233`.
    let micros = (fsp < 6 && time.fraction.len() > 6)
        .then(|| {
            format_mysql_time(
                false,
                time.hours,
                time.minutes,
                time.seconds,
                &time.fraction,
                6,
            )
        })
        .flatten();
    let fields = micros.as_deref().and_then(|micros| {
        let (clock, fraction) = micros.split_once('.')?;
        let mut parts = clock.split(':');
        Some((
            parts.next()?.parse::<u64>().ok()?,
            parts.next()?.parse::<u64>().ok()?,
            parts.next()?.parse::<u64>().ok()?,
            fraction,
        ))
    });
    let (hours, minutes, seconds, fraction) =
        fields.unwrap_or((time.hours, time.minutes, time.seconds, &time.fraction));
    let rendered = format_mysql_time(time.negative, hours, minutes, seconds, fraction, fsp)?;
    // A written minus sign survives a zero: `-0` is `-00:00:00`.
    Some(if time.negative && !rendered.starts_with('-') {
        format!("-{rendered}")
    } else {
        rendered
    })
}

/// Text read as the TIME or DATETIME argument of `ADDTIME`, `SUBTIME` and
/// `TIMEDIFF`.
fn text_temporal_micros(text: &str) -> Option<TemporalMicros> {
    let time = temporal::text_time_of(text)?;
    if let Some([year, month, day]) = time.calendar {
        // A date and time counts from the day MySQL's day numbering gives
        // it, which a zero month or day and the zero date all have.
        let days = temporal::calc_daynr(year, month, day) - TO_DAYS_EPOCH_OFFSET;
        let seconds = i128::from(days) * 86_400
            + i128::from(time.hours * 3_600 + time.minutes * 60 + time.seconds);
        let fsp = text.trim().rsplit_once('.').map_or(0, |(_, fraction)| {
            u8::try_from(fraction.len().min(6)).unwrap_or(6)
        });
        return Some(TemporalMicros {
            micros: seconds * 1_000_000 + i128::from(time.fraction.parse::<u32>().ok()?),
            datetime: true,
            fsp,
        });
    }
    let fsp = u8::try_from(time.fraction.len().min(6)).unwrap_or(6);
    let rendered = format_mysql_time(
        time.negative,
        time.hours,
        time.minutes,
        time.seconds,
        &time.fraction,
        6,
    )?;
    parse_temporal_micros(&rendered).map(|parsed| TemporalMicros { fsp, ..parsed })
}

fn cast_mysql_time(text: &str, fsp: u8) -> Option<String> {
    let text = text.trim();
    let unsigned = text.trim_start_matches(['-', '+']);
    let whole = unsigned
        .split_once('.')
        .map_or(unsigned, |(whole, _)| whole);
    // A short run of digits is HHMMSS here, even if the same digits are
    // also a valid compact calendar date. Full compact datetimes retain
    // their clock portion.
    let compact_time = whole.len() < 12 && whole.bytes().all(|byte| byte.is_ascii_digit());
    if !compact_time && let Ok(datetime) = parse_mysql_datetime(text) {
        let fraction = format!("{:06}", datetime.and_utc().timestamp_subsec_micros());
        return format_mysql_time(
            false,
            u64::from(datetime.hour()),
            u64::from(datetime.minute()),
            u64::from(datetime.second()),
            &fraction,
            fsp,
        );
    }

    let (negative, unsigned) = text
        .strip_prefix('-')
        .map_or((false, text), |unsigned| (true, unsigned));
    let unsigned = unsigned.strip_prefix('+').unwrap_or(unsigned);
    let (clock, fraction) = unsigned
        .split_once('.')
        .map_or((unsigned, ""), |(clock, fraction)| (clock, fraction));
    if !fraction.bytes().all(|digit| digit.is_ascii_digit()) {
        return None;
    }

    let has_days = clock.contains(' ');
    let (days, clock) = clock.split_once(' ').map_or((0, clock), |(days, clock)| {
        (days.parse::<u64>().unwrap_or(u64::MAX), clock.trim_start())
    });
    let parts = clock.split(':').collect::<Vec<_>>();
    let (hours, minutes, seconds) = match parts.as_slice() {
        [hours, minutes, seconds] => (
            hours.parse::<u64>().ok()?,
            minutes.parse::<u64>().ok()?,
            seconds.parse::<u64>().ok()?,
        ),
        [hours, minutes] => (hours.parse::<u64>().ok()?, minutes.parse::<u64>().ok()?, 0),
        [compact] if !compact.is_empty() && compact.bytes().all(|digit| digit.is_ascii_digit()) => {
            let value = compact.parse::<u64>().ok()?;
            if has_days {
                (value, 0, 0)
            } else {
                (value / 10_000, value / 100 % 100, value % 100)
            }
        }
        _ => return None,
    };
    if minutes > 59 || seconds > 59 || days == u64::MAX || hours > u64::from(u32::MAX) {
        return None;
    }
    format_mysql_time(
        negative,
        days.checked_mul(24)?.checked_add(hours)?,
        minutes,
        seconds,
        fraction,
        fsp,
    )
}

fn json_year_number(value: &Value) -> Result<f64, ExecError> {
    let document = parse_json_argument(value)?;
    Ok(match document {
        serde_json::Value::Number(number) => number.as_f64().unwrap_or(0.0).round_ties_even(),
        serde_json::Value::Bool(value) => f64::from(value),
        serde_json::Value::String(text) => {
            let prefix: String = text
                .trim_start()
                .chars()
                .enumerate()
                .take_while(|(index, character)| {
                    character.is_ascii_digit() || (*index == 0 && matches!(character, '+' | '-'))
                })
                .map(|(_, character)| character)
                .collect();
            prefix.parse::<f64>().unwrap_or(0.0)
        }
        _ => 0.0,
    })
}

fn cast_mysql_year(
    value: &Value,
    source_type: Option<DataType>,
    statement_year: Option<&Value>,
) -> Result<Value, ExecError> {
    let (number, string_input) = match source_type {
        _ if matches!(value, Value::Enum { .. }) => (mysql_f64(value)?, false),
        Some(DataType::Date32 | DataType::DateTime64 { .. }) => {
            let text = scalar_string(value)?;
            let year = text
                .get(..4)
                .and_then(|year| year.parse::<u64>().ok())
                .filter(|year| *year == 0 || (1901..=2155).contains(year));
            return Ok(year.map_or(Value::Null, Value::UInt64));
        }
        Some(DataType::Time64 { .. }) => {
            return Ok(Value::UInt64(statement_year.map_or_else(
                || u64::try_from(Local::now().year()).unwrap_or(0),
                |year| mysql_u64(year).unwrap_or(0),
            )));
        }
        Some(DataType::Json) => (json_year_number(value)?, false),
        Some(DataType::Utf8 | DataType::Binary) => {
            let text = scalar_string(value)?;
            let trimmed = text.trim_start();
            let unsigned = trimmed
                .strip_prefix('+')
                .or_else(|| trimmed.strip_prefix('-'))
                .unwrap_or(trimmed);
            let numeric_prefix = unsigned.starts_with(|character: char| character.is_ascii_digit())
                || unsigned
                    .strip_prefix('.')
                    .is_some_and(|fraction| fraction.starts_with(|c: char| c.is_ascii_digit()));
            if !numeric_prefix {
                return Ok(Value::Null);
            }
            (parse_mysql_number(&text), true)
        }
        _ => (mysql_f64(value)?, false),
    };
    if !number.is_finite() {
        return Ok(Value::Null);
    }
    let rounded = number.round();
    if !(0.0..=2155.0).contains(&rounded) {
        return Ok(Value::Null);
    }
    let year = format!("{rounded:.0}")
        .parse::<u64>()
        .map_err(|_| ExecError::InvalidExpressionType)?;
    let year = match year {
        0 if string_input => 2000,
        0 => 0,
        1..=69 => year + 2000,
        70..=99 => year + 1900,
        1901..=2155 => year,
        _ => return Ok(Value::Null),
    };
    Ok(Value::UInt64(year))
}

/// A TIME or DATETIME argument of `ADDTIME`, `SUBTIME` and `TIMEDIFF`, in
/// microseconds: a datetime counts from the epoch, a time from midnight,
/// negative and multi-day (`D HH:MM:SS`) forms included. `fsp` is the number
/// of fraction digits the text carried, which sets the result's.
struct TemporalMicros {
    micros: i128,
    datetime: bool,
    fsp: u8,
}

/// A datetime with a zero month or day as `ADDTIME` and `SUBTIME` count
/// it: from the day `MySQL`'s day numbering gives it (`2024-00-15` is
/// December 15th of the year before), stored in a date or datetime column
/// or written with a clock. `None` for a zero date and for anything else.
fn partial_datetime_micros(
    value: &Value,
    argument_types: &[Option<DataType>],
) -> Option<TemporalMicros> {
    let text = scalar_string(value).ok()?;
    let text = text.trim();
    if !stored_temporal(argument_types, 0) && text.len() <= 10 {
        return None;
    }
    let [year, month, day, hour, minute, second, micros] = temporal::stored_calendar(text)?;
    // A zero date has no day to count from, and a day past its month's end
    // written as text is no date here.
    if (year == 0 && month == 0 && day == 0)
        || (!stored_temporal(argument_types, 0) && month != 0 && day != 0)
    {
        return None;
    }
    let days = temporal::calc_daynr(year, month, day) - TO_DAYS_EPOCH_OFFSET;
    let clock = i128::from(hour) * 3_600 + i128::from(minute) * 60 + i128::from(second);
    let fsp = match argument_types.first().copied().flatten() {
        Some(DataType::DateTime64 { fsp }) => fsp,
        _ => text.rsplit_once('.').map_or(0, |(_, fraction)| {
            u8::try_from(fraction.len().min(6)).unwrap_or(6)
        }),
    };
    Some(TemporalMicros {
        micros: (i128::from(days) * 86_400 + clock) * 1_000_000 + i128::from(micros),
        datetime: true,
        fsp,
    })
}

/// The largest TIME, 838:59:59, in microseconds.
const MAX_TIME_MICROS: i128 = (838 * 3600 + 59 * 60 + 59) * 1_000_000;

fn temporal_argument(
    value: &Value,
    data_type: Option<DataType>,
) -> Result<Option<TemporalMicros>, ExecError> {
    let text = if matches!(data_type, Some(DataType::Float32 | DataType::Float64)) {
        format!("{:.6}", mysql_f64(value)?)
    } else {
        scalar_string(value)?
    };
    let parsed = parse_temporal_micros(&text);
    if matches!(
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
                | DataType::Float32
                | DataType::Float64
                | DataType::Decimal { .. }
        )
    ) && !parsed.as_ref().is_some_and(|value| value.datetime)
        && text
            .trim_start_matches(['-', '+'])
            .split('.')
            .next()
            .and_then(|whole| whole.parse::<u128>().ok())
            .is_some_and(|whole| whole > 8_385_959)
    {
        return Ok(None);
    }
    if matches!(data_type, Some(DataType::Utf8 | DataType::Binary))
        && matches!(value, Value::Utf8(_))
    {
        return Ok(text_temporal_micros(&text));
    }
    if matches!(data_type, Some(DataType::Utf8 | DataType::Binary)) {
        let trimmed = text.trim();
        let whole = trimmed.split('.').next().unwrap_or(trimmed);
        let packed_datetime =
            matches!(whole.len(), 12 | 14) && whole.bytes().all(|byte| byte.is_ascii_digit());
        let date_only = parsed.as_ref().is_some_and(|value| value.datetime)
            && !trimmed.contains([' ', 'T'])
            && !packed_datetime;
        if date_only || (parsed.is_none() && !trimmed.contains(':')) {
            // An untyped date without a clock is read as a TIME numeric
            // prefix; a typed DATE retains its calendar interpretation.
            let sign = usize::from(trimmed.starts_with(['-', '+']));
            let digits = trimmed[sign..]
                .bytes()
                .take_while(u8::is_ascii_digit)
                .count();
            if digits > 0 {
                return Ok(parse_temporal_micros(&trimmed[..sign + digits]));
            }
        }
    }
    Ok(parsed)
}

fn parse_temporal_micros(text: &str) -> Option<TemporalMicros> {
    let text = text.trim();
    let fraction_digits = |text: &str| -> u8 {
        text.rsplit_once('.').map_or(0, |(_, fraction)| {
            u8::try_from(fraction.len().min(6)).unwrap_or(6)
        })
    };
    // Short digit sequences are HHMMSS; a full packed datetime has a calendar.
    let whole = text.split('.').next().unwrap_or(text);
    if !(whole.len() < 12 && whole.bytes().all(|byte| byte.is_ascii_digit()))
        && let Ok(datetime) = parse_mysql_datetime(text)
    {
        return Some(TemporalMicros {
            micros: i128::from(datetime.and_utc().timestamp_micros()),
            datetime: true,
            fsp: fraction_digits(text),
        });
    }
    let (negative, unsigned) = text
        .strip_prefix('-')
        .map_or((false, text), |unsigned| (true, unsigned));
    let unsigned = unsigned.strip_prefix('+').unwrap_or(unsigned);
    let (clock, fraction) = unsigned
        .split_once('.')
        .map_or((unsigned, ""), |(clock, fraction)| (clock, fraction));
    if fraction.len() > 6 || !fraction.bytes().all(|digit| digit.is_ascii_digit()) {
        return None;
    }
    let (days, clock) = match clock.split_once(' ') {
        Some((days, clock)) => (days.parse::<u64>().ok()?, clock),
        None => (0, clock),
    };
    let parts = clock.split(':').collect::<Vec<_>>();
    let (hours, minutes, seconds) = match parts.as_slice() {
        [hours, minutes, seconds] => (
            hours.parse::<u64>().ok()?,
            minutes.parse::<u64>().ok()?,
            seconds.parse::<u64>().ok()?,
        ),
        [hours, minutes] => (hours.parse::<u64>().ok()?, minutes.parse::<u64>().ok()?, 0),
        [compact] if !compact.is_empty() && compact.bytes().all(|digit| digit.is_ascii_digit()) => {
            let value = compact.parse::<u64>().ok()?;
            (value / 10_000, value / 100 % 100, value % 100)
        }
        _ => return None,
    };
    if minutes > 59 || seconds > 59 {
        return None;
    }
    let micro_fraction = format!("{fraction:0<6}").parse::<u64>().ok()?;
    let seconds_total = days
        .checked_mul(86_400)?
        .checked_add(hours.checked_mul(3_600)?)?
        .checked_add(minutes * 60 + seconds)?;
    let total = i128::from(seconds_total) * 1_000_000 + i128::from(micro_fraction);
    // Text read as a TIME is clamped to the type's range, as MySQL clamps it.
    let total = total.min(MAX_TIME_MICROS);
    Some(TemporalMicros {
        micros: if negative { -total } else { total },
        datetime: false,
        fsp: u8::try_from(fraction.len()).unwrap_or(6),
    })
}

/// Renders a signed duration as `MySQL` TIME text, clamped to +/-838:59:59
/// like the type, with exactly `fsp` fraction digits.
fn render_time_micros(micros: i128, fsp: u8) -> String {
    const MAX_SECONDS: u128 = 838 * 3600 + 59 * 60 + 59;
    let negative = micros < 0;
    let magnitude = micros.unsigned_abs();
    // Out of range clamps to the TIME maximum itself, 838:59:59 with no
    // fraction (measured on 8.4: SUBTIME('-838:59:59', '00:00:00.000001')).
    let (seconds, fraction) = if magnitude > MAX_SECONDS * 1_000_000 {
        (MAX_SECONDS, 0)
    } else {
        (magnitude / 1_000_000, magnitude % 1_000_000)
    };
    let base = format!(
        "{}{:02}:{:02}:{:02}",
        if negative { "-" } else { "" },
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    );
    if fsp == 0 {
        base
    } else {
        format!(
            "{base}.{}",
            &format!("{fraction:06}")[..usize::from(fsp.min(6))]
        )
    }
}

fn render_datetime_micros(micros: i128, fsp: u8) -> Option<String> {
    let datetime =
        chrono::DateTime::from_timestamp_micros(i64::try_from(micros).ok()?)?.naive_utc();
    Some(format_with_fraction(datetime, fsp, "%Y-%m-%d %H:%M:%S"))
}

fn format_mysql_time(
    negative: bool,
    hours: u64,
    minutes: u64,
    seconds: u64,
    fraction: &str,
    fsp: u8,
) -> Option<String> {
    const MAX_TIME_SECONDS: u64 = 838 * 3600 + 59 * 60 + 59;

    let fsp = fsp.min(6);
    let scale = 10_u64.checked_pow(u32::from(fsp))?;
    let kept = fraction
        .bytes()
        .take(usize::from(fsp))
        .try_fold(0_u64, |value, digit| {
            digit
                .is_ascii_digit()
                .then_some(value * 10 + u64::from(digit - b'0'))
        })?;
    let present = u32::try_from(fraction.len().min(usize::from(fsp))).ok()?;
    let mut fraction_units = kept.checked_mul(10_u64.pow(u32::from(fsp) - present))?;
    if fraction
        .as_bytes()
        .get(usize::from(fsp))
        .is_some_and(|digit| *digit >= b'5')
    {
        fraction_units += 1;
    }

    let mut total_seconds = hours
        .checked_mul(3600)?
        .checked_add(minutes.checked_mul(60)?)?
        .checked_add(seconds)?;
    if fraction_units == scale {
        total_seconds = total_seconds.checked_add(1)?;
        fraction_units = 0;
    }
    if total_seconds > MAX_TIME_SECONDS
        || (total_seconds == MAX_TIME_SECONDS && fraction_units != 0)
    {
        total_seconds = MAX_TIME_SECONDS;
        fraction_units = 0;
    }

    let sign = if negative && (total_seconds != 0 || fraction_units != 0) {
        "-"
    } else {
        ""
    };
    let suffix = if fsp == 0 {
        String::new()
    } else {
        format!(".{fraction_units:0width$}", width = usize::from(fsp))
    };
    Some(format!(
        "{sign}{:02}:{:02}:{:02}{suffix}",
        total_seconds / 3600,
        total_seconds / 60 % 60,
        total_seconds % 60
    ))
}

/// The declared decimal scale of a function's first argument, capping how
/// many fraction digits ROUND/TRUNCATE may render; an untyped argument
/// falls back to its materialized string's own scale.
fn declared_render_cap(argument_types: &[Option<DataType>], input_scale: i64) -> i64 {
    match argument_types.first() {
        Some(Some(DataType::Decimal { scale, .. })) => i64::from(*scale).min(input_scale),
        _ => input_scale,
    }
}

/// Decimal-typed division is exact: scaled i128 units with `MySQL`'s
/// half-away-from-zero rounding at the widened result scale. Operands that
/// cannot carry exact units (floats) fall through to the f64 path formatted
/// at the declared scale, so the result type stays canonical.
fn divide_decimal(left: &Value, right: &Value, target: u8) -> Result<Value, ExecError> {
    if let (Some((left_units, left_scale)), Some((right_units, right_scale))) =
        (decimal_units_of(left), decimal_units_of(right))
    {
        if right_units == 0 {
            return Ok(divided_by_zero());
        }
        // value = (lu/10^ls) / (ru/10^rs); at the target scale the numerator
        // carries 10^(target + rs - ls), which the binder's scale rule keeps
        // non-negative.
        let exponent = u32::from(target)
            .checked_add(u32::from(right_scale))
            .and_then(|sum| sum.checked_sub(u32::from(left_scale)));
        let exact = exponent
            .and_then(|exponent| 10_i128.checked_pow(exponent))
            .and_then(|factor| left_units.checked_mul(factor))
            .and_then(|numerator| pintail_types::div_decimal_round_half_up(numerator, right_units));
        if let Some(units) = exact {
            return Ok(Value::Utf8(pintail_types::format_decimal_scaled(
                units, target,
            )));
        }
    }
    divide_decimal_wide(left, right, target)
}

/// Exact remainder over fixed-point operands. Both operands are aligned to
/// the result scale before `%`; an overflowing alignment fails explicitly.
fn decimal_modulo(left: &Value, right: &Value, target: u8) -> Result<Value, ExecError> {
    let (Some((left_units, left_scale)), Some((right_units, right_scale))) =
        (decimal_units_of(left), decimal_units_of(right))
    else {
        return decimal_modulo_wide(left, right, target);
    };
    if right_units == 0 {
        return Ok(divided_by_zero());
    }
    let rescale = |units: i128, scale: u8| {
        (scale <= target)
            .then(|| {
                10_i128
                    .checked_pow(u32::from(target - scale))
                    .and_then(|factor| units.checked_mul(factor))
            })
            .flatten()
    };
    match (
        rescale(left_units, left_scale),
        rescale(right_units, right_scale),
    ) {
        (Some(left_units), Some(right_units)) => match left_units.checked_rem(right_units) {
            Some(units) => Ok(Value::Utf8(pintail_types::format_decimal_scaled(
                units, target,
            ))),
            None => decimal_modulo_wide(left, right, target),
        },
        _ => decimal_modulo_wide(left, right, target),
    }
}

/// Exact decimal addition, subtraction, and multiplication on scaled i128
/// units; falls back to the f64 carrier formatted at the target scale when
/// a value cannot carry exact units or the units overflow.
fn decimal_add_sub_mul(
    op: BinaryOp,
    left: &Value,
    right: &Value,
    target: u8,
) -> Result<Value, ExecError> {
    if let (Some((left_units, left_scale)), Some((right_units, right_scale))) =
        (decimal_units_of(left), decimal_units_of(right))
    {
        let exact = if op == BinaryOp::Multiply {
            // Product scale is the sum of operand scales; the binder set
            // target accordingly (capped), so rescale when it saturated.
            let natural = left_scale.saturating_add(right_scale);
            left_units.checked_mul(right_units).and_then(|product| {
                if natural <= target {
                    10_i128
                        .checked_pow(u32::from(target - natural))
                        .and_then(|factor| product.checked_mul(factor))
                } else {
                    // Cap hit: round down to the target scale.
                    10_i128
                        .checked_pow(u32::from(natural - target))
                        .and_then(|factor| {
                            pintail_types::div_decimal_round_half_up(product, factor)
                        })
                }
            })
        } else {
            let rescale = |units: i128, scale: u8| {
                (scale <= target)
                    .then(|| {
                        10_i128
                            .checked_pow(u32::from(target - scale))
                            .and_then(|factor| units.checked_mul(factor))
                    })
                    .flatten()
            };
            match (
                rescale(left_units, left_scale),
                rescale(right_units, right_scale),
            ) {
                (Some(left), Some(right)) => {
                    if op == BinaryOp::Add {
                        left.checked_add(right)
                    } else {
                        left.checked_sub(right)
                    }
                }
                _ => None,
            }
        };
        if let Some(units) = exact {
            return Ok(Value::Utf8(pintail_types::format_decimal_scaled(
                units, target,
            )));
        }
    }
    decimal_add_sub_mul_wide(op, left, right, target)
}

/// Coerces a value to canonical decimal text at `scale`, rounding half away
/// from zero like `MySQL`. Floats format at the target scale first (their
/// tie-rounding is the platform's, an accepted v1 edge).
/// `CAST(value AS DECIMAL(precision, scale))`: rounded half away from zero to
/// the scale, and clamped to the largest magnitude the precision holds, as
/// `MySQL` clamps an out-of-range value in a SELECT.
/// A decimal result computed as `units` at `render_scale`, as its declared
/// type presents it. The cast is what keeps a result whose scale differs from
/// its declaration (a runtime digit count) exact, but when the scale already
/// matches and the value fits the precision it can only reproduce the same
/// text - and parsing that text back, once per row, is what a grouped
/// `ROUND(SUM(x), 2)` over many groups spent its time on.
fn rendered_decimal(
    units: i128,
    render_scale: u8,
    data_type: Option<DataType>,
) -> Result<Value, ExecError> {
    if let Some(DataType::Decimal { precision, scale }) = data_type
        && scale == render_scale
        && 10_i128
            .checked_pow(u32::from(precision))
            .is_some_and(|limit| units.unsigned_abs() < limit.unsigned_abs())
    {
        return Ok(Value::Utf8(pintail_types::format_decimal_scaled(
            units, scale,
        )));
    }
    cast_scalar(
        &Value::Utf8(pintail_types::format_decimal_scaled(units, render_scale)),
        data_type,
    )
}

/// The scale of decimal text whose units at that scale overflow `i128`, and
/// so need the wide path; `None` when the narrow path holds it.
fn wide_decimal_scale(text: &str, input_scale: i64) -> Result<Option<u8>, ExecError> {
    let scale = u8::try_from(input_scale).map_err(|_| ExecError::NumericOverflow)?;
    Ok(pintail_types::parse_decimal_scaled(text, scale)
        .is_none()
        .then_some(scale))
}

/// `ROUND` (half away from zero) or `TRUNCATE` (toward zero) of decimal text
/// past `i128` units, exact to `MySQL`'s 65 digits.
///
/// Non-negative `digits` keep `render_scale` fraction digits; negative ones
/// zero that many whole-number digits and render at scale zero, as the
/// narrow path does.
fn round_decimal_wide(
    text: &str,
    input_scale: u8,
    digits: i64,
    render_scale: u8,
    round: bool,
    data_type: Option<DataType>,
) -> Result<Value, ExecError> {
    let units =
        pintail_types::parse_decimal_wide(text, input_scale).ok_or(ExecError::NumericOverflow)?;
    let zeroed = if digits < 0 {
        u32::try_from(digits.unsigned_abs()).unwrap_or(u32::MAX)
    } else {
        0
    };
    let drop = u32::from(input_scale.saturating_sub(render_scale)).saturating_add(zeroed);
    // A quantum past any representable magnitude leaves nothing.
    let kept = match WideInt::pow10(drop) {
        Some(factor) if round => units.div_round_half_up(factor),
        Some(factor) => units.div_truncate(factor),
        None => Some(WideInt::from_i128(0)),
    }
    .ok_or(ExecError::NumericOverflow)?;
    let result = if zeroed == 0 || kept.is_zero() {
        kept
    } else {
        kept.checked_mul(WideInt::pow10(zeroed).ok_or(ExecError::NumericOverflow)?)
            .ok_or(ExecError::NumericOverflow)?
    };
    let result = if result.is_zero() {
        WideInt::from_i128(0)
    } else {
        result
    };
    cast_scalar(
        &Value::Utf8(pintail_types::format_decimal_wide(&result, render_scale)),
        data_type,
    )
}

fn cast_decimal(value: &Value, precision: u8, scale: u8) -> Result<Value, ExecError> {
    let text = |text: &str| {
        pintail_types::parse_decimal_rounded(text, scale)
            .map(WideInt::from_i128)
            .or_else(|| pintail_types::parse_decimal_wide_rounded(text, scale))
    };
    let units = match value {
        // Text reads its numeric prefix, as MySQL's does, with a warning
        // for what it drops: CAST('3.5z' AS DECIMAL(5,2)) is 3.50.
        Value::Utf8(value) | Value::Enum { label: value, .. } => text(value).or_else(|| {
            note_numeric_truncation("DECIMAL", value);
            let Some(prefix) = numeric_prefix(value) else {
                return Some(WideInt::from_i128(0));
            };
            match exponent_spelling(prefix) {
                Some(ExponentRead::Plain(plain)) => text(&plain),
                // Whatever the sign, the top of the type.
                Some(ExponentRead::Top) => WideInt::pow10(u32::from(precision))
                    .and_then(|limit| limit.checked_sub(WideInt::from_i128(1))),
                None => text(prefix),
            }
        }),
        Value::DecimalAverage(average) => text(&average.label),
        Value::Boolean(flag) => wide_rescale(WideInt::from_i128(i128::from(*flag)), 0, scale),
        Value::Int64(signed) => wide_rescale(WideInt::from_i128(i128::from(*signed)), 0, scale),
        Value::UInt64(unsigned) => {
            wide_rescale(WideInt::from_i128(i128::from(*unsigned)), 0, scale)
        }
        Value::Float64(_) => {
            let float = mysql_f64(value)?;
            if !float.is_finite() {
                return Err(ExecError::NumericOverflow);
            }
            text(&format!(
                "{float:.precision$}",
                precision = usize::from(scale).saturating_add(1)
            ))
        }
        Value::Binary(bytes) => std::str::from_utf8(bytes).ok().and_then(text),
        Value::Null => return Ok(Value::Null),
    }
    .ok_or(ExecError::NumericOverflow)?;
    let ceiling = WideInt::pow10(u32::from(precision))
        .and_then(|limit| limit.checked_sub(WideInt::from_i128(1)))
        .ok_or(ExecError::NumericOverflow)?;
    let units = if units > ceiling {
        ceiling
    } else if units < ceiling.negated() {
        ceiling.negated()
    } else {
        units
    };
    Ok(Value::Utf8(match units.to_i128() {
        Some(units) => pintail_types::format_decimal_scaled(units, scale),
        None => pintail_types::format_decimal_wide(&units, scale),
    }))
}

/// What text written with an exponent reads as when it becomes a DECIMAL.
enum ExponentRead {
    /// The same number written without the exponent.
    Plain(String),
    /// An exponent too large to apply: `MySQL` answers the largest value of
    /// the target type, positive whatever the number's sign.
    Top,
}

/// Reads `[sign]digits[.digits]e[sign]digits`, `None` when `text` has no
/// exponent. `MySQL` moves the decimal point by the exponent; an exponent
/// no 64-bit integer holds reads the whole number as zero, one past half the
/// 32-bit range upward as an overflow, and one past it downward as zero.
fn exponent_spelling(text: &str) -> Option<ExponentRead> {
    let (mantissa, exponent) = text.split_once(['e', 'E'])?;
    let zero = || Some(ExponentRead::Plain("0".to_owned()));
    let Ok(exponent) = exponent.parse::<i64>() else {
        return zero();
    };
    if exponent > i64::from(i32::MAX / 2) {
        return Some(ExponentRead::Top);
    }
    let (sign, digits) = match mantissa.as_bytes().first() {
        Some(b'-') => ("-", &mantissa[1..]),
        Some(b'+') => ("", &mantissa[1..]),
        _ => ("", mantissa),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let whole = whole.trim_start_matches('0');
    let all = format!("{whole}{fraction}");
    if all.bytes().all(|digit| digit == b'0') {
        return zero();
    }
    // Where the point stands among the digits once it has moved. Far
    // enough either way the digits no longer matter: the value is past
    // every DECIMAL or below every scale.
    let point = i64::try_from(whole.len()).ok()?.checked_add(exponent)?;
    let leading_zeros = all.bytes().take_while(|digit| *digit == b'0').count();
    let first_digit = point - i64::try_from(leading_zeros).ok()?;
    let reach = i64::try_from(MAX_DECIMAL_DIGITS).ok()? + 2;
    if first_digit > reach {
        return Some(ExponentRead::Plain(format!(
            "{sign}1{}",
            "0".repeat(usize::try_from(reach).ok()?)
        )));
    }
    if first_digit < -reach {
        return zero();
    }
    let plain = if point <= 0 {
        format!("0.{}{all}", "0".repeat(usize::try_from(-point).ok()?))
    } else {
        let point = usize::try_from(point).ok()?;
        if point >= all.len() {
            format!("{all}{}", "0".repeat(point - all.len()))
        } else {
            format!("{}.{}", &all[..point], &all[point..])
        }
    };
    Some(ExponentRead::Plain(format!("{sign}{plain}")))
}

/// The widest DECIMAL `MySQL` computes.
const MAX_DECIMAL_DIGITS: usize = 65;

/// An exact decimal value as units of `10^-scale`, past what `i128` holds.
fn decimal_wide_of(value: &Value) -> Option<(WideInt, u8)> {
    if let Some(text) = value.text() {
        let fraction = text
            .split_once('.')
            .map_or(0, |(_, fraction)| fraction.len());
        let scale = u8::try_from(fraction).ok()?;
        if scale > 30 {
            return None;
        }
        return pintail_types::parse_decimal_wide(text, scale).map(|units| (units, scale));
    }
    decimal_units_of(value).map(|(units, scale)| (WideInt::from_i128(units), scale))
}

/// Units at scale `from` carried to the larger scale `to`.
fn wide_rescale(units: WideInt, from: u8, to: u8) -> Option<WideInt> {
    units.checked_mul(WideInt::pow10(u32::from(to.checked_sub(from)?))?)
}

/// Wide units as a DECIMAL result; one past 65 digits overflows, as it does
/// in `MySQL`.
fn wide_decimal_result(units: Option<WideInt>, scale: u8) -> Result<Value, ExecError> {
    let units = units.ok_or(ExecError::NumericOverflow)?;
    if units.digits() > MAX_DECIMAL_DIGITS {
        return Err(ExecError::NumericOverflow);
    }
    Ok(Value::Utf8(pintail_types::format_decimal_wide(
        &units, scale,
    )))
}

/// `+`, `-` and `*` over exact decimals whose units overflow `i128`.
fn decimal_add_sub_mul_wide(
    op: BinaryOp,
    left: &Value,
    right: &Value,
    target: u8,
) -> Result<Value, ExecError> {
    let (Some((left_units, left_scale)), Some((right_units, right_scale))) =
        (decimal_wide_of(left), decimal_wide_of(right))
    else {
        return Err(ExecError::NumericOverflow);
    };
    let units = if op == BinaryOp::Multiply {
        let natural = left_scale.saturating_add(right_scale);
        left_units.checked_mul(right_units).and_then(|product| {
            if natural <= target {
                wide_rescale(product, natural, target)
            } else {
                product.div_round_half_up(WideInt::pow10(u32::from(natural - target))?)
            }
        })
    } else {
        wide_rescale(left_units, left_scale, target)
            .zip(wide_rescale(right_units, right_scale, target))
            .and_then(|(left, right)| {
                if op == BinaryOp::Add {
                    left.checked_add(right)
                } else {
                    left.checked_sub(right)
                }
            })
    };
    wide_decimal_result(units, target)
}

/// Exact decimal division whose scaled dividend overflows `i128`.
fn divide_decimal_wide(left: &Value, right: &Value, target: u8) -> Result<Value, ExecError> {
    let (Some((left_units, left_scale)), Some((right_units, right_scale))) =
        (decimal_wide_of(left), decimal_wide_of(right))
    else {
        return Err(ExecError::NumericOverflow);
    };
    if right_units.is_zero() {
        return Ok(divided_by_zero());
    }
    let units = u32::from(target)
        .checked_add(u32::from(right_scale))
        .and_then(|sum| sum.checked_sub(u32::from(left_scale)))
        .and_then(WideInt::pow10)
        .and_then(|factor| left_units.checked_mul(factor))
        .and_then(|numerator| numerator.div_round_half_up(right_units));
    wide_decimal_result(units, target)
}

/// Exact decimal `MOD` whose rescaled operands overflow `i128`.
fn decimal_modulo_wide(left: &Value, right: &Value, target: u8) -> Result<Value, ExecError> {
    let (Some((left_units, left_scale)), Some((right_units, right_scale))) =
        (decimal_wide_of(left), decimal_wide_of(right))
    else {
        return Err(ExecError::NumericOverflow);
    };
    if right_units.is_zero() {
        return Ok(divided_by_zero());
    }
    let units = wide_rescale(left_units, left_scale, target)
        .zip(wide_rescale(right_units, right_scale, target))
        .and_then(|(left, right)| left.checked_rem(right));
    wide_decimal_result(units, target)
}

/// Compares exact decimal operands without crossing the f64 carrier. The
/// textual fallback avoids overflowing a common scaled-i128 representation.
fn compare_decimal_values(left: &Value, right: &Value) -> Result<Ordering, ExecError> {
    if let (Some((left_units, left_scale)), Some((right_units, right_scale))) =
        (decimal_units_of(left), decimal_units_of(right))
    {
        let common = left_scale.max(right_scale);
        let rescale = |units: i128, scale: u8| {
            10_i128
                .checked_pow(u32::from(common - scale))
                .and_then(|factor| units.checked_mul(factor))
        };
        if let (Some(left), Some(right)) = (
            rescale(left_units, left_scale),
            rescale(right_units, right_scale),
        ) {
            return Ok(left.cmp(&right));
        }
    }
    let text = |value: &Value| -> Result<String, ExecError> {
        match value {
            Value::Boolean(flag) => Ok(i8::from(*flag).to_string()),
            Value::Int64(value) => Ok(value.to_string()),
            Value::UInt64(value) => Ok(value.to_string()),
            Value::Utf8(value) => Ok(value.clone()),
            Value::DecimalAverage(average) => {
                let value = &average.label;
                Ok(value.clone())
            }
            _ => Err(ExecError::InvalidExpressionType),
        }
    };
    crate::execution::compare_decimal_text(&text(left)?, &text(right)?)
}

/// Splits a value into scaled integer units and the scale it naturally
/// carries: canonical decimal text keeps its written fraction width,
/// integers are scale zero. `None` for floats and non-numeric text.
fn decimal_units_of(value: &Value) -> Option<(i128, u8)> {
    if let Some(text) = value.text() {
        let fraction = text
            .split_once('.')
            .map_or(0, |(_, fraction)| fraction.len());
        let scale = u8::try_from(fraction).ok()?;
        if scale > 30 {
            return None;
        }
        return pintail_types::parse_decimal_scaled(text, scale).map(|units| (units, scale));
    }
    match value {
        Value::Boolean(flag) => Some((i128::from(*flag), 0)),
        Value::Int64(signed) => Some((i128::from(*signed), 0)),
        Value::UInt64(unsigned) => Some((i128::from(*unsigned), 0)),
        _ => None,
    }
}

/// The longest string a function may build: the session's
/// `max_allowed_packet`.
fn packet_limit() -> usize {
    crate::execution::session_max_allowed_packet()
}

/// What a string function answers when its result would be longer than
/// `max_allowed_packet`: NULL, with warning 1301 naming it.
fn packet_overflow(function: &str) -> Value {
    let limit = packet_limit();
    crate::execution::record_statement_warning(crate::ConversionWarning {
        code: 1301,
        sql_state: b"HY000",
        message: format!(
            "Result of {function}() was larger than max_allowed_packet ({limit}) - truncated"
        ),
    });
    Value::Null
}

/// A text result of `bytes` bytes, or NULL with the packet warning when it
/// is longer than the packet allows.
fn within_packet(function: &str, bytes: usize, build: impl FnOnce() -> Value) -> Value {
    if bytes > packet_limit() {
        packet_overflow(function)
    } else {
        build()
    }
}

/// A JSON function's document as text, or NULL with the packet warning
/// when the text is longer than the packet allows. The document is no
/// larger than its arguments put together, so it is measured once built.
fn json_text_result(function: &str, text: String) -> Value {
    if text.len() > packet_limit() {
        packet_overflow(function)
    } else {
        Value::Utf8(text)
    }
}

/// A count argument as `REPEAT`, `SPACE` and the pads read it: an unsigned
/// value past the signed range is a very large count, not an error.
fn count_argument(value: &Value, argument_type: Option<DataType>) -> Result<i64, ExecError> {
    lenient_i64(value, argument_type, PastSigned::Stop)
}

/// Whether `value` is text whose leading integer is past the signed range:
/// the one reading on which stored and computed text differ.
fn integer_text_past_signed(value: &Value) -> bool {
    let text = match value {
        Value::Utf8(text) => text.as_str(),
        Value::Binary(bytes) => numeric_bytes_text(bytes),
        _ => return false,
    };
    let trimmed = text.trim_start();
    let (negative, digits) = match trimmed.as_bytes().first() {
        Some(b'-') => (true, &trimmed[1..]),
        Some(b'+') => (false, &trimmed[1..]),
        _ => (false, trimmed),
    };
    let magnitude = digits
        .bytes()
        .take_while(u8::is_ascii_digit)
        .fold(0_u128, |total, digit| {
            total
                .saturating_mul(10)
                .saturating_add(u128::from(digit - b'0'))
        });
    magnitude > u128::from(i64::MAX.unsigned_abs()) + u128::from(negative)
}

/// What [`lenient_i64`] answers for an unsigned integer, or the digits of a
/// text, past the signed range.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PastSigned {
    /// The top of the signed range.
    Stop,
    /// The signed integer of the same 64 bits, digits past the unsigned
    /// range first stopping at its top. This is how text an expression
    /// computed reads, and how an interval reads an unsigned amount.
    Wrap,
    /// As `Wrap` for an unsigned integer, and no answer for text: a stored
    /// text column stops where computed text wraps, and only the caller
    /// that still holds the argument's expression knows which this is.
    Ask,
}

/// The integer `MySQL` reads from an argument of a function that takes
/// whatever 64 bits the argument holds rather than refusing one out of
/// range: a count, a calendar field, an interval amount.
///
/// A number past either end stops at that end. Text gives the integer it
/// starts with, read no further than its digits, so `'1e30'` is 1. `past`
/// says what an unsigned integer or a text's digits past the signed range
/// read as: an interval of `'99999999999999999999'` days, written as a
/// literal, moves a date back by one.
fn lenient_i64(
    value: &Value,
    argument_type: Option<DataType>,
    past: PastSigned,
) -> Result<i64, ExecError> {
    let unsigned = |number: u64| {
        if past == PastSigned::Stop {
            i64::try_from(number).unwrap_or(i64::MAX)
        } else {
            number.cast_signed()
        }
    };
    let text = match value {
        Value::Null => return Err(ExecError::InvalidExpressionType),
        Value::Boolean(flag) => return Ok(i64::from(*flag)),
        Value::Int64(number) => return Ok(*number),
        Value::UInt64(number) => return Ok(unsigned(*number)),
        Value::Enum { index, .. } => return Ok(unsigned(*index)),
        Value::Float64(number) => {
            let rounded = number.get().round_ties_even();
            // A FLOAT column past the range reads as the lowest integer
            // whatever its sign, where a DOUBLE stops at the end it passed.
            if matches!(argument_type, Some(DataType::Float32))
                && !(-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&rounded)
            {
                return Ok(i64::MIN);
            }
            // The cast saturates, and reads a NaN as zero.
            #[allow(clippy::cast_possible_truncation)]
            return Ok(rounded as i64);
        }
        Value::DecimalAverage(average) => std::borrow::Cow::Owned(average.canonical()),
        Value::Utf8(text) => std::borrow::Cow::Borrowed(text.as_str()),
        Value::Binary(bytes) => std::borrow::Cow::Borrowed(numeric_bytes_text(bytes)),
    };
    let exact = matches!(value, Value::DecimalAverage(_))
        || matches!(argument_type, Some(DataType::Decimal { .. }));
    let trimmed = text.trim_start();
    let (negative, digits) = match trimmed.as_bytes().first() {
        Some(b'-') => (true, &trimmed[1..]),
        Some(b'+') => (false, &trimmed[1..]),
        _ => (false, trimmed),
    };
    let whole = digits.bytes().take_while(u8::is_ascii_digit).count();
    let mut magnitude = digits[..whole].bytes().fold(0_u128, |total, digit| {
        total
            .saturating_mul(10)
            .saturating_add(u128::from(digit - b'0'))
    });
    if exact {
        // An exact number rounds half away from zero and stays signed.
        if digits[whole..]
            .strip_prefix('.')
            .is_some_and(|fraction| matches!(fraction.bytes().next(), Some(b'5'..=b'9')))
        {
            magnitude = magnitude.saturating_add(1);
        }
        let magnitude = i128::try_from(magnitude).unwrap_or(i128::MAX);
        let signed = if negative { -magnitude } else { magnitude };
        return Ok(i64::try_from(signed).unwrap_or(if negative { i64::MIN } else { i64::MAX }));
    }
    note_numeric_truncation("INTEGER", &text);
    let signed = i128::try_from(magnitude)
        .ok()
        .and_then(|magnitude| i64::try_from(if negative { -magnitude } else { magnitude }).ok());
    Ok(match signed {
        Some(signed) => signed,
        None if past == PastSigned::Ask => return Err(ExecError::NumericOverflow),
        None if negative => i64::MIN,
        None => unsigned(u64::try_from(magnitude).unwrap_or(u64::MAX)),
    })
}

/// `REPEAT(text, count)`: its size is known before anything is built, so a
/// result past the packet is refused without allocating it.
fn mysql_repeat(function: &str, text: &str, count: i64) -> Value {
    if count <= 0 || text.is_empty() {
        return Value::Utf8(String::new());
    }
    let count = usize::try_from(count).unwrap_or(usize::MAX);
    within_packet(function, text.len().saturating_mul(count), || {
        Value::Utf8(text.repeat(count))
    })
}

/// The most bytes one character of a pad's result can take: `MySQL` sizes
/// the result as the target length times this before padding, so a target
/// that could not fit is refused even where the actual text would.
fn pad_character_width(subject: &Value, collation: Collation) -> usize {
    if matches!(subject, Value::Binary(_)) || single_byte_collation(collation) {
        1
    } else {
        4
    }
}

/// [`pad_character_width`] as far as the plan knows it, for sizing a result
/// before it is built: four bytes only for a subject typed as text in a
/// multi-byte collation, one otherwise, which can only make a bound larger.
fn pad_width_of(argument_types: &[Option<DataType>], collation: Collation) -> usize {
    if argument_types.first().copied().flatten() == Some(DataType::Utf8)
        && !single_byte_collation(collation)
    {
        4
    } else {
        1
    }
}

const fn single_byte_collation(collation: Collation) -> bool {
    matches!(
        collation,
        Collation::Latin1SwedishCi
            | Collation::Latin1Bin
            | Collation::Latin2GeneralCi
            | Collation::Latin2Bin
            | Collation::Tis620ThaiCi
            | Collation::Tis620Bin
            | Collation::Koi8RGeneralCi
            | Collation::Koi8RBin
    )
}

fn mysql_pad(text: &str, target: i64, pad: &str, left: bool, character_width: usize) -> Value {
    if target < 0 {
        return Value::Null;
    }
    let target = usize::try_from(target).unwrap_or(usize::MAX);
    let length = text.chars().count();
    if target <= length {
        return Value::Utf8(text.chars().take(target).collect());
    }
    if target.saturating_mul(character_width) > packet_limit() {
        return packet_overflow(if left { "lpad" } else { "rpad" });
    }
    if pad.is_empty() {
        // Padding is required and there is nothing to pad with: MySQL 8.4
        // answers an empty string (measured), not NULL.
        return Value::Utf8(String::new());
    }
    let filler = pad
        .chars()
        .cycle()
        .take(target - length)
        .collect::<String>();
    Value::Utf8(if left {
        format!("{filler}{text}")
    } else {
        format!("{text}{filler}")
    })
}

fn hex_upper(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(char::from(DIGITS[usize::from(byte >> 4)]));
        output.push(char::from(DIGITS[usize::from(byte & 0x0F)]));
    }
    output
}

/// `MySQL` `UNHEX`: decode hex pairs, `NULL` on any non-hex character.
///
/// This decodes bytes rather than string slices. Slicing the padded `String`
/// at fixed two-byte offsets panicked whenever the argument held a multibyte
/// character whose encoding straddled an offset — `UNHEX('éa')` pads to
/// `"0éa"` and then cuts `é` in half, which is a panic reachable from any
/// client query rather than the documented `NULL`.
fn unhex(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    let mut output = Vec::with_capacity(bytes.len().div_ceil(2));
    // An odd-length argument is left-padded with a zero nibble, so seeding
    // the high nibble with zero makes the first digit complete a byte.
    let mut high = (!bytes.len().is_multiple_of(2)).then_some(0_u8);
    for byte in bytes {
        let nibble = match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            b'A'..=b'F' => byte - b'A' + 10,
            _ => return None,
        };
        match high {
            None => high = Some(nibble),
            Some(leading) => {
                output.push((leading << 4) | nibble);
                high = None;
            }
        }
    }
    Some(output)
}

/// `en_US` thousands grouping with fixed fraction digits, `MySQL` `FORMAT`.
/// Renders `units` scaled by `10^scale` with thousands separators, the way
/// `FORMAT()` prints: sign, grouped integer digits, then exactly `scale`
/// fraction digits.
/// The bytes of a string argument: a binary value's own, text's encoding.
fn scalar_bytes(value: &Value) -> Result<Vec<u8>, ExecError> {
    match value {
        Value::Binary(bytes) => Ok(bytes.clone()),
        value => Ok(scalar_string(value)?.into_bytes()),
    }
}

/// The sixteen bytes a UUID's text spells, in any of the three forms
/// `MySQL` reads: `aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee`, the same in
/// braces, or its thirty-two hex digits with no dashes. Anything else is
/// not a UUID.
fn uuid_bytes(text: &[u8]) -> Option<[u8; 16]> {
    let text = match text {
        [b'{', inner @ .., b'}'] if inner.len() == 36 => inner,
        _ => text,
    };
    let dashed = match text.len() {
        36 => true,
        32 => false,
        _ => return None,
    };
    let mut bytes = [0_u8; 16];
    let mut digits = 0;
    for (index, byte) in text.iter().enumerate() {
        if dashed && matches!(index, 8 | 13 | 18 | 23) {
            if *byte != b'-' {
                return None;
            }
            continue;
        }
        let digit = u8::try_from(char::from(*byte).to_digit(16)?).ok()?;
        bytes[digits / 2] = (bytes[digits / 2] << 4) | digit;
        digits += 1;
    }
    Some(bytes)
}

/// The digits `FORMAT` reads from a double: fifteen decimals, or the
/// shortest digits that name the double once it is too large to have any.
fn double_digits(number: f64) -> String {
    if number.abs() >= 1e15 && number.is_finite() {
        format!("{number}")
    } else {
        format!("{number:.15}")
    }
}

/// [`format_grouped`] for a number written as `[-]digits[.digits]` of any
/// length, rounded half away from zero at `scale`.
fn format_grouped_digits(text: &str, scale: u8, style: NumberStyle) -> Option<String> {
    let (negative, digits) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    if !whole
        .bytes()
        .chain(fraction.bytes())
        .all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let scale = usize::from(scale);
    let mut magnitude = whole.as_bytes().to_vec();
    magnitude.extend(fraction.bytes().chain(std::iter::repeat(b'0')).take(scale));
    if fraction
        .as_bytes()
        .get(scale)
        .is_some_and(|digit| *digit >= b'5')
    {
        let mut carried = true;
        for digit in magnitude.iter_mut().rev() {
            if *digit == b'9' {
                *digit = b'0';
            } else {
                *digit += 1;
                carried = false;
                break;
            }
        }
        if carried {
            magnitude.insert(0, b'1');
        }
    }
    let magnitude = String::from_utf8(magnitude).ok()?;
    let magnitude = magnitude.trim_start_matches('0');
    let zero = magnitude.is_empty();
    Some(group_digits(
        if negative && !zero { "-" } else { "" },
        if zero {
            "0".to_owned()
        } else {
            magnitude.to_owned()
        },
        scale,
        style,
    ))
}

fn format_grouped(units: i128, scale: u8, style: NumberStyle) -> String {
    let sign = if units < 0 { "-" } else { "" };
    let magnitude = units.unsigned_abs().to_string();
    group_digits(sign, magnitude, usize::from(scale), style)
}

/// Writes the digits of a count of `10^-scale` units as a grouped number.
fn group_digits(sign: &str, magnitude: String, scale: usize, style: NumberStyle) -> String {
    let padded = if magnitude.len() <= scale {
        format!("{}{magnitude}", "0".repeat(scale + 1 - magnitude.len()))
    } else {
        magnitude
    };
    let (integer, fraction) = padded.split_at(padded.len() - scale);
    let mut grouped = String::with_capacity(integer.len() + integer.len() / 2);
    for (index, digit) in integer.chars().enumerate() {
        // Digits to the right of this one. The first separator stands three
        // digits from the end; the rest follow every `later_group` digits.
        let after = integer.len() - index;
        if let Some(separator) = style.thousands
            && index > 0
            && after >= 3
            && (after - 3) % style.later_group == 0
        {
            grouped.push(separator);
        }
        grouped.push(digit);
    }
    if fraction.is_empty() {
        format!("{sign}{grouped}")
    } else {
        format!("{sign}{grouped}{}{fraction}", style.decimal)
    }
}

/// How a locale writes a number in `FORMAT()`: its decimal point, the
/// separator between digit groups when it groups at all, and the size of
/// every group after the first three digits.
#[derive(Clone, Copy)]
struct NumberStyle {
    decimal: char,
    thousands: Option<char>,
    later_group: usize,
}

impl NumberStyle {
    const EN_US: Self = Self::new('.', Some(','), 3);

    const fn new(decimal: char, thousands: Option<char>, later_group: usize) -> Self {
        Self {
            decimal,
            thousands,
            later_group,
        }
    }

    /// The style of a locale by name, as measured from `MySQL` 8.4 for each
    /// locale it knows. A name it does not know formats as `en_US`.
    fn of_locale(name: &str) -> Self {
        const COMMA_SPACE: &[&str] = &[
            "sv_SE", "cs_CZ", "et_EE", "fi_FI", "lv_LV", "mk_MK", "ru_RU", "sk_SK", "es_CR",
            "sv_FI",
        ];
        const COMMA_DOT: &[&str] = &[
            "de_DE", "be_BY", "da_DK", "es_ES", "fo_FO", "hu_HU", "id_ID", "is_IS", "lt_LT",
            "mn_MN", "nb_NO", "ro_RO", "ru_UA", "sq_AL", "tr_TR", "uk_UA", "vi_VN", "de_BE",
            "de_LU", "es_AR", "es_BO", "es_CL", "es_CO", "es_EC", "es_PY", "es_UY", "es_VE",
            "no_NO",
        ];
        const COMMA_UNGROUPED: &[&str] = &[
            "fr_FR", "ca_ES", "de_AT", "eu_ES", "gl_ES", "hr_HR", "nl_NL", "pl_PL", "pt_BR",
            "pt_PT", "sl_SI", "fr_BE", "fr_CA", "fr_CH", "fr_LU", "it_IT", "nl_BE", "el_GR",
        ];
        const DOT_UNGROUPED: &[&str] = &["ar_SA", "sr_RS"];
        const COMMA_APOSTROPHE: &[&str] = &["it_CH", "rm_CH"];
        const DOT_COMMA_BY_TWO: &[&str] = &["ta_IN", "te_IN", "en_IN"];
        let among = |names: &[&str]| names.iter().any(|known| known.eq_ignore_ascii_case(name));
        if among(COMMA_DOT) {
            Self::new(',', Some('.'), 3)
        } else if among(COMMA_UNGROUPED) {
            Self::new(',', None, 3)
        } else if among(COMMA_SPACE) {
            Self::new(',', Some(' '), 3)
        } else if among(DOT_UNGROUPED) {
            Self::new('.', None, 3)
        } else if among(COMMA_APOSTROPHE) {
            Self::new(',', Some('\''), 3)
        } else if among(DOT_COMMA_BY_TWO) {
            Self::new('.', Some(','), 2)
        } else if name.eq_ignore_ascii_case("de_CH") {
            Self::new('.', Some('\''), 3)
        } else if name.eq_ignore_ascii_case("bg_BG") {
            // The separator this locale carries in `MySQL` is the NUL byte.
            Self::new(',', Some('\0'), 3)
        } else {
            Self::EN_US
        }
    }
}

const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let mut word = 0_u32;
        for (index, byte) in chunk.iter().enumerate() {
            word |= u32::from(*byte) << (16 - 8 * index);
        }
        for position in 0..4 {
            if position <= chunk.len() {
                let index = usize::try_from((word >> (18 - 6 * position)) & 0x3F)
                    .expect("six bits fit usize");
                output.push(char::from(BASE64_ALPHABET[index]));
            } else {
                output.push('=');
            }
        }
    }
    output
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    // MySQL skips whitespace between encoded groups, and its notion of
    // whitespace includes the vertical tab. Rust's `is_ascii_whitespace`
    // follows the WhatWG set, which deliberately excludes it — so
    // FROM_BASE64 rejected a vertical tab that MySQL accepts. Measured, not
    // assumed: MySQL answers 61 for CHAR(11) between the group and the end.
    let cleaned = text
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace() && *byte != 0x0B)
        .collect::<Vec<_>>();
    if cleaned.len() % 4 != 0 {
        return None;
    }
    let value_of = |byte: u8| -> Option<u32> {
        BASE64_ALPHABET
            .iter()
            .position(|candidate| *candidate == byte)
            .and_then(|position| u32::try_from(position).ok())
    };
    let mut output = Vec::with_capacity(cleaned.len() / 4 * 3);
    for chunk in cleaned.chunks(4) {
        let padding = chunk.iter().rev().take_while(|byte| **byte == b'=').count();
        if padding > 2 || chunk[..4 - padding].contains(&b'=') {
            return None;
        }
        let mut word = 0_u32;
        for (index, byte) in chunk.iter().enumerate() {
            let bits = if *byte == b'=' { 0 } else { value_of(*byte)? };
            word |= bits << (18 - 6 * index);
        }
        for position in 0..(3 - padding) {
            output.push(
                u8::try_from((word >> (16 - 8 * position)) & 0xFF).expect("eight bits fit u8"),
            );
        }
    }
    Some(output)
}

/// Hard resource boundaries for the linear-time regex engine. Subject work
/// is linear in the already-accounted input bytes; these caps bound parser
/// work and compiled automata. Literal programs belong to the compiled query;
/// dynamic programs are deliberately uncached and die after the row.
const MAX_REGEX_PATTERN_BYTES: usize = 64 * 1024;
const MAX_COMPILED_REGEX_BYTES: usize = 1 << 20;
// A compiled literal retains the pattern once in the bound literal and once
// in `CompiledRegex::signature`. Leave a small fixed allowance for the
// `Regex`, `Arc`, `String`, and enum/container metadata as well.
const REGEX_PROGRAM_METADATA_BYTES: usize = 4 * 1024;
const REGEX_COMPILED_MEMORY_UPPER_BOUND: usize =
    MAX_COMPILED_REGEX_BYTES + 2 * MAX_REGEX_PATTERN_BYTES + REGEX_PROGRAM_METADATA_BYTES;
pub(crate) const REGEX_PROGRAM_MEMORY_UPPER_BOUND: usize =
    2 * REGEX_COMPILED_MEMORY_UPPER_BOUND + sql_regex::WORKSPACE_LIMIT;

pub(crate) const fn is_regex_function(function: ScalarFunction) -> bool {
    matches!(
        function,
        ScalarFunction::RegexpLike { .. }
            | ScalarFunction::RegexpSubstr
            | ScalarFunction::RegexpInstr
            | ScalarFunction::RegexpReplace
    )
}

/// Whether any operand is a binary string, which makes `MySQL` compare the
/// pair case-sensitively rather than under a collation.
fn binary_operand(values: &[Value]) -> bool {
    values.iter().any(|value| matches!(value, Value::Binary(_)))
}

/// Search is case-insensitive but accent-sensitive. Keep source character
/// boundaries so an expansion matches only in full and never shifts a position.
fn locate_collated(
    needle: &str,
    haystack: &str,
    start: i64,
    binary: bool,
    collation: Collation,
) -> u64 {
    if binary
        || matches!(
            collation,
            Collation::Utf8mb4Bin
                | Collation::Latin1Bin
                | Collation::Koi8RBin
                | Collation::Latin2Bin
                | Collation::Tis620Bin
                | Collation::Utf8mb40900AsCs
        )
    {
        return locate(needle, haystack, start);
    }
    if needle.is_ascii() && haystack.is_ascii() {
        return locate(
            &needle.to_ascii_lowercase(),
            &haystack.to_ascii_lowercase(),
            start,
        );
    }
    if start <= 0 {
        return 0;
    }
    let mut folded_needle = String::new();
    for character in needle.chars() {
        append_search_fold(&mut folded_needle, character, collation);
    }
    let mut folded = String::new();
    let mut boundaries = Vec::with_capacity(haystack.chars().count().saturating_add(1));
    for character in haystack.chars() {
        boundaries.push(folded.len());
        append_search_fold(&mut folded, character, collation);
    }
    boundaries.push(folded.len());
    let Some(mut offset) = usize::try_from(start - 1)
        .ok()
        .and_then(|index| boundaries.get(index))
        .copied()
    else {
        return 0;
    };
    while let Some(relative) = folded[offset..].find(&folded_needle) {
        let begin = offset + relative;
        let end = begin + folded_needle.len();
        if let Ok(index) = boundaries.binary_search(&begin)
            && boundaries.binary_search(&end).is_ok()
        {
            return u64::try_from(index).unwrap_or(u64::MAX).saturating_add(1);
        }
        let Some(character) = folded[begin..].chars().next() else {
            break;
        };
        offset = begin + character.len_utf8();
    }
    0
}

fn append_search_fold(output: &mut String, character: char, collation: Collation) {
    use unicode_casefold::{Locale, UnicodeCaseFold as _, Variant};
    use unicode_normalization::UnicodeNormalization as _;
    if collation == Collation::Utf8mb4GeneralCi {
        output.extend(character.case_fold_with(Variant::Simple, Locale::NonTurkic));
    } else {
        output.extend(std::iter::once(character).nfd().case_fold());
    }
}

/// Rewrites POSIX bracket classes to their Unicode equivalents.
///
/// `MySQL` 8.4 runs ICU, where `[[:alpha:]]` matches any alphabetic character;
/// Rust's regex crate defines the POSIX classes over ASCII, so
/// `REGEXP_LIKE('e-acute', '[[:alpha:]]')` answered 0 where `MySQL` answers 1.
/// Only the classes whose ASCII and Unicode definitions actually differ are
/// rewritten; `[:xdigit:]` and the punctuation classes are ASCII in both.
fn unicode_posix_classes(pattern: &str) -> String {
    const CLASSES: [(&str, &str); 7] = [
        ("[:alpha:]", "\\p{Alphabetic}"),
        ("[:alnum:]", "\\p{Alphabetic}\\p{Nd}"),
        ("[:digit:]", "\\p{Nd}"),
        ("[:lower:]", "\\p{Lowercase}"),
        ("[:upper:]", "\\p{Uppercase}"),
        ("[:space:]", "\\s"),
        ("[:word:]", "\\w"),
    ];
    if !pattern.contains("[:") {
        return pattern.to_owned();
    }
    let mut rewritten = pattern.to_owned();
    for (posix, unicode) in CLASSES {
        if rewritten.contains(posix) {
            rewritten = rewritten.replace(posix, unicode);
        }
    }
    rewritten
}

/// ICU treats CR, CRLF, NEL, LS, and PS as line endings by default. Rust's
/// regex engine treats only LF specially, so normalize those sequences for
/// `REGEXP_LIKE` unless `MySQL`'s `u` (Unix-lines-only) match flag is present.
fn normalize_mysql_regex_line_endings(text: &str) -> String {
    let mut normalized = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                normalized.push('\n');
            }
            '\u{0085}' | '\u{2028}' | '\u{2029}' => normalized.push('\n'),
            other => normalized.push(other),
        }
    }
    normalized
}

/// `WEIGHT_STRING`: the weights of the first `characters` characters, cut
/// to `bytes` bytes and, with `fill`, made exactly that wide with the
/// weight a pad has. Apart from the scalar evaluator, whose frame every
/// nested expression pays for.
#[inline(never)]
fn weight_string_value(value: &Value, function: ScalarFunction) -> Result<Value, ExecError> {
    let ScalarFunction::WeightString {
        collation,
        characters,
        bytes,
        fill,
        narrow,
    } = function
    else {
        return Err(ExecError::InvalidExpressionType);
    };
    let characters = characters.map(|characters| characters.get() as usize);
    let (mut weights, pad): (Vec<u8>, &[u8]) = match (value, collation) {
        (Value::Binary(bytes), None) => {
            let kept = characters.map_or(bytes.len(), |limit| limit.min(bytes.len()));
            (bytes[..kept].to_vec(), &[0])
        }
        (Value::Utf8(text), Some(named)) => {
            let named = Collation::from_mysql_name(named.as_str())
                .ok_or(ExecError::InvalidExpressionType)?;
            if narrow && named == Collation::Utf8mb4Bin {
                (
                    crate::collation::weight_string_basic_bin(text, characters),
                    &[0x00, 0x20],
                )
            } else {
                let weights = crate::collation::weight_string(named, text, characters)
                    .ok_or(ExecError::InvalidExpressionType)?;
                (weights, crate::collation::weight_string_pad(named))
            }
        }
        _ => return Err(ExecError::InvalidExpressionType),
    };
    if let Some(width) = bytes.map(|bytes| bytes.get() as usize) {
        weights.truncate(width);
        if fill {
            // The weights so far end on a whole one, so the pad starts on
            // its first byte.
            let missing = width - weights.len();
            weights.extend(pad.iter().copied().cycle().take(missing));
        }
    }
    Ok(Value::Binary(weights))
}

fn compile_regex(
    pattern: &str,
    match_type: &str,
    collation: Collation,
) -> Result<CompiledRegex, ExecError> {
    if pattern.len() > MAX_REGEX_PATTERN_BYTES {
        return Err(ExecError::InvalidExpressionType);
    }
    let mut case_insensitive = !matches!(
        collation,
        Collation::Utf8mb40900AsCs
            | Collation::Utf8mb4Bin
            | Collation::Latin1Bin
            | Collation::Koi8RBin
            | Collation::Latin2Bin
            | Collation::Tis620Bin
    );
    let mut multi_line = false;
    let mut dot_matches_new_line = false;
    for option in match_type.chars() {
        match option {
            // When c and i conflict, MySQL lets the rightmost flag win.
            'c' => case_insensitive = false,
            'i' => case_insensitive = true,
            'm' => multi_line = true,
            'n' => dot_matches_new_line = true,
            // Subject normalization, not compilation, implements this flag.
            'u' => {}
            _ => return Err(ExecError::InvalidExpressionType),
        }
    }
    let signature = format!(
        "{}{}{}{}\0{pattern}",
        u8::from(case_insensitive),
        u8::from(multi_line),
        u8::from(dot_matches_new_line),
        u8::from(match_type.contains('u'))
    );
    let translated = unicode_posix_classes(pattern);
    let program = Arc::new(sql_regex::Program::new(
        &translated,
        case_insensitive,
        multi_line,
        dot_matches_new_line,
        if match_type.contains('u') {
            sql_regex::LineEndings::Unix
        } else {
            sql_regex::LineEndings::Unicode
        },
    )?);
    Ok(CompiledRegex { signature, program })
}

fn compile_literal_regex(
    function: ScalarFunction,
    args: &[BoundExpr],
    collation: Collation,
) -> Result<Option<CompiledRegex>, ExecError> {
    let Some((pattern, match_type)) = literal_regex_arguments(function, args) else {
        return Ok(None);
    };
    compile_regex(pattern, match_type, collation).map(Some)
}

fn literal_regex_arguments(function: ScalarFunction, args: &[BoundExpr]) -> Option<(&str, &str)> {
    if !is_regex_function(function) {
        return None;
    }
    let Some(BoundExpr {
        kind: BoundExprKind::Literal(Value::Utf8(pattern)),
        ..
    }) = args.get(1)
    else {
        return None;
    };
    let match_type = match args.get(regex_match_type_index(function)) {
        None => "",
        Some(BoundExpr {
            kind: BoundExprKind::Literal(Value::Utf8(match_type)),
            ..
        }) => match_type,
        Some(_) => return None,
    };
    Some((pattern, match_type))
}

/// Where a regular-expression function takes its `match_type` argument.
const fn regex_match_type_index(function: ScalarFunction) -> usize {
    match function {
        ScalarFunction::RegexpSubstr => 4,
        ScalarFunction::RegexpInstr | ScalarFunction::RegexpReplace => 5,
        _ => 2,
    }
}

/// The byte offset a 1-based character `position` argument starts a search
/// at. `MySQL` refuses a position before the first character or after the
/// last - one past it only for `REGEXP_SUBSTR` and `REGEXP_REPLACE` -
/// except in an empty subject, which has nothing to search either way.
fn regex_start(text: &str, position: Option<&Value>, past_end: bool) -> Result<usize, ExecError> {
    let Some(position) = position else {
        return Ok(0);
    };
    let position = mysql_i64(position)?;
    if text.is_empty() {
        return Ok(0);
    }
    let limit = text.chars().count() + usize::from(past_end);
    let index = usize::try_from(position)
        .ok()
        .filter(|index| (1..=limit).contains(index))
        .ok_or(ExecError::InvalidExpressionType)?;
    Ok(text
        .char_indices()
        .nth(index - 1)
        .map_or(text.len(), |(byte, _)| byte))
}

/// An `occurrence` argument: absent is 1, a negative count reads as 1.
fn regex_occurrence(occurrence: Option<&Value>) -> Result<usize, ExecError> {
    let Some(occurrence) = occurrence else {
        return Ok(1);
    };
    let occurrence = mysql_i64(occurrence)?;
    Ok(usize::try_from(occurrence).unwrap_or(1))
}

pub(crate) fn bound_regex_memory_upper_bound(expr: &BoundExpr) -> usize {
    match &expr.kind {
        BoundExprKind::PreparedIn { expr, .. }
        | BoundExprKind::Unary { expr, .. }
        | BoundExprKind::IsNull { expr, .. }
        | BoundExprKind::InSubquery { expr, .. } => bound_regex_memory_upper_bound(expr),
        BoundExprKind::Binary { left, right, .. } => bound_regex_memory_upper_bound(left)
            .saturating_add(bound_regex_memory_upper_bound(right)),
        BoundExprKind::Scalar { function, args } => {
            let nested = args.iter().fold(0_usize, |bytes, argument| {
                bytes.saturating_add(bound_regex_memory_upper_bound(argument))
            });
            nested.saturating_add(literal_regex_arguments(*function, args).map_or(
                0,
                |(pattern, match_type)| {
                    let copies = 1 + usize::from(sql_regex::needs_boundaries(
                        pattern,
                        match_type.contains('m'),
                    ));
                    // A pattern for the backtracking machine also holds
                    // that machine's stack and capture log while it runs.
                    // One the automaton may refuse for its counts runs
                    // there too, and is charged as if it will.
                    let translated = unicode_posix_classes(pattern);
                    let search = if sql_regex::needs_backtracking(&translated)
                        || sql_regex::largest_count(&translated) > sql_regex::AUTOMATON_COUNT
                    {
                        sql_backtrack::WORKSPACE
                    } else {
                        0
                    };
                    (copies * REGEX_COMPILED_MEMORY_UPPER_BOUND).saturating_add(search)
                },
            ))
        }
        BoundExprKind::Column(_)
        | BoundExprKind::GroupKey(_)
        | BoundExprKind::Aggregate(_)
        | BoundExprKind::Window(_)
        | BoundExprKind::Literal(_)
        | BoundExprKind::ScalarSubquery(_)
        | BoundExprKind::ExistsSubquery { .. } => 0,
    }
}

fn regex_program(
    literal: Option<&CompiledRegex>,
    pattern: &str,
    match_type: &str,
    collation: Collation,
) -> Result<Arc<sql_regex::Program>, ExecError> {
    literal.map_or_else(
        || compile_regex(pattern, match_type, collation).map(|compiled| compiled.program),
        |compiled| Ok(Arc::clone(&compiled.program)),
    )
}

#[cfg(test)]
fn compiled_regex(pattern: &str) -> Result<Arc<sql_regex::Program>, ExecError> {
    compile_regex(pattern, "", Collation::default()).map(|compiled| compiled.program)
}

/// Exact CEIL/FLOOR of canonical decimal text: the integer part, adjusted
/// by one when a fractional remainder exists in the rounding direction.
fn decimal_integer_bound(
    text: &str,
    ceiling: bool,
    data_type: Option<DataType>,
) -> Result<Value, ExecError> {
    let (whole, fraction) = text.rsplit_once('.').unwrap_or((text, ""));
    let has_fraction = fraction.bytes().any(|byte| byte != b'0');
    // An integer part past BIGINT is typed a scale-zero DECIMAL and
    // answered exactly, one unit toward the bound when a fraction remains.
    if matches!(data_type, Some(DataType::Decimal { .. })) {
        let mut integer =
            pintail_types::parse_decimal_wide(whole, 0).ok_or(ExecError::NumericOverflow)?;
        let negative = text.starts_with('-');
        if has_fraction && ceiling != negative {
            let step = WideInt::from_i128(if ceiling { 1 } else { -1 });
            integer = integer
                .checked_add(step)
                .ok_or(ExecError::NumericOverflow)?;
        }
        if integer.is_zero() {
            // CEIL(-0.5) is 0, not a signed zero.
            integer = WideInt::from_i128(0);
        }
        return Ok(Value::Utf8(pintail_types::format_decimal_wide(&integer, 0)));
    }
    let mut integer: i64 = whole.parse().map_err(|_| ExecError::NumericOverflow)?;
    if has_fraction {
        let negative = text.starts_with('-');
        if ceiling && !negative {
            integer = integer.checked_add(1).ok_or(ExecError::NumericOverflow)?;
        }
        if !ceiling && negative {
            integer = integer.checked_sub(1).ok_or(ExecError::NumericOverflow)?;
        }
    }
    Ok(Value::Int64(integer))
}

pub(crate) use pintail_types::mysql_json_text;

/// Maps a SQL value to the JSON value `MySQL` would store for it inside
/// `JSON_OBJECT`/`JSON_ARRAY`: NULL becomes JSON null, numbers stay
/// numbers, everything else is a JSON string.
pub(crate) fn json_value_of(value: &Value) -> serde_json::Value {
    match value {
        Value::Null => serde_json::Value::Null,
        // BOOLEAN is TINYINT(1) in MySQL, which JSON renders numerically.
        Value::Boolean(inner) => serde_json::Value::from(i64::from(*inner)),
        Value::Int64(inner) => serde_json::Value::from(*inner),
        Value::UInt64(inner) => serde_json::Value::from(*inner),
        Value::Float64(inner) => serde_json::Value::from(inner.get()),
        Value::Utf8(inner) | Value::Enum { label: inner, .. } => {
            serde_json::Value::String(inner.clone())
        }
        Value::DecimalAverage(average) => {
            let inner = &average.label;
            serde_json::Value::String(inner.clone())
        }
        Value::Binary(inner) => {
            serde_json::Value::String(String::from_utf8_lossy(inner).into_owned())
        }
    }
}

/// One value inside a constructed JSON document.
///
/// `MySQL` renders an exact DECIMAL as a JSON *number* carrying its scale —
/// `10.50`, not `10.5` and not `"10.50"` (measured against 8.4).
/// `serde_json::Number` cannot hold that without the `arbitrary_precision`
/// feature, and that feature makes `Number` equality compare raw text, which
/// would break `JSON_CONTAINS` (`1` would stop matching `1.0`). Carrying the
/// exact text through to our own renderer avoids both problems.
pub(crate) enum JsonScalar {
    /// An ordinary JSON value.
    Value(serde_json::Value),
    /// Numeric text emitted verbatim.
    Number(String),
}

/// Renders one constructed member, delegating anything but exact numeric
/// text to the shared document renderer.
pub(crate) fn json_scalar_text(scalar: &JsonScalar) -> String {
    match scalar {
        JsonScalar::Value(value) => mysql_json_text(value),
        JsonScalar::Number(text) => text.clone(),
    }
}

/// Converts a physical value using its retained logical SQL type. JSON and
/// equal-looking VARCHAR share the UTF-8 carrier, so only this metadata tells
/// constructors whether to embed a document, emit a bare number, or quote
/// ordinary text.
pub(crate) fn json_value_of_typed(
    value: &Value,
    data_type: Option<DataType>,
) -> Result<JsonScalar, ExecError> {
    if matches!(value, Value::Null) {
        return Ok(JsonScalar::Value(serde_json::Value::Null));
    }
    if data_type == Some(DataType::Json) {
        return serde_json::from_str(&scalar_string(value)?)
            .map(JsonScalar::Value)
            .map_err(|_| ExecError::InvalidExpressionType);
    }
    if matches!(data_type, Some(DataType::Decimal { .. }))
        && let Value::Utf8(text) = value
    {
        return Ok(JsonScalar::Number(text.clone()));
    }
    Ok(JsonScalar::Value(json_value_of(value)))
}

/// `MySQL` orders object keys by length, then lexicographically.
fn mysql_json_object_text(members: &[(String, JsonScalar)]) -> String {
    let mut order: Vec<usize> = (0..members.len()).collect();
    order.sort_by(|left, right| {
        let (left, right) = (&members[*left].0, &members[*right].0);
        left.len().cmp(&right.len()).then_with(|| left.cmp(right))
    });
    let mut output = String::from("{");
    for (position, index) in order.iter().enumerate() {
        if position > 0 {
            output.push_str(", ");
        }
        output.push_str(&serde_json::Value::String(members[*index].0.clone()).to_string());
        output.push_str(": ");
        output.push_str(&json_scalar_text(&members[*index].1));
    }
    output.push('}');
    output
}

fn mysql_json_array_text(items: &[JsonScalar]) -> String {
    let mut output = String::from("[");
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            output.push_str(", ");
        }
        output.push_str(&json_scalar_text(item));
    }
    output.push(']');
    output
}

/// Keep the first letter, drop vowels before deduplicating sound classes,
/// and retain every distinct consonant class after the fourth character.
fn mysql_soundex(text: &str) -> String {
    let mut letters = text
        .chars()
        .filter(|letter| letter.is_ascii_alphabetic() || u32::from(*letter) >= 0xc0);
    let Some(first) = letters.next() else {
        return String::new();
    };
    let mut result = first.to_ascii_uppercase().to_string();
    let code = |letter: char| match letter.to_ascii_uppercase() {
        'B' | 'F' | 'P' | 'V' => Some('1'),
        'C' | 'G' | 'J' | 'K' | 'Q' | 'S' | 'X' | 'Z' => Some('2'),
        'D' | 'T' => Some('3'),
        'L' => Some('4'),
        'M' | 'N' => Some('5'),
        'R' => Some('6'),
        _ => None,
    };
    let mut previous = code(first);
    for letter in letters {
        if let Some(next) = code(letter) {
            if Some(next) != previous {
                result.push(next);
            }
            previous = Some(next);
        }
    }
    while result.chars().count() < 4 {
        result.push('0');
    }
    result
}

/// `SUBSTRING_INDEX`: everything before the `count`-th delimiter from the
/// left, or after it from the right when `count` is negative.
fn substring_index(text: &str, delimiter: &str, count: i64) -> String {
    if delimiter.is_empty() || count == 0 {
        return String::new();
    }
    if count > 0 {
        let wanted = usize::try_from(count).unwrap_or(usize::MAX);
        let mut end = 0;
        for taken in 0..wanted {
            match text[end..].find(delimiter) {
                Some(offset) => {
                    if taken + 1 == wanted {
                        return text[..end + offset].to_owned();
                    }
                    end += offset + delimiter.len();
                }
                None => return text.to_owned(),
            }
        }
        return text.to_owned();
    }
    let wanted = usize::try_from(count.unsigned_abs()).unwrap_or(usize::MAX);
    let mut start = text.len();
    for taken in 0..wanted {
        match text[..start].rfind(delimiter) {
            Some(offset) => {
                if taken + 1 == wanted {
                    return text[offset + delimiter.len()..].to_owned();
                }
                start = offset;
            }
            None => return text.to_owned(),
        }
    }
    text.to_owned()
}

/// `MySQL` `CONV`: re-base an integer between bases 2..=36. A negative target
/// base asks for a signed reading; otherwise the value is unsigned 64-bit.
/// Parsing stops at the first digit invalid for the source base, matching
/// `MySQL` rather than rejecting the whole string.
fn conv_base(subject: &str, from: i64, to: i64) -> Option<String> {
    // Range-check before abs(): i64::MIN has no positive counterpart, so
    // abs() on it overflows — a panic in debug, a wrap in release.
    if !(2..=36).contains(&from.unsigned_abs()) || !(2..=36).contains(&to.unsigned_abs()) {
        return None;
    }
    let from_base = u32::try_from(from.unsigned_abs()).ok()?;
    let signed_output = to < 0;
    let to_base = u32::try_from(to.unsigned_abs()).ok()?;
    let trimmed = subject.trim();
    let (negative, digits) = match trimmed.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    let limit = if from < 0 {
        (i64::MAX as u64) + u64::from(negative)
    } else {
        u64::MAX
    };
    let mut magnitude = 0_u64;
    let mut overflow = false;
    for character in digits.chars() {
        let Some(digit) = character.to_digit(from_base) else {
            break;
        };
        if let Some(value) = magnitude
            .checked_mul(u64::from(from_base))
            .and_then(|scaled| scaled.checked_add(u64::from(digit)))
            .filter(|value| *value <= limit)
        {
            magnitude = value;
        } else {
            magnitude = limit;
            overflow = true;
        }
    }
    // A leading minus wraps in the 64-bit space, exactly as MySQL's
    // unsigned reading does; these are reinterpretations, not conversions.
    let value = if negative && overflow && from > 0 {
        // An overflowing negative unsigned input saturates at zero;
        // a representable magnitude still wraps in the unsigned domain.
        0
    } else if negative {
        magnitude.wrapping_neg()
    } else {
        magnitude
    };
    let as_signed = i64::from_ne_bytes(value.to_ne_bytes());
    let (sign, mut remaining) = if signed_output && as_signed < 0 {
        ("-", as_signed.unsigned_abs())
    } else {
        ("", value)
    };
    if remaining == 0 {
        return Some("0".to_owned());
    }
    let mut rendered = Vec::new();
    while remaining > 0 {
        let digit = u32::try_from(remaining % u64::from(to_base)).ok()?;
        rendered.push(char::from_digit(digit, to_base)?.to_ascii_uppercase());
        remaining /= u64::from(to_base);
    }
    rendered.reverse();
    Some(format!(
        "{sign}{}",
        rendered.into_iter().collect::<String>()
    ))
}

fn interval_second_micros(
    value: &Value,
    argument_type: Option<DataType>,
) -> Result<i128, ExecError> {
    // An unsigned count past the signed range is the signed integer of the
    // same bits, as for every other unit.
    if !matches!(value, Value::UInt64(number) if i64::try_from(*number).is_err()) {
        let text = scalar_string(value)?;
        if let Some(micros) = pintail_types::parse_decimal_rounded(&text, 6) {
            return Ok(micros);
        }
    }
    Ok(i128::from(lenient_i64(value, argument_type, PastSigned::Wrap)?) * 1_000_000)
}

/// `MySQL` `MAKETIME`. Built by formatting rather than through a clock type:
/// `MySQL`'s TIME spans -838:59:59..=838:59:59, which no civil-time type
/// represents, and out-of-range hours clamp to that boundary.
fn make_time(
    hour: i64,
    minute: i64,
    second: &Value,
    second_type: Option<DataType>,
    truncate: bool,
) -> Option<String> {
    if !(0..=59).contains(&minute) {
        return None;
    }
    let text = scalar_string(second).ok()?;
    // Decimal input retains all written digits until the final microsecond
    // rounding. Non-decimal numeric spellings use their numeric value.
    let text = if pintail_types::parse_decimal_rounded(&text, 6).is_some() {
        text
    } else {
        let number = mysql_f64(second).ok()?;
        if !(0.0..60.0).contains(&number) {
            return None;
        }
        format!("{number:.9}")
    };
    let whole = text.split('.').next()?.parse::<i64>().ok()?;
    if !(0..=59).contains(&whole)
        || (text.starts_with('-') && text.bytes().any(|byte| matches!(byte, b'1'..=b'9')))
    {
        return None;
    }
    let fsp = match second_type {
        Some(DataType::Decimal { scale, .. }) => scale.min(6),
        Some(DataType::Float32 | DataType::Float64 | DataType::Utf8 | DataType::Binary) => 6,
        _ => text.split_once('.').map_or(0, |(_, digits)| {
            u8::try_from(digits.len().min(6)).unwrap_or(6)
        }),
    };
    let truncated;
    let rounded_text = if truncate && let Some((whole, fraction)) = text.split_once('.') {
        truncated = format!("{whole}.{}", &fraction[..fraction.len().min(6)]);
        &truncated
    } else {
        &text
    };
    let seconds = pintail_types::parse_decimal_rounded(rounded_text, 6)?;
    let micros =
        (i128::from(hour.unsigned_abs()) * 3_600 + i128::from(minute) * 60) * 1_000_000 + seconds;
    Some(render_time_micros(
        if hour < 0 { -micros } else { micros },
        fsp,
    ))
}

/// Parses a JSON-valued argument, raising rather than guessing when the text
/// is not JSON — every function except `JSON_VALID` requires a real document.
/// The longest document text whose parsed form is kept for the next reader.
const REUSED_JSON_BYTES: usize = 1 << 16;

thread_local! {
    /// The document the last JSON reader on this thread parsed, beside its
    /// text. Several readers of one column - two `JSON_EXTRACT`s and a
    /// `JSON_LENGTH`, say - are evaluated one after another for each row,
    /// and each parsed the same text again. One document is held, of
    /// bounded size, and it is matched by its whole text, so a reader never
    /// sees another document's parse.
    static LAST_JSON: std::cell::RefCell<Option<(String, std::rc::Rc<serde_json::Value>)>> =
        const { std::cell::RefCell::new(None) };
}

/// [`parse_json_argument`] for a function that only reads the document:
/// the parse is shared with the reader before it when that one read the
/// same text.
fn read_json_argument(value: &Value) -> Result<std::rc::Rc<serde_json::Value>, ExecError> {
    // Text is matched where it lies: copying it first was a copy per call.
    if let Value::Utf8(text) = value {
        if let Some(parsed) = held_json(text) {
            return Ok(parsed);
        }
        return parse_json_text(text.clone());
    }
    let text = scalar_string(value)?;
    match held_json(&text) {
        Some(parsed) => Ok(parsed),
        None => parse_json_text(text),
    }
}

/// The held parse, when it is of exactly `text`.
fn held_json(text: &str) -> Option<std::rc::Rc<serde_json::Value>> {
    let held = LAST_JSON.with_borrow(|last| {
        last.as_ref()
            .filter(|(known, _)| known == text)
            .map(|(_, parsed)| std::rc::Rc::clone(parsed))
    })?;
    crate::counters::count(|counters| {
        counters.json_documents_reused = counters.json_documents_reused.saturating_add(1);
    });
    Some(held)
}

fn parse_json_text(text: String) -> Result<std::rc::Rc<serde_json::Value>, ExecError> {
    let parsed = std::rc::Rc::new(
        serde_json::from_str::<serde_json::Value>(&text)
            .map_err(|_| ExecError::InvalidExpressionType)?,
    );
    LAST_JSON.with_borrow_mut(|last| {
        *last = (text.len() <= REUSED_JSON_BYTES).then(|| (text, std::rc::Rc::clone(&parsed)));
    });
    Ok(parsed)
}

fn parse_json_argument(value: &Value) -> Result<serde_json::Value, ExecError> {
    serde_json::from_str::<serde_json::Value>(&scalar_string(value)?)
        .map_err(|_| ExecError::InvalidExpressionType)
}

/// `MySQL` `JSON_TYPE` names. The engine has no typed JSON carrier, so an
/// integral number reports INTEGER and everything else numeric reports
/// DOUBLE; `MySQL`'s DECIMAL, DATE and BLOB categories need typed JSON
/// storage to distinguish and are recorded as a gap.
fn json_type_name(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "NULL",
        serde_json::Value::Bool(_) => "BOOLEAN",
        serde_json::Value::Number(number) => {
            // MySQL 8.4 reports a non-negative integer past 2^32 - 1 as
            // UNSIGNED INTEGER (measured: 4294967295 is INTEGER, 4294967296
            // is not), and any other integer as INTEGER.
            if number
                .as_u64()
                .is_some_and(|value| value > u64::from(u32::MAX))
            {
                "UNSIGNED INTEGER"
            } else if number.is_i64() || number.is_u64() {
                "INTEGER"
            } else {
                "DOUBLE"
            }
        }
        serde_json::Value::String(_) => "STRING",
        serde_json::Value::Array(_) => "ARRAY",
        serde_json::Value::Object(_) => "OBJECT",
    }
}

/// `MySQL` `JSON_CONTAINS` containment, which is asymmetric and recursive:
/// an array contains a non-array candidate when any element contains it, an
/// object contains an object when every candidate key is present and its
/// value contained, and scalars must be equal.
///
/// Every wanted element is looked for among every member, work that is the
/// product of the two documents' sizes, so each comparison is counted on
/// `steps`.
fn json_contains(
    target: &serde_json::Value,
    candidate: &serde_json::Value,
    steps: &mut crate::execution::InterruptCounter,
) -> Result<bool, ExecError> {
    steps.step()?;
    match (target, candidate) {
        (serde_json::Value::Array(items), serde_json::Value::Array(wanted)) => {
            for entry in wanted {
                let mut found = false;
                for item in items {
                    if json_contains(item, entry, steps)? {
                        found = true;
                        break;
                    }
                }
                if !found {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        (serde_json::Value::Array(items), _) => {
            for item in items {
                if json_contains(item, candidate, steps)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        (serde_json::Value::Object(members), serde_json::Value::Object(wanted)) => {
            for (key, entry) in wanted {
                let Some(member) = members.get(key) else {
                    return Ok(false);
                };
                if !json_contains(member, entry, steps)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        // Numbers are contained by value: 10 holds 10.0. The comparison is
        // exact, so two integers that round to one double stay different.
        (serde_json::Value::Number(_), serde_json::Value::Number(_)) => {
            Ok(crate::json_order::value_sort_key(target)
                == crate::json_order::value_sort_key(candidate))
        }
        (left, right) => Ok(left == right),
    }
}

/// Collects the paths of every string in `document` matching `pattern`.
///
/// `MySQL` matches with `LIKE` semantics — `%` for any run, `_` for one
/// character — against string values only; numbers and booleans never match.
/// Search stops at the first hit unless `all` is set.
struct JsonSearch<'a> {
    pattern: &'a str,
    escape: Option<char>,
    all: bool,
    collation: Collation,
    found: Vec<String>,
    /// Every member visited and every LIKE step is counted here: a large
    /// document times a wildcard pattern is work the data decides, and the
    /// search ends with the statement's interruption once it says to stop.
    steps: crate::execution::InterruptCounter,
}

impl JsonSearch<'_> {
    fn search(&mut self, document: &serde_json::Value, here: &str) -> Result<(), ExecError> {
        if !self.all && !self.found.is_empty() {
            return Ok(());
        }
        self.steps.step()?;
        match document {
            serde_json::Value::String(text) => {
                if like_search(
                    text,
                    self.pattern,
                    self.escape,
                    false,
                    self.collation,
                    &mut self.steps,
                )? {
                    self.found.push(here.to_owned());
                }
            }
            serde_json::Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    self.search(item, &format!("{here}[{index}]"))?;
                    if !self.all && !self.found.is_empty() {
                        return Ok(());
                    }
                }
            }
            serde_json::Value::Object(members) => {
                for (key, value) in members {
                    // A key needing quotes in a path gets them, so the answer
                    // can be fed straight back into JSON_EXTRACT.
                    let step = if !key.is_empty()
                        && key.chars().all(|c| c.is_alphanumeric() || c == '_')
                    {
                        format!("{here}.{key}")
                    } else {
                        format!("{here}.\"{key}\"")
                    };
                    self.search(value, &step)?;
                    if !self.all && !self.found.is_empty() {
                        return Ok(());
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// One step of a `MySQL` JSON path.
#[derive(Clone, Debug, PartialEq, Eq)]
enum JsonStep {
    Member(String),
    Index(usize),
    /// `[last]` / `[last-N]`: N cells back from the end.
    LastIndex(usize),
    /// `[M to N]`, inclusive on both ends.
    Range(JsonBound, JsonBound),
    /// `.*`: every member value of an object.
    WildMember,
    /// `[*]`: every cell of an array.
    WildIndex,
    /// `**`: this node and every descendant, before the following leg.
    Descent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JsonBound {
    Forward(usize),
    Last(usize),
}

impl JsonStep {
    /// Whether the step can select more than one target, which autowraps
    /// the result as an array and is refused by single-target functions.
    const fn multi(&self) -> bool {
        matches!(
            self,
            Self::Range(..) | Self::WildMember | Self::WildIndex | Self::Descent
        )
    }
}

fn parse_json_bound(text: &str) -> Result<JsonBound, ExecError> {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix("last") {
        let rest = rest.trim();
        if rest.is_empty() {
            return Ok(JsonBound::Last(0));
        }
        let back = rest
            .strip_prefix('-')
            .and_then(|digits| digits.trim().parse().ok())
            .ok_or(ExecError::InvalidExpressionType)?;
        return Ok(JsonBound::Last(back));
    }
    text.parse()
        .map(JsonBound::Forward)
        .map_err(|_| ExecError::InvalidExpressionType)
}

/// Parses `$.a[0].b` into its steps. Every JSON function that walks a path
/// goes through this, so a path cannot mean one thing in one function and
/// something else in another.
fn json_path_steps(path: &str) -> Result<Vec<JsonStep>, ExecError> {
    // A malformed path reports the position `MySQL`'s parser names: where it
    // stood when the path stopped making sense. A missing `$` counts the
    // character read in its place.
    let invalid = |position: usize| ExecError::InvalidJsonPath { position };
    let Some(rest) = path.strip_prefix('$') else {
        return Err(invalid(usize::from(!path.is_empty())));
    };
    let end = path.len();
    let mut steps = Vec::new();
    let mut chars = rest.char_indices().map(|(at, c)| (at + 1, c)).peekable();
    loop {
        while chars.next_if(|(_, c)| c.is_whitespace()).is_some() {}
        let Some((at, step)) = chars.next() else {
            break;
        };
        match step {
            '.' => {
                if chars.next_if(|&(_, c)| c == '*').is_some() {
                    steps.push(JsonStep::WildMember);
                    continue;
                }
                let mut key = String::new();
                let quoted = chars.next_if(|&(_, c)| c == '"').is_some();
                if quoted {
                    // A quoted name is a JSON string: `\"` and `\uXXXX`
                    // spell the characters they do in a document.
                    let mut raw = String::from("\"");
                    let mut closed = false;
                    while let Some((_, inner)) = chars.next() {
                        if inner == '"' {
                            closed = true;
                            break;
                        }
                        raw.push(inner);
                        if inner == '\\'
                            && let Some((_, escaped)) = chars.next()
                        {
                            raw.push(escaped);
                        }
                    }
                    if !closed {
                        return Err(invalid(end));
                    }
                    raw.push('"');
                    key = serde_json::from_str::<String>(&raw).map_err(|_| invalid(at + 1))?;
                } else {
                    while let Some((_, next)) =
                        chars.next_if(|&(_, c)| !matches!(c, '.' | '[') && !c.is_whitespace())
                    {
                        key.push(next);
                    }
                }
                if !quoted && (key.is_empty() || key.contains('*')) {
                    return Err(invalid(at + 1));
                }
                steps.push(JsonStep::Member(key));
            }
            '*' => {
                // `**` is its own leg: `$**.b`. A single `*` here, or a
                // path that ENDS with `**`, is invalid in MySQL too.
                if chars.next_if(|&(_, c)| c == '*').is_none() {
                    return Err(invalid(at + 1));
                }
                if chars.peek().is_none() {
                    return Err(invalid(end));
                }
                steps.push(JsonStep::Descent);
            }
            '[' => {
                let mut inside = String::new();
                let mut closed = false;
                for (_, inner) in chars.by_ref() {
                    if inner == ']' {
                        closed = true;
                        break;
                    }
                    inside.push(inner);
                }
                if !closed {
                    return Err(invalid(end));
                }
                let content = at + 1 + (inside.len() - inside.trim_start().len());
                let inside = inside.trim();
                let bound = |text: &str| parse_json_bound(text).map_err(|_| invalid(content));
                if inside == "*" {
                    steps.push(JsonStep::WildIndex);
                } else if let Some((from, to)) = inside.split_once(" to ") {
                    steps.push(JsonStep::Range(bound(from)?, bound(to)?));
                } else {
                    steps.push(match bound(inside)? {
                        JsonBound::Forward(index) => JsonStep::Index(index),
                        JsonBound::Last(back) => JsonStep::LastIndex(back),
                    });
                }
            }
            _ => return Err(invalid(at)),
        }
    }
    Ok(steps)
}
/// Object members in `MySQL`'s binary-JSON order: shortest key first, then
/// bytewise. Wildcard and descent traversal must agree with `JSON_KEYS`
/// and the object renderer about what "document order" means.
fn ordered_members(
    members: &serde_json::Map<String, serde_json::Value>,
) -> Vec<(&String, &serde_json::Value)> {
    let mut ordered: Vec<_> = members.iter().collect();
    ordered.sort_by(|left, right| {
        left.0
            .len()
            .cmp(&right.0.len())
            .then_with(|| left.0.cmp(right.0))
    });
    ordered
}

/// Collects every value the remaining steps select from `current`,
/// depth-first in document order. Non-array values autowrap where `MySQL`'s
/// path evaluation says they do: `[0]` and `[last]` on a non-array address
/// the value itself; `[*]` does not (measured).
fn collect_json_matches<'a>(
    current: &'a serde_json::Value,
    steps: &[JsonStep],
    out: &mut Vec<&'a serde_json::Value>,
) {
    let Some((step, rest)) = steps.split_first() else {
        out.push(current);
        return;
    };
    match step {
        JsonStep::Member(key) => {
            if let Some(value) = current.get(key) {
                collect_json_matches(value, rest, out);
            }
        }
        JsonStep::Index(index) => match current {
            serde_json::Value::Array(items) => {
                if let Some(value) = items.get(*index) {
                    collect_json_matches(value, rest, out);
                }
            }
            other if *index == 0 => collect_json_matches(other, rest, out),
            _ => {}
        },
        JsonStep::LastIndex(back) => match current {
            serde_json::Value::Array(items) => {
                if let Some(value) = items
                    .len()
                    .checked_sub(1 + back)
                    .and_then(|index| items.get(index))
                {
                    collect_json_matches(value, rest, out);
                }
            }
            other if *back == 0 => collect_json_matches(other, rest, out),
            _ => {}
        },
        JsonStep::Range(from, to) => match current {
            serde_json::Value::Array(items) if !items.is_empty() => {
                let resolve = |bound: &JsonBound| match bound {
                    JsonBound::Forward(index) => *index,
                    JsonBound::Last(back) => items.len().saturating_sub(1 + back),
                };
                let start = resolve(from);
                let end = resolve(to).min(items.len() - 1);
                for index in start..=end {
                    if let Some(value) = items.get(index) {
                        collect_json_matches(value, rest, out);
                    }
                }
            }
            // An empty array has no cell for a range to select; only a
            // value that is not an array stands in for its own first cell.
            serde_json::Value::Array(_) => {}
            other if matches!(from, JsonBound::Forward(0) | JsonBound::Last(0)) => {
                collect_json_matches(other, rest, out);
            }
            _ => {}
        },
        JsonStep::WildMember => {
            if let serde_json::Value::Object(members) = current {
                for (_, value) in ordered_members(members) {
                    collect_json_matches(value, rest, out);
                }
            }
        }
        // Measured: [*] selects array cells ONLY - a non-array does not
        // autowrap here the way [0] and [last] address it.
        JsonStep::WildIndex => {
            if let serde_json::Value::Array(items) = current {
                for value in items {
                    collect_json_matches(value, rest, out);
                }
            }
        }
        JsonStep::Descent => {
            collect_json_matches(current, rest, out);
            match current {
                serde_json::Value::Array(items) => {
                    for value in items {
                        collect_json_matches(value, steps, out);
                    }
                }
                serde_json::Value::Object(members) => {
                    for (_, value) in ordered_members(members) {
                        collect_json_matches(value, steps, out);
                    }
                }
                _ => {}
            }
        }
    }
}

/// Single-target path resolution: the shape modification and typed-answer
/// functions require. A path that could select several values (wildcards,
/// descent, ranges) errors here, exactly as `MySQL` refuses those tokens in
/// single-target positions.
fn json_path_lookup<'a>(
    document: &'a serde_json::Value,
    path: &str,
) -> Result<Option<&'a serde_json::Value>, ExecError> {
    let mut current = document;
    for step in json_path_steps(path)? {
        if step.multi() {
            return Err(ExecError::JsonPathWildcard);
        }
        let next = match step {
            JsonStep::Member(key) => current.get(&key),
            JsonStep::Index(index) => match current {
                serde_json::Value::Array(_) => current.get(index),
                other if index == 0 => Some(other),
                _ => None,
            },
            JsonStep::LastIndex(back) => match current {
                serde_json::Value::Array(items) => items
                    .len()
                    .checked_sub(1 + back)
                    .and_then(|index| items.get(index)),
                other if back == 0 => Some(other),
                _ => None,
            },
            JsonStep::Range(..)
            | JsonStep::WildMember
            | JsonStep::WildIndex
            | JsonStep::Descent => unreachable!("multi() refused above"),
        };
        match next {
            Some(value) => current = value,
            None => return Ok(None),
        }
    }
    Ok(Some(current))
}

/// A SQL scalar as a JSON value. Strings arrive pre-marked by the binder:
/// JSON-typed text parses as a document, JSON_QUOTE-wrapped text parses as
/// a JSON string literal, so "parse, else keep the text as a string" is
/// unambiguous rather than a guess.
fn sql_value_to_json(value: &Value) -> serde_json::Value {
    match value {
        Value::Null => serde_json::Value::Null,
        Value::Boolean(flag) => serde_json::Value::Bool(*flag),
        Value::Int64(number) => serde_json::Value::from(*number),
        Value::UInt64(number) => serde_json::Value::from(*number),
        Value::Float64(number) => serde_json::Number::from_f64(number.get())
            .map_or(serde_json::Value::Null, serde_json::Value::Number),
        Value::Utf8(text) | Value::Enum { label: text, .. } => {
            serde_json::from_str(text).unwrap_or_else(|_| serde_json::Value::String(text.clone()))
        }
        Value::DecimalAverage(average) => {
            let text = &average.label;
            {
                serde_json::from_str(text)
                    .unwrap_or_else(|_| serde_json::Value::String(text.clone()))
            }
        }
        Value::Binary(bytes) => {
            serde_json::Value::String(String::from_utf8_lossy(bytes).into_owned())
        }
    }
}

/// Applies one single-target path assignment, with `MySQL`'s rules: missing
/// intermediate legs are never created, an index past the end of an array
/// appends, and a non-array autowraps under an index step.
fn json_modify_in_place(
    document: &mut serde_json::Value,
    steps: &[JsonStep],
    new_value: serde_json::Value,
    insert: bool,
    replace: bool,
) {
    let Some((step, rest)) = steps.split_first() else {
        if replace {
            *document = new_value;
        }
        return;
    };
    if rest.is_empty() {
        match step {
            JsonStep::Member(key) => {
                if let serde_json::Value::Object(members) = document {
                    match members.get_mut(key) {
                        Some(existing) => {
                            if replace {
                                *existing = new_value;
                            }
                        }
                        None => {
                            if insert {
                                members.insert(key.clone(), new_value);
                            }
                        }
                    }
                }
                return;
            }
            JsonStep::Index(_) | JsonStep::LastIndex(_) => {
                let target = json_array_position(document, step);
                match (document, target) {
                    (serde_json::Value::Array(items), Some(index)) => {
                        if index < items.len() {
                            if replace {
                                items[index] = new_value;
                            }
                        } else if insert {
                            items.push(new_value);
                        }
                    }
                    (other, None) => {
                        // Autowrap: [0]/[last] address the value itself;
                        // a farther index appends beside it.
                        if matches!(step, JsonStep::Index(0) | JsonStep::LastIndex(0)) {
                            if replace {
                                *other = new_value;
                            }
                        } else if insert {
                            let existing = std::mem::take(other);
                            *other = serde_json::Value::Array(vec![existing, new_value]);
                        }
                    }
                    _ => {}
                }
                return;
            }
            _ => return,
        }
    }
    if let Some(next) = json_step_into(document, step) {
        json_modify_in_place(next, rest, new_value, insert, replace);
    }
}

/// Resolves an index step against an array document; `None` when the
/// document is not an array (the autowrap cases handle that at the caller).
fn json_array_position(document: &serde_json::Value, step: &JsonStep) -> Option<usize> {
    let serde_json::Value::Array(items) = document else {
        return None;
    };
    match step {
        JsonStep::Index(index) => Some(*index),
        JsonStep::LastIndex(back) => Some(items.len().checked_sub(1 + back).unwrap_or(usize::MAX)),
        _ => None,
    }
}

/// One mutable navigation step, mirroring the immutable walker's autowrap.
fn json_step_into<'a>(
    document: &'a mut serde_json::Value,
    step: &JsonStep,
) -> Option<&'a mut serde_json::Value> {
    match step {
        JsonStep::Member(key) => document.get_mut(key),
        JsonStep::Index(index) => match document {
            serde_json::Value::Array(items) => items.get_mut(*index),
            other if *index == 0 => Some(other),
            _ => None,
        },
        JsonStep::LastIndex(back) => match document {
            serde_json::Value::Array(items) => items
                .len()
                .checked_sub(1 + back)
                .and_then(|index| items.get_mut(index)),
            other if *back == 0 => Some(other),
            _ => None,
        },
        _ => None,
    }
}

fn json_remove_in_place(document: &mut serde_json::Value, steps: &[JsonStep]) {
    let Some((step, rest)) = steps.split_first() else {
        return;
    };
    if rest.is_empty() {
        match (step, &mut *document) {
            (JsonStep::Member(key), serde_json::Value::Object(members)) => {
                members.remove(key);
            }
            (JsonStep::Index(_) | JsonStep::LastIndex(_), serde_json::Value::Array(_)) => {
                if let Some(index) = json_array_position(document, step)
                    && let serde_json::Value::Array(items) = document
                    && index < items.len()
                {
                    items.remove(index);
                }
            }
            _ => {}
        }
        return;
    }
    if let Some(next) = json_step_into(document, step) {
        json_remove_in_place(next, rest);
    }
}

/// RFC 7386: an object patch merges member-wise, null members remove, and
/// any non-object patch replaces the target outright.
fn json_merge_patch(target: serde_json::Value, patch: serde_json::Value) -> serde_json::Value {
    let serde_json::Value::Object(patch_members) = patch else {
        return patch;
    };
    let mut merged = match target {
        serde_json::Value::Object(members) => members,
        _ => serde_json::Map::new(),
    };
    for (key, value) in patch_members {
        if value.is_null() {
            merged.remove(&key);
        } else {
            let base = merged.remove(&key).unwrap_or(serde_json::Value::Null);
            merged.insert(key, json_merge_patch(base, value));
        }
    }
    serde_json::Value::Object(merged)
}

/// A merge that keeps every value: two objects merge member by member,
/// merging again where both hold a key; two arrays concatenate; and
/// anything else is wrapped as a one-cell array first, so a scalar beside
/// an array becomes its neighbour and two scalars become a pair.
fn json_merge_preserve(left: serde_json::Value, right: serde_json::Value) -> serde_json::Value {
    use serde_json::Value as Json;
    match (left, right) {
        (Json::Object(mut members), Json::Object(additions)) => {
            for (key, value) in additions {
                let merged = match members.remove(&key) {
                    Some(existing) => json_merge_preserve(existing, value),
                    None => value,
                };
                members.insert(key, merged);
            }
            Json::Object(members)
        }
        (left, right) => {
            let cells = |value: Json| match value {
                Json::Array(items) => items,
                other => vec![other],
            };
            let mut items = cells(left);
            items.extend(cells(right));
            Json::Array(items)
        }
    }
}

fn json_depth(value: &serde_json::Value) -> i64 {
    match value {
        serde_json::Value::Array(items) => 1 + items.iter().map(json_depth).max().unwrap_or(0),
        serde_json::Value::Object(members) => {
            1 + members.values().map(json_depth).max().unwrap_or(0)
        }
        _ => 1,
    }
}

/// `MySQL`'s `JSON_PRETTY` layout: two-space indent per level, every member
/// and cell on its own line, empty containers inline.
fn json_pretty(value: &serde_json::Value, indent: usize) -> String {
    let pad = "  ".repeat(indent + 1);
    let close = "  ".repeat(indent);
    match value {
        serde_json::Value::Array(items) if !items.is_empty() => {
            let body = items
                .iter()
                .map(|item| format!("{pad}{}", json_pretty(item, indent + 1)))
                .collect::<Vec<_>>()
                .join(",\n");
            format!("[\n{body}\n{close}]")
        }
        serde_json::Value::Object(members) if !members.is_empty() => {
            let body = ordered_members(members)
                .into_iter()
                .map(|(key, member)| {
                    format!(
                        "{pad}{}: {}",
                        mysql_json_text(&serde_json::Value::String(key.clone())),
                        json_pretty(member, indent + 1)
                    )
                })
                .collect::<Vec<_>>()
                .join(",\n");
            format!("{{\n{body}\n{close}}}")
        }
        other => mysql_json_text(other),
    }
}

/// `MySQL`'s `JSON_OVERLAPS`: arrays intersect element-wise, an array against
/// anything else is membership, two objects share a member, and two scalars
/// compare equal - all under JSON equality.
///
/// Two arrays compare every pair, work the data decides, so each comparison
/// is counted and the search ends with the statement's interruption.
fn json_overlaps(left: &serde_json::Value, right: &serde_json::Value) -> Result<bool, ExecError> {
    let mut steps = crate::execution::InterruptCounter::checked();
    let mut equal = |a: &serde_json::Value, b: &serde_json::Value| {
        steps.step()?;
        Ok::<_, ExecError>(
            crate::json_order::value_sort_key(a) == crate::json_order::value_sort_key(b),
        )
    };
    match (left, right) {
        (serde_json::Value::Array(a), serde_json::Value::Array(b)) => {
            for item in a {
                for other in b {
                    if equal(item, other)? {
                        return Ok(true);
                    }
                }
            }
            Ok(false)
        }
        (serde_json::Value::Array(items), other) | (other, serde_json::Value::Array(items)) => {
            for item in items {
                if equal(item, other)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        (serde_json::Value::Object(a), serde_json::Value::Object(b)) => {
            for (key, value) in a {
                if let Some(member) = b.get(key)
                    && equal(member, value)?
                {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        (a, b) => equal(a, b),
    }
}

fn mysql_substring(value: &str, start: i64, length: i64) -> String {
    if start == 0 || length <= 0 {
        return String::new();
    }
    let character_count = value.chars().count();
    let start_character = if start > 0 {
        usize::try_from(start - 1).unwrap_or(usize::MAX)
    } else {
        // A negative start counts from the end; one reaching past the first
        // character selects nothing, rather than clamping to the start.
        match character_count
            .checked_sub(usize::try_from(start.unsigned_abs()).unwrap_or(usize::MAX))
        {
            Some(start) => start,
            None => return String::new(),
        }
    };
    let length = usize::try_from(length).unwrap_or(usize::MAX);
    value.chars().skip(start_character).take(length).collect()
}

/// One-based character position of `needle` in `haystack`, or 0.
///
/// Both sides arrive already case-folded or deliberately not: a binary
/// operand must compare byte-exact, and folding the haystack here defeated
/// that decision no matter what the caller passed.
fn locate(needle: &str, haystack: &str, start: i64) -> u64 {
    if start <= 0 {
        return 0;
    }
    let start = usize::try_from(start - 1).unwrap_or(usize::MAX);
    let Some(start_byte) = haystack
        .char_indices()
        .map(|(index, _)| index)
        .chain(std::iter::once(haystack.len()))
        .nth(start)
    else {
        return 0;
    };
    let suffix = &haystack[start_byte..];
    let Some(byte_position) = suffix.find(needle) else {
        return 0;
    };
    let character_position = suffix[..byte_position].chars().count();
    u64::try_from(start.saturating_add(character_position).saturating_add(1)).unwrap_or(u64::MAX)
}

/// Matches `value` against a LIKE `pattern`. After a `%` the match retries
/// from each later position, so the work can be the product of the two
/// lengths; each step is counted on `steps`, which ends the match with the
/// statement's interruption once it says to stop.
pub(crate) fn like_search(
    value: &str,
    pattern: &str,
    escape: Option<char>,
    binary: bool,
    collation: Collation,
    steps: &mut crate::execution::InterruptCounter,
) -> Result<bool, ExecError> {
    let value = value.chars().collect::<Vec<_>>();
    let mut tokens = Vec::with_capacity(pattern.chars().count());
    let mut pattern = pattern.chars();
    while let Some(character) = pattern.next() {
        if Some(character) == escape {
            tokens.push(LikeToken::Literal(pattern.next().unwrap_or(character)));
        } else {
            tokens.push(match character {
                '%' => LikeToken::AnyMany,
                '_' => LikeToken::AnyOne,
                literal => LikeToken::Literal(literal),
            });
        }
    }

    let mut value_index = 0;
    let mut token_index = 0;
    let mut wildcard = None;
    let mut wildcard_value = 0;
    while value_index < value.len() {
        steps.step()?;
        match tokens.get(token_index) {
            Some(LikeToken::Literal(literal))
                if like_literal_matches(value[value_index], *literal, binary, collation) =>
            {
                value_index += 1;
                token_index += 1;
            }
            Some(LikeToken::AnyOne) => {
                value_index += 1;
                token_index += 1;
            }
            Some(LikeToken::AnyMany) => {
                wildcard = Some(token_index);
                token_index += 1;
                wildcard_value = value_index;
            }
            _ => {
                let Some(wildcard_index) = wildcard else {
                    return Ok(false);
                };
                wildcard_value += 1;
                value_index = wildcard_value;
                token_index = wildcard_index + 1;
            }
        }
    }
    while matches!(tokens.get(token_index), Some(LikeToken::AnyMany)) {
        token_index += 1;
    }
    Ok(token_index == tokens.len())
}

fn like_literal_matches(value: char, literal: char, binary: bool, collation: Collation) -> bool {
    if binary {
        return value == literal;
    }
    let mut value_bytes = [0_u8; 4];
    let mut literal_bytes = [0_u8; 4];
    compare_utf8_mysql(
        value.encode_utf8(&mut value_bytes),
        literal.encode_utf8(&mut literal_bytes),
        collation,
    ) == Ordering::Equal
}

#[derive(Clone, Copy)]
enum LikeToken {
    Literal(char),
    AnyOne,
    AnyMany,
}

/// Whether every argument is an exact number and one is a DECIMAL: such a
/// list compares by value, not by the DECIMAL's text carrier.
fn exact_decimal_arguments(argument_types: &[Option<DataType>], arity: usize) -> bool {
    argument_types.len() == arity
        && argument_types.iter().all(|data_type| {
            matches!(
                data_type,
                Some(
                    DataType::Boolean
                        | DataType::Int8
                        | DataType::Int16
                        | DataType::Int32
                        | DataType::Int64
                        | DataType::UInt8
                        | DataType::UInt16
                        | DataType::UInt32
                        | DataType::UInt64
                        | DataType::Year
                        | DataType::Decimal { .. }
                )
            )
        })
        && argument_types
            .iter()
            .any(|data_type| matches!(data_type, Some(DataType::Decimal { .. })))
}

pub(crate) fn evaluate_in_list(
    values: &[Value],
    negated: bool,
    exact_decimal: bool,
    collation: Collation,
) -> Result<Value, ExecError> {
    // Nothing is a member of an empty set - not even NULL - so `NULL NOT IN`
    // an empty subquery is true, which is how an outer join scoped by a
    // membership list keeps a row whose list came back empty.
    if values.len() == 1 {
        return Ok(Value::Boolean(negated));
    }
    if matches!(values[0], Value::Null) {
        return Ok(Value::Null);
    }
    let mut saw_null = false;
    for candidate in &values[1..] {
        let comparison = if exact_decimal && !matches!(candidate, Value::Null) {
            Value::Boolean(compare_decimal_values(&values[0], candidate)? == Ordering::Equal)
        } else {
            evaluate_comparison(BinaryOp::Equal, &values[0], candidate, collation)?
        };
        match comparison {
            Value::Boolean(true) => return Ok(Value::Boolean(!negated)),
            Value::Null => saw_null = true,
            Value::Boolean(false) => {}
            _ => return Err(ExecError::InvalidExpressionType),
        }
    }
    if saw_null {
        Ok(Value::Null)
    } else {
        Ok(Value::Boolean(negated))
    }
}

fn evaluate_between(
    values: &[Value],
    negated: bool,
    exact_decimal: bool,
    collation: Collation,
) -> Result<Value, ExecError> {
    // DECIMAL values ride a text carrier, so against another exact number
    // they compare by value: compared as text, -12.50 sorted below -500.
    let compare = |op: BinaryOp, bound: &Value| -> Result<Value, ExecError> {
        if exact_decimal && !matches!(values[0], Value::Null) && !matches!(bound, Value::Null) {
            let ordering = compare_decimal_values(&values[0], bound)?;
            Ok(Value::Boolean(match op {
                BinaryOp::GreaterOrEqual => ordering != Ordering::Less,
                _ => ordering != Ordering::Greater,
            }))
        } else {
            evaluate_comparison(op, &values[0], bound, collation)
        }
    };
    let lower = compare(BinaryOp::GreaterOrEqual, &values[1])?;
    let upper = compare(BinaryOp::LessOrEqual, &values[2])?;
    let result = evaluate_logic(BinaryOp::And, &lower, &upper)?;
    match result {
        Value::Boolean(value) => Ok(Value::Boolean(if negated { !value } else { value })),
        Value::Null => Ok(Value::Null),
        _ => Err(ExecError::InvalidExpressionType),
    }
}

/// A Boolean answer column as a selection mask: a row survives only where
/// the answer is TRUE, which is what [`predicate_truth`] decides for the
/// row path - NULL and FALSE both drop it.
fn mask_of(column: &crate::ColumnVector, batch: &RecordBatch) -> Option<crate::SelectionMask> {
    let mut mask = crate::SelectionMask::all(batch.row_count());
    for row in 0..batch.row_count() {
        if !matches!(column.value(row), Some(Value::Boolean(true))) {
            mask.set(row, false).ok()?;
        }
    }
    Some(mask)
}

pub(crate) fn predicate_truth(value: &Value) -> Result<bool, ExecError> {
    Ok(mysql_truth(value)?.unwrap_or(false))
}

pub(crate) fn evaluate_unary(
    op: UnaryOp,
    value: &Value,
    data_type: Option<DataType>,
) -> Result<Value, ExecError> {
    if matches!(value, Value::Null) {
        return Ok(Value::Null);
    }
    match op {
        UnaryOp::Not => Ok(mysql_truth(value)?.map_or(Value::Null, |value| Value::Boolean(!value))),
        UnaryOp::Plus => cast_numeric(value, data_type),
        // The double itself, unless no BIGINT holds what it rounds to.
        UnaryOp::IntegerRead => {
            let number = mysql_f64(value)?;
            if (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&number) {
                Ok(value.clone())
            } else {
                Err(ExecError::NumericOverflow)
            }
        }
        // A decimal travels on the canonical-text carrier, so the storage
        // collapse below would send it to the Utf8 arm and reject it.
        // Negating the text keeps the value exact, which is the whole point
        // of carrying decimals as text.
        UnaryOp::Minus if matches!(data_type, Some(DataType::Decimal { .. })) => {
            let text = scalar_string(value)?;
            // A negated zero stays unsigned: `MySQL` prints -0.00 as 0.00.
            if text.bytes().all(|byte| matches!(byte, b'0' | b'.' | b'-')) {
                return Ok(Value::Utf8(text.trim_start_matches('-').to_owned()));
            }
            let negated = match text.strip_prefix('-') {
                Some(positive) => positive.to_owned(),
                None => format!("-{text}"),
            };
            Ok(Value::Utf8(negated))
        }
        UnaryOp::Minus => match data_type.map(DataType::storage_type) {
            Some(DataType::Float64) => Ok(Value::float64(-mysql_f64(value)?)),
            // An unsigned operand negates from its own range: 2^63 is past
            // BIGINT and its negation is BIGINT's lowest value.
            Some(DataType::Int64) => match value {
                Value::UInt64(unsigned) => i64::try_from(-i128::from(*unsigned))
                    .map(Value::Int64)
                    .map_err(|_| ExecError::NumericOverflow),
                value => mysql_i64(value)?
                    .checked_neg()
                    .map(Value::Int64)
                    .ok_or(ExecError::NumericOverflow),
            },
            Some(DataType::UInt64) => Err(ExecError::NumericOverflow),
            None => Ok(Value::Null),
            Some(DataType::Boolean | DataType::Utf8 | DataType::Binary) => {
                Err(ExecError::InvalidExpressionType)
            }
            Some(_) => unreachable!("storage_type returns a physical scalar type"),
        },
    }
}

pub(crate) fn evaluate_binary(
    op: BinaryOp,
    left: &Value,
    right: &Value,
    data_type: Option<DataType>,
    collation: Collation,
) -> Result<Value, ExecError> {
    match op {
        BinaryOp::And | BinaryOp::Or | BinaryOp::Xor => evaluate_logic(op, left, right),
        BinaryOp::Equal
        | BinaryOp::NotEqual
        | BinaryOp::Less
        | BinaryOp::LessOrEqual
        | BinaryOp::Greater
        | BinaryOp::GreaterOrEqual => evaluate_comparison(op, left, right, collation),
        BinaryOp::Add
        | BinaryOp::Subtract
        | BinaryOp::Multiply
        | BinaryOp::Divide
        | BinaryOp::IntegerDivide
        | BinaryOp::Modulo => evaluate_arithmetic(op, left, right, data_type),
        BinaryOp::BitAnd
        | BinaryOp::BitOr
        | BinaryOp::BitXor
        | BinaryOp::ShiftLeft
        | BinaryOp::ShiftRight => evaluate_bitwise(op, left, right),
    }
}

/// `MySQL` evaluates bit operators over `BIGINT UNSIGNED`: each operand is
/// its 64-bit pattern (a negative integer wraps), the result is unsigned,
/// and a shift by 64 or more bits is zero.
fn evaluate_bitwise(op: BinaryOp, left: &Value, right: &Value) -> Result<Value, ExecError> {
    if matches!(left, Value::Null) || matches!(right, Value::Null) {
        return Ok(Value::Null);
    }
    if let Value::Binary(left) = left {
        return match right {
            Value::Binary(right) => {
                if left.len() != right.len() {
                    return Err(ExecError::BinaryBitwiseLength);
                }
                let bytes = left
                    .iter()
                    .zip(right)
                    .map(|(left, right)| match op {
                        BinaryOp::BitAnd => left & right,
                        BinaryOp::BitOr => left | right,
                        BinaryOp::BitXor => left ^ right,
                        _ => unreachable!("binary shifts have numeric right operands"),
                    })
                    .collect();
                Ok(Value::Binary(bytes))
            }
            Value::UInt64(bits) if matches!(op, BinaryOp::ShiftLeft | BinaryOp::ShiftRight) => Ok(
                Value::Binary(shift_binary(left, *bits, op == BinaryOp::ShiftLeft)),
            ),
            _ => Err(ExecError::InvalidExpressionType),
        };
    }

    let (Some(left), Some(right)) = (bit_pattern(left)?, bit_pattern(right)?) else {
        return Ok(Value::Null);
    };
    let result = match op {
        BinaryOp::BitAnd => left & right,
        BinaryOp::BitOr => left | right,
        BinaryOp::BitXor => left ^ right,
        BinaryOp::ShiftLeft => u32::try_from(right)
            .ok()
            .and_then(|bits| left.checked_shl(bits))
            .unwrap_or(0),
        BinaryOp::ShiftRight => u32::try_from(right)
            .ok()
            .and_then(|bits| left.checked_shr(bits))
            .unwrap_or(0),
        _ => return Err(ExecError::InvalidExpressionType),
    };
    Ok(Value::UInt64(result))
}

/// Shift the big-endian bit stream without changing its byte width.
fn shift_binary(bytes: &[u8], bits: u64, left: bool) -> Vec<u8> {
    let mut result = vec![0; bytes.len()];
    let Ok(bits) = usize::try_from(bits) else {
        return result;
    };
    if bits / 8 >= bytes.len() {
        return result;
    }
    let whole = bits / 8;
    let part = bits % 8;
    for (index, output) in result.iter_mut().enumerate() {
        if left {
            let source = index + whole;
            if let Some(byte) = bytes.get(source) {
                *output = byte << part;
                if part != 0
                    && let Some(next) = bytes.get(source + 1)
                {
                    *output |= next >> (8 - part);
                }
            }
        } else if let Some(source) = index.checked_sub(whole) {
            *output = bytes[source] >> part;
            if part != 0
                && let Some(previous) = source.checked_sub(1)
            {
                *output |= bytes[previous] << (8 - part);
            }
        }
    }
    result
}

fn bit_pattern(value: &Value) -> Result<Option<u64>, ExecError> {
    Ok(match value {
        Value::Null => None,
        Value::Boolean(flag) => Some(u64::from(*flag)),
        Value::Int64(signed) => Some(u64::from_ne_bytes(signed.to_ne_bytes())),
        Value::UInt64(unsigned) => Some(*unsigned),
        _ => return Err(ExecError::InvalidExpressionType),
    })
}

fn evaluate_logic(op: BinaryOp, left: &Value, right: &Value) -> Result<Value, ExecError> {
    let left = mysql_truth(left)?;
    let right = mysql_truth(right)?;
    let result = match op {
        BinaryOp::And => match (left, right) {
            (Some(false), _) | (_, Some(false)) => Some(false),
            (Some(true), Some(true)) => Some(true),
            _ => None,
        },
        BinaryOp::Or => match (left, right) {
            (Some(true), _) | (_, Some(true)) => Some(true),
            (Some(false), Some(false)) => Some(false),
            _ => None,
        },
        BinaryOp::Xor => left.zip(right).map(|(left, right)| left ^ right),
        _ => return Err(ExecError::InvalidExpressionType),
    };
    Ok(result.map_or(Value::Null, Value::Boolean))
}

fn evaluate_comparison(
    op: BinaryOp,
    left: &Value,
    right: &Value,
    collation: Collation,
) -> Result<Value, ExecError> {
    if matches!(left, Value::Null) || matches!(right, Value::Null) {
        return Ok(Value::Null);
    }

    let ordering = compare_mysql(left, right, collation)?;
    let result = match op {
        BinaryOp::Equal => ordering == Ordering::Equal,
        BinaryOp::NotEqual => ordering != Ordering::Equal,
        BinaryOp::Less => ordering == Ordering::Less,
        BinaryOp::LessOrEqual => ordering != Ordering::Greater,
        BinaryOp::Greater => ordering == Ordering::Greater,
        BinaryOp::GreaterOrEqual => ordering != Ordering::Less,
        _ => return Err(ExecError::InvalidExpressionType),
    };
    Ok(Value::Boolean(result))
}

pub(crate) fn compare_mysql(
    left: &Value,
    right: &Value,
    collation: Collation,
) -> Result<Ordering, ExecError> {
    match (left, right) {
        (left, right) if left.text().is_some() && right.text().is_some() => Ok(compare_utf8_mysql(
            left.text().unwrap(),
            right.text().unwrap(),
            collation,
        )),
        // MySQL compares ENUM values as STRINGS in predicates, MIN/MAX and
        // BETWEEN - the declaration index governs only sorting, which the
        // sort comparator handles. Measured differentially against MySQL
        // 8.4: `status > 'processing'` keeps the labels lexically above
        // 'processing', not the ordinals above 2.
        (Value::Enum { label: left, .. }, Value::Enum { label: right, .. })
        | (Value::Enum { label: left, .. }, Value::Utf8(right))
        | (Value::Utf8(left), Value::Enum { label: right, .. }) => {
            Ok(compare_utf8_mysql(left, right, collation))
        }
        (Value::Binary(left), Value::Binary(right)) => Ok(left.cmp(right)),
        // One binary operand forces the WHOLE comparison binary, as in
        // MySQL: 'a' = BINARY 'A' is a byte comparison (NO PAD), not the
        // numeric coercion the untyped fallback would apply.
        (Value::Utf8(text), Value::Binary(bytes)) => Ok(text.as_bytes().cmp(bytes.as_slice())),
        (Value::Binary(bytes), Value::Utf8(text)) => Ok(bytes.as_slice().cmp(text.as_bytes())),
        (Value::Boolean(left), Value::Boolean(right)) => Ok(left.cmp(right)),
        (Value::Int64(left), Value::Int64(right)) => Ok(left.cmp(right)),
        (Value::UInt64(left), Value::UInt64(right)) => Ok(left.cmp(right)),
        (Value::Int64(left), Value::UInt64(right)) => {
            if *left < 0 {
                Ok(Ordering::Less)
            } else {
                Ok(u64::try_from(*left)
                    .expect("nonnegative i64 fits u64")
                    .cmp(right))
            }
        }
        (Value::UInt64(left), Value::Int64(right)) => {
            if *right < 0 {
                Ok(Ordering::Greater)
            } else {
                Ok(left.cmp(&u64::try_from(*right).expect("nonnegative i64 fits u64")))
            }
        }
        (Value::Float64(left), Value::Float64(right)) => left
            .get()
            .partial_cmp(&right.get())
            .ok_or(ExecError::InvalidExpressionType),
        _ => mysql_f64(left)?
            .partial_cmp(&mysql_f64(right)?)
            .ok_or(ExecError::InvalidExpressionType),
    }
}

/// Scalar text comparison: equality, inequality, `IN`, and sorting.
///
/// The collation arrives from the comparison node, which was given it when the
/// expression was compiled.
pub(crate) fn compare_utf8_mysql(left: &str, right: &str, collation: Collation) -> Ordering {
    crate::execution::compare_collated_text(left, right, collation)
}

/// `DIV` of operands that are not both integers: exact over decimal text,
/// through a double otherwise, and cut toward zero either way.
fn integer_quotient(left: &Value, right: &Value) -> Result<Value, ExecError> {
    // DIV is unsigned when either operand is, the same rule the integer
    // arms follow. Forcing the quotient into an i64 made a whole half of
    // the unsigned range an overflow error where MySQL answers - the top
    // of BIGINT UNSIGNED divided by anything is still in range.
    let unsigned = matches!(left, Value::UInt64(_)) || matches!(right, Value::UInt64(_));
    let quotient = |value: i128| -> Result<Value, ExecError> {
        if unsigned {
            u64::try_from(value)
                .map(Value::UInt64)
                .map_err(|_| ExecError::NumericOverflow)
        } else {
            i64::try_from(value)
                .map(Value::Int64)
                .map_err(|_| ExecError::NumericOverflow)
        }
    };
    let decimal = |value: &Value| -> Option<(String, u8)> {
        let text = match value {
            Value::Int64(number) => number.to_string(),
            Value::UInt64(number) => number.to_string(),
            Value::Utf8(text) => text.clone(),
            Value::DecimalAverage(average) => average.label.clone(),
            _ => return None,
        };
        let scale = text
            .split_once('.')
            .map_or(0, |(_, fraction)| fraction.len());
        Some((text, u8::try_from(scale).ok()?))
    };
    if let (Some((left_text, left_scale)), Some((right_text, right_scale))) =
        (decimal(left), decimal(right))
    {
        let scale = left_scale.max(right_scale);
        if let (Some(dividend), Some(divisor)) = (
            pintail_types::parse_decimal_rounded(&left_text, scale),
            pintail_types::parse_decimal_rounded(&right_text, scale),
        ) {
            if divisor == 0 {
                return Ok(divided_by_zero());
            }
            return quotient(dividend / divisor);
        }
    }
    let divisor = mysql_f64(right)?;
    if divisor == 0.0 {
        return Ok(divided_by_zero());
    }
    let truncated = (mysql_f64(left)? / divisor).trunc();
    quotient(
        format!("{truncated:.0}")
            .parse()
            .map_err(|_| ExecError::NumericOverflow)?,
    )
}

// One arm per storage domain; splitting hides the correspondence.
#[allow(clippy::too_many_lines)]
fn evaluate_arithmetic(
    op: BinaryOp,
    left: &Value,
    right: &Value,
    data_type: Option<DataType>,
) -> Result<Value, ExecError> {
    if matches!(left, Value::Null) || matches!(right, Value::Null) {
        return Ok(Value::Null);
    }
    if op == BinaryOp::IntegerDivide
        && matches!(data_type, Some(DataType::Int64 | DataType::UInt64))
        && [left, right].iter().any(|operand| {
            matches!(
                operand,
                Value::Float64(_) | Value::Utf8(_) | Value::Binary(_) | Value::DecimalAverage(_)
            )
        })
    {
        return integer_quotient(left, right);
    }
    if let Some(DataType::Decimal { scale: target, .. }) = data_type {
        match op {
            BinaryOp::Divide => return divide_decimal(left, right, target),
            BinaryOp::Modulo => return decimal_modulo(left, right, target),
            BinaryOp::Add | BinaryOp::Subtract | BinaryOp::Multiply => {
                return decimal_add_sub_mul(op, left, right, target);
            }
            _ => {}
        }
    }
    match data_type.map(DataType::storage_type) {
        Some(DataType::Float64) => {
            let left = mysql_f64(left)?;
            let right = mysql_f64(right)?;
            let value = match op {
                BinaryOp::Add => left + right,
                BinaryOp::Subtract => left - right,
                BinaryOp::Multiply => left * right,
                BinaryOp::Divide => {
                    if right == 0.0 {
                        crate::execution::note_division_by_zero();
                        return Ok(Value::Null);
                    }
                    left / right
                }
                BinaryOp::IntegerDivide => {
                    if right == 0.0 {
                        crate::execution::note_division_by_zero();
                        return Ok(Value::Null);
                    }
                    (left / right).trunc()
                }
                BinaryOp::Modulo => {
                    if right == 0.0 {
                        crate::execution::note_division_by_zero();
                        return Ok(Value::Null);
                    }
                    left % right
                }
                _ => return Err(ExecError::InvalidExpressionType),
            };
            if value.is_finite() {
                Ok(Value::float64(value))
            } else {
                Err(ExecError::NumericOverflow)
            }
        }
        Some(DataType::UInt64) => {
            // Signed/unsigned mixes evaluate in the unsigned domain, but a
            // NEGATIVE signed operand is a subtraction, not a coercion
            // error: -1 + CAST(1 AS UNSIGNED) is 0 in MySQL, while a
            // negative RESULT is the out-of-range error.
            match (op, left, right) {
                (BinaryOp::Add, Value::UInt64(base), Value::Int64(signed))
                | (BinaryOp::Add, Value::Int64(signed), Value::UInt64(base))
                    if *signed < 0 =>
                {
                    return base
                        .checked_sub(signed.unsigned_abs())
                        .map(Value::UInt64)
                        .ok_or(ExecError::NumericOverflow);
                }
                (BinaryOp::Subtract, Value::UInt64(base), Value::Int64(signed)) if *signed < 0 => {
                    return base
                        .checked_add(signed.unsigned_abs())
                        .map(Value::UInt64)
                        .ok_or(ExecError::NumericOverflow);
                }
                // A remainder takes its sign from the dividend, so a
                // negative divisor divides by its magnitude.
                (BinaryOp::Modulo, Value::UInt64(base), Value::Int64(signed)) if *signed < 0 => {
                    return Ok(Value::UInt64(base % signed.unsigned_abs()));
                }
                _ => {}
            }
            let left = mysql_u64(left)?;
            let right = mysql_u64(right)?;
            let result = match op {
                BinaryOp::Add => left.checked_add(right),
                BinaryOp::Subtract => left.checked_sub(right),
                BinaryOp::Multiply => left.checked_mul(right),
                BinaryOp::IntegerDivide if right != 0 => Some(left / right),
                BinaryOp::Modulo if right != 0 => Some(left % right),
                BinaryOp::Divide if right == 0 => return Ok(divided_by_zero()),
                BinaryOp::IntegerDivide | BinaryOp::Modulo if right == 0 => {
                    return Ok(divided_by_zero());
                }
                _ => None,
            };
            result.map(Value::UInt64).ok_or(ExecError::NumericOverflow)
        }
        Some(DataType::Int64) => {
            // A signed dividend over an unsigned divisor: the remainder of
            // the magnitudes, signed as the dividend. The divisor may be
            // past the signed range, and the remainder never is.
            if let (BinaryOp::Modulo, Value::UInt64(divisor)) = (op, right) {
                let dividend = mysql_i64(left)?;
                if *divisor == 0 {
                    return Ok(divided_by_zero());
                }
                let remainder = i128::from(dividend.unsigned_abs() % divisor);
                let signed = if dividend < 0 { -remainder } else { remainder };
                return i64::try_from(signed)
                    .map(Value::Int64)
                    .map_err(|_| ExecError::NumericOverflow);
            }
            let left = mysql_i64(left)?;
            let right = mysql_i64(right)?;
            let result = match op {
                BinaryOp::Add => left.checked_add(right),
                BinaryOp::Subtract => left.checked_sub(right),
                BinaryOp::Multiply => left.checked_mul(right),
                BinaryOp::IntegerDivide if right != 0 => left.checked_div(right),
                // Nothing remains of a division by -1, the lowest BIGINT's
                // included, whose quotient no BIGINT holds.
                BinaryOp::Modulo if right == -1 => Some(0),
                BinaryOp::Modulo if right != 0 => left.checked_rem(right),
                BinaryOp::Divide if right == 0 => return Ok(divided_by_zero()),
                BinaryOp::IntegerDivide | BinaryOp::Modulo if right == 0 => {
                    return Ok(divided_by_zero());
                }
                _ => None,
            };
            result.map(Value::Int64).ok_or(ExecError::NumericOverflow)
        }
        None => Ok(Value::Null),
        Some(DataType::Boolean | DataType::Utf8 | DataType::Binary) => {
            Err(ExecError::InvalidExpressionType)
        }
        Some(_) => unreachable!("storage_type returns a physical scalar type"),
    }
}

fn cast_numeric(value: &Value, data_type: Option<DataType>) -> Result<Value, ExecError> {
    match data_type.map(DataType::storage_type) {
        Some(DataType::Float64) => Ok(Value::float64(mysql_f64(value)?)),
        Some(DataType::Int64) => Ok(Value::Int64(mysql_i64(value)?)),
        Some(DataType::UInt64) => Ok(Value::UInt64(mysql_u64(value)?)),
        None => Ok(Value::Null),
        Some(DataType::Boolean | DataType::Utf8 | DataType::Binary) => {
            Err(ExecError::InvalidExpressionType)
        }
        Some(_) => unreachable!("storage_type returns a physical scalar type"),
    }
}

// Fallible by contract: every caller treats a truth test as one that can
// refuse, and no value refuses today only because bytes now read as numbers.
#[allow(clippy::unnecessary_wraps)]
pub(crate) fn mysql_truth(value: &Value) -> Result<Option<bool>, ExecError> {
    match value {
        Value::Null => Ok(None),
        Value::Boolean(value) => Ok(Some(*value)),
        Value::Int64(value) => Ok(Some(*value != 0)),
        Value::UInt64(value) => Ok(Some(*value != 0)),
        Value::Float64(value) => Ok(Some(value.get() != 0.0)),
        // An ENUM's truth is its position's and a SET's its member mask's.
        Value::Enum { index, .. } => Ok(Some(*index != 0)),
        Value::Utf8(value) => {
            note_numeric_truncation("DOUBLE", value);
            Ok(Some(parse_mysql_number(value) != 0.0))
        }
        Value::DecimalAverage(average) => {
            let value = &average.label;
            Ok(Some(parse_mysql_number(value) != 0.0))
        }
        Value::Binary(value) => {
            let value = numeric_bytes_text(value);
            Ok(Some(parse_mysql_number(value) != 0.0))
        }
    }
}

/// The text a binary string reads as in a numeric context: its longest valid
/// UTF-8 prefix. `MySQL` reads a number from the leading bytes and stops at the
/// first that cannot continue it, so a byte that is not UTF-8 ends the number
/// the way any other non-digit does - `1.0 * 0xFFFEFF` is 0, not an error.
fn numeric_bytes_text(bytes: &[u8]) -> &str {
    match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => std::str::from_utf8(&bytes[..error.valid_up_to()]).unwrap_or_default(),
    }
}

pub(crate) fn mysql_f64(value: &Value) -> Result<f64, ExecError> {
    match value {
        Value::Boolean(value) => Ok(if *value { 1.0 } else { 0.0 }),
        Value::Int64(value) => value
            .to_string()
            .parse()
            .map_err(|_| ExecError::NumericOverflow),
        Value::UInt64(value) => value
            .to_string()
            .parse()
            .map_err(|_| ExecError::NumericOverflow),
        Value::Float64(value) => Ok(value.get()),
        // An ENUM or SET in a numeric context is its declaration index or
        // member mask, as in MySQL: status = 3 and status + 0 read it.
        #[allow(clippy::cast_precision_loss)] // an ENUM index or SET mask is far below 2^52
        Value::Enum { index, .. } => Ok(*index as f64),
        Value::Utf8(value) => {
            note_numeric_truncation("DOUBLE", value);
            Ok(parse_mysql_number(value))
        }
        Value::DecimalAverage(average) => {
            // Approximate arithmetic reads retained decimal guard digits;
            // only string consumers use the narrower display label.
            Ok(parse_mysql_number(&average.canonical()))
        }
        Value::Binary(value) => {
            let value = numeric_bytes_text(value);
            note_numeric_truncation("DOUBLE", value);
            Ok(parse_mysql_number(value))
        }
        Value::Null => Err(ExecError::InvalidExpressionType),
    }
}

/// The decimals argument of `ROUND`, `TRUNCATE` and `FORMAT`. `MySQL` reads it as a
/// signed 64-bit integer and saturates anything wider - an unsigned value
/// past `i64::MAX`, a `DECIMAL` or `DOUBLE` out of range - rather than refusing;
/// every such value behaves like an extreme one, so it is clamped to a
/// range the callers' arithmetic cannot overflow on.
fn mysql_decimals(value: &Value) -> Result<i64, ExecError> {
    Ok(saturating_argument(value)?.clamp(-100, 100))
}

/// An integer argument read the way `MySQL` reads a count or a position: a
/// value past the signed 64-bit range saturates rather than failing, so
/// `LEFT(s, 18446744073709551616)` is the whole string.
fn saturating_argument(value: &Value) -> Result<i64, ExecError> {
    Ok(match value {
        Value::UInt64(unsigned) => i64::try_from(*unsigned).unwrap_or(i64::MAX),
        // A double becomes an integer by rounding to nearest, ties to even.
        Value::Float64(number) => saturating_i64(number.get().round_ties_even()),
        Value::Utf8(text) | Value::Enum { label: text, .. } => {
            saturating_i64(parse_mysql_number(text))
        }
        Value::DecimalAverage(average) => {
            let text = &average.label;
            saturating_i64(parse_mysql_number(text))
        }
        other => mysql_i64(other)?,
    })
}

fn saturating_i64(number: f64) -> i64 {
    float_to_i64(number).unwrap_or(if number.is_sign_negative() {
        i64::MIN
    } else {
        i64::MAX
    })
}

pub(crate) fn mysql_i64(value: &Value) -> Result<i64, ExecError> {
    match value {
        Value::Boolean(value) => Ok(i64::from(*value)),
        Value::Int64(value) => Ok(*value),
        Value::UInt64(value) => i64::try_from(*value).map_err(|_| ExecError::NumericOverflow),
        Value::Float64(value) => float_to_i64(value.get()),
        Value::Enum { index, .. } => Ok(i64::try_from(*index).unwrap_or(i64::MAX)),
        Value::Utf8(value) => {
            note_numeric_truncation("INTEGER", value);
            exact_integer_prefix(value).map_or_else(
                || float_to_i64(parse_mysql_number(value)),
                |number| i64::try_from(number).map_err(|_| ExecError::NumericOverflow),
            )
        }
        Value::DecimalAverage(average) => {
            let value = &average.label;
            float_to_i64(parse_mysql_number(value))
        }
        // Bytes spell a number the same way characters do, so they take the
        // same exact-integer path. Routed straight through a double, every
        // value above 2^53 lost digits and the ends of the integer range
        // overflowed outright: `CAST(_binary'9223372036854775807' AS SIGNED)`
        // refused its own maximum. Under `SET NAMES binary` every unprefixed
        // literal is binary, so this was ordinary arithmetic, not a corner.
        Value::Binary(value) => {
            let value = numeric_bytes_text(value);
            note_numeric_truncation("INTEGER", value);
            exact_integer_prefix(value).map_or_else(
                || float_to_i64(parse_mysql_number(value)),
                |number| i64::try_from(number).map_err(|_| ExecError::NumericOverflow),
            )
        }
        Value::Null => Err(ExecError::InvalidExpressionType),
    }
}

pub(crate) fn mysql_u64(value: &Value) -> Result<u64, ExecError> {
    match value {
        Value::Boolean(value) => Ok(u64::from(*value)),
        Value::Int64(value) => u64::try_from(*value).map_err(|_| ExecError::NumericOverflow),
        Value::UInt64(value) => Ok(*value),
        Value::Float64(value) => float_to_u64(value.get()),
        Value::Enum { index, .. } => Ok(*index),
        Value::Utf8(value) => {
            note_numeric_truncation("INTEGER", value);
            exact_integer_prefix(value)
                .and_then(|number| u64::try_from(number).ok())
                .map_or_else(|| float_to_u64(parse_mysql_number(value)), Ok)
        }
        Value::DecimalAverage(average) => {
            let value = &average.label;
            float_to_u64(parse_mysql_number(value))
        }
        // As above: bytes read exactly before they read approximately.
        Value::Binary(value) => {
            let value = numeric_bytes_text(value);
            note_numeric_truncation("INTEGER", value);
            exact_integer_prefix(value)
                .and_then(|number| u64::try_from(number).ok())
                .map_or_else(|| float_to_u64(parse_mysql_number(value)), Ok)
        }
        Value::Null => Err(ExecError::InvalidExpressionType),
    }
}

/// The integer a text's leading digits spell, read exactly rather than
/// through a double, which cannot hold every 64-bit integer. A fraction is
/// cut; text with an exponent, or no leading digits, is left to the
/// floating-point reading.
fn exact_integer_prefix(text: &str) -> Option<i128> {
    let text = text.trim_start();
    let (negative, rest) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let mut tail = rest[digits..].bytes();
    let mut next = tail.next();
    if next == Some(b'.') {
        next = tail.find(|byte| !byte.is_ascii_digit());
    }
    if matches!(next, Some(b'e' | b'E')) {
        return None;
    }
    let magnitude = rest[..digits].parse::<i128>().ok()?;
    Some(if negative { -magnitude } else { magnitude })
}

fn float_to_i64(value: f64) -> Result<i64, ExecError> {
    if !value.is_finite() {
        return Err(ExecError::NumericOverflow);
    }
    format!("{:.0}", value.trunc())
        .parse()
        .map_err(|_| ExecError::NumericOverflow)
}

fn float_to_u64(value: f64) -> Result<u64, ExecError> {
    if !value.is_finite() || value < 0.0 {
        return Err(ExecError::NumericOverflow);
    }
    format!("{:.0}", value.trunc())
        .parse()
        .map_err(|_| ExecError::NumericOverflow)
}

/// The number `value` spells from its start, as `MySQL` reads text in a
/// numeric context: leading whitespace skipped, then the longest prefix that
/// continues a number. `None` when no digit begins it.
fn numeric_prefix(value: &str) -> Option<&str> {
    let value = value.trim_start();
    let mut end = 0;
    let mut seen_digit = false;
    let mut seen_decimal = false;
    let mut seen_exponent = false;
    let mut exponent_needs_digit = false;

    for (index, character) in value.char_indices() {
        let accepted = match character {
            '+' | '-' if index == 0 || exponent_needs_digit => true,
            '0'..='9' => {
                seen_digit = true;
                exponent_needs_digit = false;
                true
            }
            '.' if !seen_decimal && !seen_exponent => {
                seen_decimal = true;
                true
            }
            'e' | 'E' if seen_digit && !seen_exponent => {
                seen_exponent = true;
                exponent_needs_digit = true;
                true
            }
            _ => false,
        };
        if !accepted {
            break;
        }
        end = index + character.len_utf8();
    }

    if !seen_digit {
        return None;
    }
    if exponent_needs_digit && let Some(exponent) = value[..end].rfind(['e', 'E']) {
        end = exponent;
    }
    Some(&value[..end])
}

fn parse_mysql_number(value: &str) -> f64 {
    numeric_prefix(value).map_or(0.0, |prefix| prefix.parse().unwrap_or(0.0))
}

/// Records `MySQL`'s warning 1292 when reading `text` as a `kind` number
/// ("DOUBLE", "INTEGER", "DECIMAL") stops before its end. Trailing
/// whitespace, and text that is only whitespace, read whole.
fn note_numeric_truncation(kind: &str, text: &str) {
    let read = numeric_prefix(text).map_or(0, str::len);
    let rest = text.trim_start();
    if !rest[read..].trim_end().is_empty() {
        crate::execution::record_conversion_warning(format!(
            "Truncated incorrect {kind} value: '{text}'"
        ));
    }
}

/// `MySQL`'s out-of-range message for an arithmetic node, computed while
/// the bound expression still names its columns.
fn overflow_message(expr: &pintail_sql::BoundExpr) -> Option<std::sync::Arc<str>> {
    expr.out_of_range_message().map(std::sync::Arc::from)
}

/// A node's own overflow, reported with `MySQL`'s message when it has one.
/// An operand's error has already been named by the operand.
fn out_of_range(error: ExecError, overflow: Option<&std::sync::Arc<str>>) -> ExecError {
    match (error, overflow) {
        (ExecError::NumericOverflow, Some(message)) => ExecError::OutOfRange(message.to_string()),
        (error, _) => error,
    }
}

/// The NULL a division by zero answers, counted as `MySQL`'s warning 1365.
fn divided_by_zero() -> Value {
    crate::execution::note_division_by_zero();
    Value::Null
}

#[cfg(test)]
mod tests {

    #[test]
    fn bytes_that_are_not_utf8_end_a_number_rather_than_fail_it() {
        let bytes = |raw: &[u8]| Value::Binary(raw.to_vec());
        assert_eq!(
            super::mysql_f64(&bytes(&[0xFF, 0xFE, 0xFF]))
                .unwrap()
                .to_bits(),
            0.0_f64.to_bits()
        );
        assert_eq!(
            super::mysql_f64(&bytes(b"12\xFF3")).unwrap().to_bits(),
            12.0_f64.to_bits()
        );
        assert_eq!(super::mysql_i64(&bytes(b"-7\xCA")).unwrap(), -7);
        assert_eq!(super::mysql_u64(&bytes(&[0xFB])).unwrap(), 0);
    }
    /// A disjunction and an integer `IN` list answer as packed masks.
    ///
    /// Both used to decline, and a filter mask that declines costs more
    /// than the row path it falls back to: the scan's block skipping
    /// counts the round as unproductive, and one fully unproductive
    /// prefetch turns skipping off for the rest of the scan. Every
    /// disjunction the temporal rewrite emits - `<>`, `NOT IN`, `NOT
    /// BETWEEN`, and `IN`, which becomes an OR of day ranges - landed
    /// there.
    #[test]
    fn a_disjunction_and_an_integer_list_answer_as_masks() {
        use crate::array::ValidityMask;
        use crate::batch::{RecordBatch, TypedValues};
        use pintail_sql::{BinaryOp, ScalarFunction};
        use pintail_types::{DataType, Value};

        let column = crate::ColumnVector::from_typed(
            DataType::Int64,
            TypedValues::Int64(vec![1, 2, 3, 4, 5, 0]),
            ValidityMask::from_bools(&[true, true, true, true, true, false]),
        );
        let batch = RecordBatch::new(6, vec![column]).expect("batch");
        let literal = |value: i64| super::CompiledExpr::Literal(Value::Int64(value));
        let compare = |op, value: i64| super::CompiledExpr::Binary {
            op,
            left: Box::new(super::CompiledExpr::Column(0)),
            right: Box::new(literal(value)),
            data_type: Some(DataType::Boolean),
            collation: Collation::default(),
            overflow: None,
        };
        let selected = |expression: &super::CompiledExpr| -> Vec<usize> {
            expression
                .evaluate_filter_mask(&batch)
                .expect("no error")
                .expect("the packed mask must answer")
                .selected_rows()
                .collect()
        };
        // `x < 2 OR x > 4`: the union of the two, and the NULL row drops
        // from both, as `WHERE` drops a NULL answer.
        let disjunction = super::CompiledExpr::Binary {
            op: BinaryOp::Or,
            left: Box::new(compare(BinaryOp::Less, 2)),
            right: Box::new(compare(BinaryOp::Greater, 4)),
            data_type: Some(DataType::Boolean),
            collation: Collation::default(),
            overflow: None,
        };
        assert_eq!(selected(&disjunction), [0, 4]);
        let list = |negated| super::CompiledExpr::Scalar {
            function: ScalarFunction::InList { negated },
            argument_types: vec![None; 3],
            args: vec![super::CompiledExpr::Column(0), literal(2), literal(5)],
            literal_regex: None,
            session_zone: None,
            variables: None,
            data_type: Some(DataType::Boolean),
            collation: Collation::default(),
            overflow: None,
        };
        assert_eq!(selected(&list(false)), [1, 4]);
        // NOT IN keeps the rest, and still drops the NULL row: `NULL NOT
        // IN (2, 5)` is NULL, not TRUE.
        assert_eq!(selected(&list(true)), [0, 2, 3]);
    }

    /// Every part of an expression is sized once or twice, however deep it
    /// is in others, and both ways of asking give the same text.
    #[test]
    fn a_nested_call_is_sized_in_one_walk() {
        use super::{CompiledExpr, SIZED};
        use crate::batch::RecordBatch;
        use crate::collation::Collation;
        use pintail_sql::ScalarFunction as F;
        use pintail_types::{DataType, Value};

        type Part = fn() -> CompiledExpr;
        const LEVELS: usize = 300;
        let text = || CompiledExpr::Literal(Value::Utf8("ab".to_owned()));
        let number = || CompiledExpr::Literal(Value::Int64(3));
        let call = |function: F, args: Vec<CompiledExpr>| CompiledExpr::Scalar {
            function,
            argument_types: vec![None; args.len()],
            args,
            literal_regex: None,
            session_zone: None,
            variables: None,
            data_type: Some(DataType::Utf8),
            collation: Collation::default(),
            overflow: None,
        };
        let batch = RecordBatch::new(1, Vec::new()).expect("batch");
        // Each function with what stands beside the nested argument.
        let others: &[(F, &[Part])] = &[
            (F::Concat, &[text]),
            (F::ConcatWs, &[text, text]),
            (F::Coalesce, &[text]),
            (F::Elt, &[text, text]),
            (F::Lpad, &[number, text]),
            (F::Rpad, &[number, text]),
            (F::Repeat, &[number]),
            (F::Insert, &[number, number, text]),
            (F::Replace, &[text, text]),
            (F::RegexpReplace, &[text, text]),
            (F::NullIf, &[text]),
            (F::DateFormat, &[text]),
            (F::Lower, &[]),
            (F::Hex, &[]),
            (F::JsonArray, &[text]),
            (F::JsonMergePatch, &[text]),
            (F::Locate, &[text]),
            (F::Instr, &[text]),
            (F::If, &[text, text]),
        ];
        for (function, beside) in others {
            for place in 0..=beside.len() {
                let mut nested = text();
                for _ in 0..LEVELS {
                    let mut args = beside.iter().map(|other| other()).collect::<Vec<_>>();
                    args.insert(place, nested);
                    nested = call(*function, args);
                }
                let parts = 1 + LEVELS * (beside.len() + 1);
                SIZED.set(0);
                let (held, longest) = nested.upper_bounds(&batch, 0);
                let both = SIZED.replace(0);
                assert_eq!(longest, nested.string_value_upper_bound(&batch, 0));
                let one = SIZED.get();
                assert!(
                    held >= longest || function == &F::Coalesce,
                    "{function:?} {held}"
                );
                assert!(
                    both <= 2 * parts && one <= 2 * parts,
                    "{function:?} at {place}: {both} and {one} for {parts} parts"
                );
            }
        }
    }

    /// The bounds of a chain of `If`, which one walk gives, are those of
    /// asking every part for its own, also where one is in a condition or
    /// in an answer.
    #[test]
    fn a_chain_of_conditions_is_sized_in_one_walk() {
        use super::CompiledExpr;
        use crate::batch::RecordBatch;
        use crate::collation::Collation;
        use pintail_sql::ScalarFunction;
        use pintail_types::{DataType, Value};

        let text = |length: usize| CompiledExpr::Literal(Value::Utf8("x".repeat(length)));
        let choose = |parts: [CompiledExpr; 3]| CompiledExpr::Scalar {
            function: ScalarFunction::If,
            argument_types: vec![None; 3],
            args: parts.into(),
            literal_regex: None,
            session_zone: None,
            variables: None,
            data_type: Some(DataType::Utf8),
            collation: Collation::default(),
            overflow: None,
        };
        let batch = RecordBatch::new(1, Vec::new()).expect("batch");
        let apart = |parts: &[CompiledExpr; 3]| {
            let texts = parts
                .each_ref()
                .map(|part| part.string_value_upper_bound(&batch, 0));
            let held = parts
                .each_ref()
                .map(|part| part.allocation_upper_bound(&batch, 0));
            let answer = texts[1].max(texts[2]);
            let values = 3 * (size_of::<Value>() + size_of::<String>());
            let held = held.iter().sum::<usize>() + texts.iter().sum::<usize>() + values + answer;
            (held, answer)
        };
        let mut chain = text(3);
        for step in 0..12 {
            let inner = [text(step), text(40 - 3 * step), text(7)];
            let parts = match step % 3 {
                0 => [text(1), text(step * 5), chain],
                1 => [choose(inner), text(step), chain],
                _ => [text(2), choose(inner), chain],
            };
            let expected = apart(&parts);
            chain = choose(parts);
            assert_eq!(chain.if_upper_bounds(&batch, 0), expected, "{step}");
            assert_eq!(
                chain.allocation_upper_bound(&batch, 0),
                expected.0,
                "{step}"
            );
            assert_eq!(
                chain.string_value_upper_bound(&batch, 0),
                expected.1,
                "{step}"
            );
        }
    }

    /// A temporal `IN` list answers as a mask.
    ///
    /// The binder rewrites each member into the column's canonical
    /// spelling before this sees it, so a member parses to the instant it
    /// names. A member that is not canonical for the column, or a NULL in
    /// the list, declines to the row path rather than guessing.
    #[test]
    fn a_temporal_list_answers_as_a_mask() {
        use crate::array::ValidityMask;
        use crate::batch::{RecordBatch, TypedValues};
        use pintail_sql::ScalarFunction;
        use pintail_types::{DataType, Value};

        let day = |text: &str| crate::batch::parse_datetime_micros(text).expect("datetime");
        let units = vec![
            day("2024-01-15 10:00:00"),
            day("2025-01-01 00:00:00"),
            day("2024-06-30 00:00:00"),
            0,
        ];
        let column = crate::ColumnVector::from_typed(
            DataType::DateTime64 { fsp: 0 },
            TypedValues::Temporal {
                units,
                text: crate::batch::LazyText::datetime(0),
            },
            ValidityMask::from_bools(&[true, true, true, false]),
        );
        let batch = RecordBatch::new(4, vec![column]).expect("batch");
        let member = |text: &str| super::CompiledExpr::Literal(Value::Utf8(text.to_owned()));
        let list = |negated, members: Vec<super::CompiledExpr>| {
            let mut args = vec![super::CompiledExpr::Column(0)];
            args.extend(members);
            super::CompiledExpr::Scalar {
                function: ScalarFunction::InList { negated },
                argument_types: vec![None; args.len()],
                args,
                literal_regex: None,
                session_zone: None,
                variables: None,
                data_type: Some(DataType::Boolean),
                collation: Collation::default(),
                overflow: None,
            }
        };
        let selected = |expression: &super::CompiledExpr| -> Vec<usize> {
            expression
                .evaluate_filter_mask(&batch)
                .expect("no error")
                .expect("the mask must answer")
                .selected_rows()
                .collect()
        };
        let members = vec![member("2024-01-15 10:00:00"), member("2025-01-01 00:00:00")];
        assert_eq!(selected(&list(false, members.clone())), [0, 1]);
        // NOT IN keeps the rest and still drops the NULL row: `NULL NOT IN
        // (...)` is NULL, not TRUE.
        assert_eq!(selected(&list(true, members)), [2]);
        // A spelling that is not the column's canonical width declines, as
        // the single comparison does.
        assert!(
            list(false, vec![member("2025-01-01")])
                .evaluate_filter_mask(&batch)
                .expect("no error")
                .is_none()
        );
        // A NULL member declines too.
        assert!(
            list(false, vec![super::CompiledExpr::Literal(Value::Null)])
                .evaluate_filter_mask(&batch)
                .expect("no error")
                .is_none()
        );
    }

    #[test]
    fn time_comparisons_order_by_duration_not_by_bytes() {
        use crate::array::{StrColumn, ValidityMask};
        use crate::batch::TypedValues;
        use pintail_sql::BinaryOp;
        use pintail_types::{DataType, Value};
        let mut column = StrColumn::default();
        for text in [
            "100:00:00",
            "20:00:00",
            "-01:00:00",
            "-02:00:00",
            "00:00:00",
        ] {
            column.push(text.as_bytes());
        }
        let typed = TypedValues::Utf8(column);
        let validity = ValidityMask::all_valid(5);
        let kernel = |op, literal: &str| {
            super::typed_comparison_mask(
                &typed,
                &validity,
                DataType::Time64 { fsp: 0 },
                op,
                &Value::Utf8(literal.to_owned()),
                Collation::default(),
            )
            .map(|mask| mask.selected_rows().collect::<Vec<_>>())
        };
        // Three-digit hours sort above two-digit ones.
        assert_eq!(kernel(BinaryOp::Greater, "20:00:00"), Some(vec![0]));
        // A larger negative duration is the smaller time.
        assert_eq!(kernel(BinaryOp::Less, "-01:00:00"), Some(vec![3]));
        assert_eq!(kernel(BinaryOp::Equal, "-02:00:00"), Some(vec![3]));
        // A literal outside the canonical spelling is the row path's.
        assert_eq!(kernel(BinaryOp::Equal, "1 12"), None);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn packed_comparisons_cross_the_sign_boundary_without_leaving_the_kernel() {
        use crate::array::ValidityMask;
        use crate::batch::TypedValues;
        use pintail_sql::BinaryOp;
        use pintail_types::{DataType, Value};
        let selected = |mask: Option<crate::batch::SelectionMask>| -> Vec<usize> {
            mask.expect("the packed kernel must answer")
                .selected_rows()
                .collect()
        };
        let unsigned = TypedValues::UInt64(vec![0, 1, 5, u64::MAX]);
        let validity = ValidityMask::all_valid(4);
        let kernel = |typed: &TypedValues, op, literal: &Value, logical| {
            super::typed_comparison_mask(
                typed,
                &validity,
                logical,
                op,
                literal,
                Collation::default(),
            )
        };
        // A signed literal in range compares as the column's own type.
        assert_eq!(
            selected(kernel(
                &unsigned,
                BinaryOp::GreaterOrEqual,
                &Value::Int64(1),
                DataType::UInt64
            )),
            [1, 2, 3]
        );
        assert_eq!(
            selected(kernel(
                &unsigned,
                BinaryOp::Equal,
                &Value::Int64(5),
                DataType::UInt64
            )),
            [2]
        );
        // A negative literal is below every unsigned value.
        assert_eq!(
            selected(kernel(
                &unsigned,
                BinaryOp::Greater,
                &Value::Int64(-1),
                DataType::UInt64
            )),
            [0, 1, 2, 3]
        );
        assert_eq!(
            selected(kernel(
                &unsigned,
                BinaryOp::LessOrEqual,
                &Value::Int64(-1),
                DataType::UInt64
            )),
            [] as [usize; 0]
        );
        assert_eq!(
            selected(kernel(
                &unsigned,
                BinaryOp::Equal,
                &Value::Int64(-1),
                DataType::UInt64
            )),
            [] as [usize; 0]
        );
        assert_eq!(
            selected(kernel(
                &unsigned,
                BinaryOp::NotEqual,
                &Value::Int64(-1),
                DataType::UInt64
            )),
            [0, 1, 2, 3]
        );
        // The reverse: a literal past i64::MAX is above every signed value.
        let signed = TypedValues::Int64(vec![-3, 0, 7]);
        let validity = ValidityMask::all_valid(3);
        let kernel = |typed: &TypedValues, op, literal: &Value, logical| {
            super::typed_comparison_mask(
                typed,
                &validity,
                logical,
                op,
                literal,
                Collation::default(),
            )
        };
        assert_eq!(
            selected(kernel(
                &signed,
                BinaryOp::Less,
                &Value::UInt64(u64::MAX),
                DataType::Int64
            )),
            [0, 1, 2]
        );
        assert_eq!(
            selected(kernel(
                &signed,
                BinaryOp::Greater,
                &Value::UInt64(u64::MAX),
                DataType::Int64
            )),
            [] as [usize; 0]
        );
        assert_eq!(
            selected(kernel(
                &signed,
                BinaryOp::GreaterOrEqual,
                &Value::UInt64(0),
                DataType::Int64
            )),
            [1, 2]
        );
        // NULLs stay unselected either way.
        let validity = ValidityMask::from_bools(&[true, false, true]);
        let kernel = |typed: &TypedValues, op, literal: &Value, logical| {
            super::typed_comparison_mask(
                typed,
                &validity,
                logical,
                op,
                literal,
                Collation::default(),
            )
        };
        assert_eq!(
            selected(kernel(
                &signed,
                BinaryOp::NotEqual,
                &Value::UInt64(u64::MAX),
                DataType::Int64
            )),
            [0, 2]
        );
    }

    use crate::collation::Collation;
    // Expression behavior is exercised through physical operator tests. Keep
    // the MySQL numeric-prefix parser covered directly because its edge cases
    // do not require a catalog.
    use std::cmp::Ordering;

    use pintail_sql::{BinaryOp, DatePart, ScalarFunction};
    use pintail_types::{DataType, Value};

    use super::temporal::{date_part, mysql_date_format};
    use super::{CompiledExpr, compare_mysql, parse_mysql_number};

    /// The directives that used to be forwarded to chrono, where the same
    /// letters mean something else. Every expectation here is `MySQL` 8.4
    /// behaviour for a Thursday; before the rewrite `%W` returned `09`, `%D`
    /// returned `02/29/24` and `%v` returned `29-Feb-2024`, all without an
    /// error.
    #[test]
    fn date_format_directives_mean_what_mysql_says() {
        let value = chrono::NaiveDate::from_ymd_opt(2024, 2, 29)
            .expect("leap day")
            .and_hms_opt(12, 34, 56)
            .expect("time");
        for (format, expected) in [
            ("%W", "Thursday"),
            ("%a", "Thu"),
            ("%D", "29th"),
            ("%w", "4"),
            ("%M", "February"),
            ("%b", "Feb"),
            ("%j", "060"),
            ("%U", "08"),
            ("%u", "09"),
            ("%V", "08"),
            ("%v", "09"),
            ("%X", "2024"),
            ("%x", "2024"),
            ("%Y", "2024"),
            ("%y", "24"),
            ("%T", "12:34:56"),
            ("%r", "12:34:56 PM"),
            ("%p", "PM"),
            ("%c", "2"),
            ("%e", "29"),
            ("%d", "29"),
            ("%m", "02"),
            ("%H", "12"),
            ("%k", "12"),
            ("%i", "34"),
            ("%s", "56"),
            ("%Y-%m-%d %H:%i:%s", "2024-02-29 12:34:56"),
        ] {
            assert_eq!(
                mysql_date_format(value, format),
                expected,
                "DATE_FORMAT(…, '{format}')"
            );
        }
    }

    /// Midnight and noon are where a 12-hour clock goes wrong, and the
    /// ordinal suffix has three exceptions that a last-digit rule misses.
    #[test]
    fn date_format_handles_the_clock_and_suffix_edges() {
        let midnight = chrono::NaiveDate::from_ymd_opt(2024, 1, 11)
            .expect("date")
            .and_hms_opt(0, 5, 0)
            .expect("time");
        assert_eq!(
            mysql_date_format(midnight, "%h %l %p %k %H"),
            "12 12 AM 0 00"
        );
        // 11th/12th/13th are "th" despite ending in 1, 2, 3.
        for (day, expected) in [
            (1, "1st"),
            (2, "2nd"),
            (3, "3rd"),
            (4, "4th"),
            (11, "11th"),
            (12, "12th"),
            (13, "13th"),
            (21, "21st"),
            (22, "22nd"),
            (23, "23rd"),
            (31, "31st"),
        ] {
            let value = chrono::NaiveDate::from_ymd_opt(2024, 1, day)
                .expect("date")
                .and_hms_opt(0, 0, 0)
                .expect("time");
            assert_eq!(mysql_date_format(value, "%D"), expected);
        }
    }

    /// Boundary semantics the oracle corpus measured on `MySQL` 8.4.
    #[test]
    fn boundary_string_time_and_json_semantics_match_mysql() {
        use pintail_types::{DataType, Value};
        let text = |function, args: Vec<Value>| {
            super::evaluate_eager_scalar(function, &args, Some(DataType::Utf8)).expect("evaluate")
        };
        let bytes = |function, args: Vec<Value>| {
            super::evaluate_eager_scalar(function, &args, Some(DataType::Binary)).expect("evaluate")
        };
        let utf8 = |text: &str| Value::Utf8(text.to_owned());
        // A negative start reaching past the first character selects nothing.
        assert_eq!(
            text(
                ScalarFunction::Substring,
                vec![utf8("abc"), Value::Int64(-3)]
            ),
            utf8("abc")
        );
        assert_eq!(
            text(
                ScalarFunction::Substring,
                vec![utf8("abc"), Value::Int64(-4)]
            ),
            utf8("")
        );
        // Padding with nothing is an empty string, not NULL; truncation still applies.
        assert_eq!(
            text(
                ScalarFunction::Lpad,
                vec![utf8("abc"), Value::Int64(5), utf8("")]
            ),
            utf8("")
        );
        assert_eq!(
            text(
                ScalarFunction::Lpad,
                vec![utf8("abc"), Value::Int64(2), utf8("")]
            ),
            utf8("ab")
        );
        // Binary strings count bytes and keep them.
        assert_eq!(
            bytes(
                ScalarFunction::Substring,
                vec![Value::Binary(vec![0xff, 0xfe, 0x61]), Value::Int64(-2)]
            ),
            Value::Binary(vec![0xfe, 0x61])
        );
        assert_eq!(
            bytes(
                ScalarFunction::Trim,
                vec![Value::Binary(vec![b' ', 0xff, b' '])]
            ),
            Value::Binary(vec![0xff])
        );
        assert_eq!(
            bytes(
                ScalarFunction::ConcatWs,
                vec![utf8(":"), Value::Binary(vec![0xff]), utf8("end")]
            ),
            Value::Binary(vec![0xff, b':', b'e', b'n', b'd'])
        );
        assert_eq!(
            bytes(
                ScalarFunction::Rpad,
                vec![Value::Binary(vec![0xff]), Value::Int64(3), utf8("x")]
            ),
            Value::Binary(vec![0xff, b'x', b'x'])
        );
        // A TIME read as a number, and the TIME range clamp.
        assert_eq!(
            super::time_as_number(&utf8("-838:59:59.000000")),
            utf8("-8385959.000000")
        );
        assert_eq!(
            super::time_as_number(&utf8("-00:00:00.000001")),
            utf8("-0.000001")
        );
        assert_eq!(
            super::render_time_micros(-(3_020_399 * 1_000_000 + 1), 6),
            "-838:59:59.000000"
        );
        // JSON_TYPE names a non-negative integer past 2^32 - 1 unsigned.
        assert_eq!(
            text(ScalarFunction::JsonType, vec![utf8("4294967295")]),
            utf8("INTEGER")
        );
        assert_eq!(
            text(ScalarFunction::JsonType, vec![utf8("4294967296")]),
            utf8("UNSIGNED INTEGER")
        );
        // An ENUM in a numeric context is its declaration index.
        let shipped = Value::Enum {
            index: 3,
            label: "shipped".to_owned(),
        };
        assert_eq!(super::mysql_u64(&shipped).expect("index"), 3);
    }

    /// A wildcard LIKE whose retries are the product of its operands'
    /// lengths stops inside the match when its statement is cancelled; the
    /// same match uncancelled, and a short one cancelled, still answer.
    #[test]
    fn a_long_like_match_stops_when_its_statement_is_cancelled() {
        use pintail_types::{DataType, Value};
        let like = ScalarFunction::Like {
            negated: false,
            escape: None,
        };
        let long = vec![
            Value::Utf8("a".repeat(4096)),
            Value::Utf8(format!("%{}b", "a".repeat(2048))),
        ];
        let short = vec![Value::Utf8("abc".into()), Value::Utf8("%c".into())];
        let call =
            |args: &[Value]| super::evaluate_eager_scalar(like, args, Some(DataType::Boolean));
        assert_eq!(call(&long).expect("answers"), Value::Boolean(false));
        let cancelled = crate::ExecutionCancellation::new();
        cancelled.cancel();
        crate::with_execution_cancellation(cancelled, || {
            assert!(matches!(call(&long), Err(crate::ExecError::QueryCancelled)));
            assert_eq!(call(&short).expect("answers"), Value::Boolean(true));
        });
        // A statement past its deadline stops the same way, as a timeout.
        let late = crate::ExecutionCancellation::new();
        late.limit_to(std::time::Instant::now());
        crate::with_execution_cancellation(late, || {
            assert!(matches!(call(&long), Err(crate::ExecError::QueryTimedOut)));
        });
        // JSON_SEARCH matches every string of its document with LIKE.
        let search = |args: &[Value]| {
            super::evaluate_eager_scalar(ScalarFunction::JsonSearch, args, Some(DataType::Json))
        };
        let document = format!(
            "[{}]",
            vec![format!("\"{}\"", "a".repeat(4096)); 4].join(",")
        );
        let args = vec![
            Value::Utf8(document),
            Value::Utf8("all".into()),
            Value::Utf8(format!("%{}b", "a".repeat(2048))),
        ];
        assert_eq!(search(&args).expect("answers"), Value::Null);
        let cancelled = crate::ExecutionCancellation::new();
        cancelled.cancel();
        crate::with_execution_cancellation(cancelled, || {
            assert!(matches!(
                search(&args),
                Err(crate::ExecError::QueryCancelled)
            ));
        });
    }

    /// A deadline set on the handle a tracker is made under reaches the
    /// loops that ask the thread, before and after it passes.
    #[test]
    fn a_tracker_deadline_reaches_the_thread_handle() {
        let handle = crate::ExecutionCancellation::new();
        crate::with_execution_cancellation(handle, || {
            let later = std::time::Instant::now() + std::time::Duration::from_secs(3600);
            let _tracker = crate::MemoryTracker::with_deadline(1 << 20, Some(later));
            assert!(crate::execution::execution_interrupted().is_ok());
            let _tracker =
                crate::MemoryTracker::with_deadline(1 << 20, Some(std::time::Instant::now()));
            assert!(matches!(
                crate::execution::execution_interrupted(),
                Err(crate::ExecError::QueryTimedOut)
            ));
        });
        assert!(crate::execution::execution_interrupted().is_ok());
    }

    /// Three divergences measured against `MySQL` 8.4 and now repaired.
    #[test]
    #[allow(clippy::too_many_lines)] // a flat list of measured cases reads best whole
    fn repaired_divergences_match_mysql() {
        use pintail_types::{DataType, Value};
        let call = |function, args: Vec<Value>| {
            super::evaluate_eager_scalar(function, &args, Some(DataType::Utf8)).expect("evaluate")
        };
        // TRIM removes the space character only, not the tab.
        println!(
            "probe trim space = {:?}",
            call(ScalarFunction::Trim, vec![Value::Utf8("  a  ".into())])
        );
        assert_eq!(
            call(ScalarFunction::Trim, vec![Value::Utf8("\t".into())]),
            Value::Utf8("\t".into())
        );
        assert_eq!(
            call(ScalarFunction::Trim, vec![Value::Utf8("  a  ".into())]),
            Value::Utf8("a".into())
        );
        assert_eq!(
            call(ScalarFunction::Trim, vec![Value::Utf8("\ta ".into())]),
            Value::Utf8("\ta".into())
        );
        // TO_BASE64 wraps every 76 characters: 58 bytes -> 81 characters.
        let Value::Utf8(encoded) =
            call(ScalarFunction::ToBase64, vec![Value::Utf8("a".repeat(58))])
        else {
            panic!("expected text");
        };
        assert_eq!(encoded.chars().count(), 81);
        assert!(encoded.contains('\n'));
        // CONV must range-check before abs(): i64::MIN has no positive
        // counterpart, so abs() on it overflows.
        assert_eq!(
            super::conv_base("1", i64::MIN, 10),
            None,
            "CONV with an i64::MIN base"
        );
        assert_eq!(super::conv_base("1", 10, i64::MIN), None);
        assert_eq!(super::conv_base("ff", 16, 10), Some("255".to_owned()));
        // An overlong source saturates rather than wrapping to zero.
        assert_eq!(
            super::conv_base("10000000000000000", 16, 10),
            Some("18446744073709551615".to_owned())
        );
        // MAKETIME keeps a fractional second.
        assert_eq!(
            call(
                ScalarFunction::MakeTime,
                vec![
                    Value::Int64(12),
                    Value::Int64(15),
                    Value::Utf8("30.5".into())
                ]
            ),
            Value::Utf8("12:15:30.5".into())
        );
        // A binary operand is compared byte-exact: LOWER/UPPER leave it
        // alone and INSTR/LOCATE stop folding case.
        assert_eq!(
            call(ScalarFunction::Lower, vec![Value::Binary(b"ABC".to_vec())]),
            Value::Binary(b"ABC".to_vec())
        );
        assert_eq!(
            call(ScalarFunction::Upper, vec![Value::Binary(b"abc".to_vec())]),
            Value::Binary(b"abc".to_vec())
        );
        assert_eq!(
            call(
                ScalarFunction::Instr,
                vec![Value::Binary(b"A".to_vec()), Value::Utf8("a".into())]
            ),
            Value::Utf8("0".into())
        );
        assert_eq!(
            call(
                ScalarFunction::Locate,
                vec![Value::Utf8("a".into()), Value::Binary(b"A".to_vec())]
            ),
            Value::Utf8("0".into())
        );
        // Text operands keep the case-insensitive default.
        assert_eq!(
            call(
                ScalarFunction::Instr,
                vec![Value::Utf8("A".into()), Value::Utf8("a".into())]
            ),
            Value::Utf8("1".into())
        );
        assert_eq!(
            call(
                ScalarFunction::Instr,
                vec![Value::Utf8("CAFÉ".into()), Value::Utf8("cafe".into())]
            ),
            Value::Utf8("0".into())
        );
        assert_eq!(
            call(
                ScalarFunction::Like {
                    negated: false,
                    escape: None,
                },
                vec![Value::Utf8("Chloé".into()), Value::Utf8("CHLO_".into())]
            ),
            Value::Utf8("1".into())
        );
        assert_eq!(
            call(
                ScalarFunction::Like {
                    negated: false,
                    escape: None,
                },
                vec![Value::Utf8("straße".into()), Value::Utf8("stra_e".into())]
            ),
            Value::Utf8("1".into()),
            "LIKE underscore consumes one source character before collation expansion"
        );
        // POSIX classes follow ICU's Unicode definitions, not ASCII.
        assert_eq!(
            call(
                ScalarFunction::RegexpLike { negated: false },
                vec![
                    Value::Utf8("\u{e9}".into()),
                    Value::Utf8("[[:alpha:]]".into())
                ]
            ),
            Value::Utf8("1".into())
        );
        assert_eq!(
            call(
                ScalarFunction::RegexpLike { negated: false },
                vec![Value::Utf8("a".into()), Value::Utf8("[[:alpha:]]".into())]
            ),
            Value::Utf8("1".into())
        );
        assert_eq!(
            call(
                ScalarFunction::RegexpLike { negated: false },
                vec![Value::Utf8("1".into()), Value::Utf8("[[:alpha:]]".into())]
            ),
            Value::Utf8("0".into())
        );
        // SEC_TO_TIME keeps the argument's fraction.
        assert_eq!(
            call(ScalarFunction::SecToTime, vec![Value::Utf8("1.5".into())]),
            Value::Utf8("00:00:01.5".into())
        );
        assert_eq!(
            call(ScalarFunction::SecToTime, vec![Value::Int64(1)]),
            Value::Utf8("00:00:01".into())
        );
    }

    #[test]
    fn json_constructors_emit_decimals_as_scaled_numbers() {
        use pintail_types::{DataType, Value};

        // Measured against MySQL 8.4: JSON_OBJECT('d', CAST('10.50' AS
        // DECIMAL(12,2))) is {"d": 10.50} — a number keeping its scale, not
        // 10.5 and not the string "10.50".
        let object = super::evaluate_eager_scalar_typed(
            ScalarFunction::JsonObject,
            &[Value::Utf8("d".to_owned()), Value::Utf8("10.50".to_owned())],
            &[
                Some(DataType::Utf8),
                Some(DataType::Decimal {
                    precision: 12,
                    scale: 2,
                }),
            ],
            None,
            Some(DataType::Json),
            Collation::default(),
        )
        .expect("JSON_OBJECT evaluates");
        assert_eq!(object, Value::Utf8(r#"{"d": 10.50}"#.to_owned()));

        // Equal-looking VARCHAR must still quote, or JSON identity is lost.
        let text = super::evaluate_eager_scalar_typed(
            ScalarFunction::JsonObject,
            &[Value::Utf8("d".to_owned()), Value::Utf8("10.50".to_owned())],
            &[Some(DataType::Utf8), Some(DataType::Utf8)],
            None,
            Some(DataType::Json),
            Collation::default(),
        )
        .expect("JSON_OBJECT evaluates");
        assert_eq!(text, Value::Utf8(r#"{"d": "10.50"}"#.to_owned()));
    }

    #[test]
    fn a_float_column_past_the_integer_range_reads_as_the_lowest_integer() {
        use pintail_types::{DataType, Value};

        // Measured against MySQL 8.4 over a FLOAT and a DOUBLE column
        // holding 1e30 and -1e30: the FLOAT is the lowest hour either way.
        let hours = |value: f64, column: DataType| {
            super::evaluate_eager_scalar_typed(
                ScalarFunction::MakeTime,
                &[Value::float64(value), Value::Int64(0), Value::Int64(0)],
                &[Some(column), Some(DataType::Int64), Some(DataType::Int64)],
                None,
                Some(DataType::Time64 { fsp: 0 }),
                Collation::default(),
            )
            .expect("MAKETIME evaluates")
        };
        assert_eq!(
            hours(1e30, DataType::Float32),
            Value::Utf8("-838:59:59".into())
        );
        assert_eq!(
            hours(-1e30, DataType::Float32),
            Value::Utf8("-838:59:59".into())
        );
        assert_eq!(
            hours(1e30, DataType::Float64),
            Value::Utf8("838:59:59".into())
        );
        assert_eq!(
            hours(-1e30, DataType::Float64),
            Value::Utf8("-838:59:59".into())
        );
        assert_eq!(
            hours(2.5, DataType::Float32),
            Value::Utf8("02:00:00".into())
        );
    }

    #[test]
    fn md5_matches_mysql_known_vectors() {
        use pintail_types::{DataType, Value};

        let digest = |value| {
            super::evaluate_eager_scalar(ScalarFunction::Md5, &[value], Some(DataType::Utf8))
                .expect("MD5 evaluates")
        };
        assert_eq!(
            digest(Value::Utf8(String::new())),
            Value::Utf8("d41d8cd98f00b204e9800998ecf8427e".to_owned())
        );
        assert_eq!(
            digest(Value::Utf8("abc".to_owned())),
            Value::Utf8("900150983cd24fb0d6963f7d28e17f72".to_owned())
        );
        assert_eq!(digest(Value::Null), Value::Null);
    }

    #[test]
    fn json_extract_and_regexp_like_honor_optional_arguments() {
        use pintail_types::{DataType, Value};

        let json = super::evaluate_eager_scalar(
            ScalarFunction::JsonExtract { unquote: false },
            &[
                Value::Utf8(r#"{"a":1,"b":"x"}"#.to_owned()),
                Value::Utf8("$.a".to_owned()),
                Value::Utf8("$.b".to_owned()),
            ],
            Some(DataType::Utf8),
        )
        .expect("multi-path JSON_EXTRACT evaluates");
        assert_eq!(json, Value::Utf8(r#"[1, "x"]"#.to_owned()));

        let regexp = |text: &str, pattern: &str, match_type: &str| {
            super::evaluate_eager_scalar(
                ScalarFunction::RegexpLike { negated: false },
                &[
                    Value::Utf8(text.to_owned()),
                    Value::Utf8(pattern.to_owned()),
                    Value::Utf8(match_type.to_owned()),
                ],
                Some(DataType::Boolean),
            )
            .expect("REGEXP_LIKE evaluates")
        };
        assert_eq!(regexp("Abc", "abc", "c"), Value::Boolean(false));
        assert_eq!(regexp("Abc", "abc", "ci"), Value::Boolean(true));
        assert_eq!(regexp("a\nb", "^b$", "m"), Value::Boolean(true));
        assert_eq!(regexp("a\nb", "a.b", "n"), Value::Boolean(true));
        assert_eq!(regexp("a\rb", "^b$", "m"), Value::Boolean(true));
        assert_eq!(regexp("a\rb", "^b$", "mu"), Value::Boolean(false));
        assert!(
            super::evaluate_eager_scalar(
                ScalarFunction::RegexpLike { negated: false },
                &[
                    Value::Utf8("abc".to_owned()),
                    Value::Utf8("abc".to_owned()),
                    Value::Utf8("x".to_owned()),
                ],
                Some(DataType::Boolean),
            )
            .is_err()
        );
    }

    #[test]
    fn regex_patterns_have_a_hard_input_limit() {
        let oversized = "a".repeat(super::MAX_REGEX_PATTERN_BYTES + 1);
        assert!(matches!(
            super::compiled_regex(&oversized),
            Err(super::ExecError::InvalidExpressionType)
        ));
        // What the automaton cannot write compiles for the other matcher;
        // what neither reads is refused.
        assert!(super::compiled_regex("(?=a)").is_ok(), "lookahead compiles");
        assert!(
            super::compiled_regex(r"(a)\1").is_ok(),
            "backreferences compile"
        );
        assert!(
            super::compiled_regex(r"(?=a)\X").is_err(),
            "a grapheme cluster rejects"
        );
    }

    /// Hostile arguments must return or error, never abort the process.
    ///
    /// Three defects this session were invisible to a value-comparison
    /// suite because they were bad ARGUMENTS rather than wrong answers:
    /// `UNHEX` sliced a multibyte string mid-character, `CONV` called `abs()` on
    /// `i64::MIN`, and `NTILE` walked 2^64 buckets. This sweeps the scalar
    /// surface with the argument shapes that produced them.
    ///
    /// Each function is exercised only at an arity its binder accepts —
    /// calling one with too few arguments proves nothing, because the
    /// binder rejects that before evaluation ever runs.
    #[test]
    fn integer_rounding_preserves_values_beyond_floating_point_precision() {
        for function in [
            ScalarFunction::Round { decimal: false },
            ScalarFunction::Ceil { decimal: false },
            ScalarFunction::Floor { decimal: false },
        ] {
            for value in [Value::Int64(i64::MAX), Value::UInt64(u64::MAX)] {
                assert_eq!(
                    super::evaluate_eager_scalar(
                        function,
                        std::slice::from_ref(&value),
                        value.data_type()
                    )
                    .unwrap(),
                    value
                );
            }
        }
        assert_eq!(
            super::evaluate_eager_scalar(
                ScalarFunction::Round { decimal: false },
                &[Value::Int64(-125), Value::Int64(-1)],
                Some(DataType::Int64)
            )
            .unwrap(),
            Value::Int64(-130)
        );
    }

    #[test]
    fn hostile_arguments_never_abort_the_process() {
        use pintail_types::{DataType, Value};
        let hostile = [
            Value::Utf8(String::new()),
            Value::Utf8("\u{e9}a".into()),
            Value::Utf8("\u{1f600}\u{1f600}".into()),
            Value::Utf8("-".into()),
            Value::Utf8(".".into()),
            Value::Utf8("1e999".into()),
            Value::Int64(i64::MIN),
            Value::Int64(i64::MAX),
            Value::Int64(-1),
            Value::UInt64(u64::MAX),
            Value::float64(f64::NAN),
            Value::float64(f64::INFINITY),
            Value::Binary(vec![0xFF, 0xFE]),
        ];
        // (function, arity the binder accepts)
        let surface = [
            (ScalarFunction::SubstringIndex, 3),
            (ScalarFunction::RegexpLike { negated: false }, 3),
            (ScalarFunction::JsonExtract { unquote: false }, 3),
            (ScalarFunction::Conv, 3),
            (ScalarFunction::MakeTime, 3),
            (ScalarFunction::Lpad, 3),
            (ScalarFunction::Rpad, 3),
            (ScalarFunction::Substring, 3),
            (ScalarFunction::Left, 2),
            (ScalarFunction::Right, 2),
            (ScalarFunction::Repeat, 2),
            (ScalarFunction::Locate, 2),
            (ScalarFunction::Instr, 2),
            (ScalarFunction::LogBase, 2),
            (ScalarFunction::Power, 2),
            (ScalarFunction::Round { decimal: false }, 2),
            (ScalarFunction::Truncate { decimal: false }, 2),
            (ScalarFunction::DateFormat, 2),
            (ScalarFunction::StrToDate, 2),
            (ScalarFunction::JsonLength, 2),
            (ScalarFunction::JsonKeys, 2),
            (ScalarFunction::JsonContains, 2),
            (ScalarFunction::Unhex, 1),
            (ScalarFunction::Hex, 1),
            (ScalarFunction::Md5, 1),
            (ScalarFunction::FromBase64, 1),
            (ScalarFunction::ToBase64, 1),
            (ScalarFunction::SecToTime, 1),
            (ScalarFunction::JsonValid, 1),
            (ScalarFunction::JsonType, 1),
            (ScalarFunction::Ceil { decimal: false }, 1),
            (ScalarFunction::Abs { decimal: false }, 1),
            (ScalarFunction::Space, 1),
            (ScalarFunction::Reverse, 1),
        ];
        for (function, arity) in surface {
            for first in &hostile {
                for second in &hostile {
                    let args: Vec<Value> = (0..arity)
                        .map(|position| {
                            if position == 0 {
                                first.clone()
                            } else {
                                second.clone()
                            }
                        })
                        .collect();
                    let outcome = std::panic::catch_unwind(|| {
                        super::evaluate_eager_scalar(function, &args, Some(DataType::Utf8))
                    });
                    assert!(outcome.is_ok(), "{function:?} aborted on {args:?}");
                }
            }
        }
    }

    /// A multibyte argument used to panic here: the odd-length pad made the
    /// fixed two-byte slice land inside a character. Reachable from any
    /// client query, so it is a crash rather than a wrong answer.
    #[test]
    fn unhex_returns_null_for_non_hex_instead_of_panicking() {
        assert_eq!(super::unhex("ff"), Some(vec![0xFF]));
        assert_eq!(super::unhex("FF"), Some(vec![0xFF]));
        // Odd length left-pads with a zero nibble, matching MySQL.
        assert_eq!(super::unhex("aab"), Some(vec![0x0A, 0xAB]));
        assert_eq!(super::unhex(""), Some(Vec::new()));
        // The panic cases.
        assert_eq!(super::unhex("\u{e9}a"), None);
        assert_eq!(super::unhex("\u{e9}"), None);
        assert_eq!(super::unhex("a\u{e9}"), None);
        assert_eq!(super::unhex("\u{4e16}\u{754c}"), None);
        // Ordinary non-hex text.
        assert_eq!(super::unhex("zz"), None);
        assert_eq!(super::unhex("g"), None);
    }

    /// `MySQL` copies an unrecognized directive's bare character to the output
    /// rather than raising — so this one deliberately does not error.
    #[test]
    fn date_format_copies_unknown_directives_like_mysql() {
        let value = chrono::NaiveDate::from_ymd_opt(2024, 2, 29)
            .expect("date")
            .and_hms_opt(1, 2, 3)
            .expect("time");
        assert_eq!(mysql_date_format(value, "%q"), "q");
        assert_eq!(mysql_date_format(value, "100%%"), "100%");
        assert_eq!(mysql_date_format(value, "a%"), "a%");
        assert_eq!(mysql_date_format(value, "no directives"), "no directives");
    }

    /// A date in the first days of January can belong to the previous year's
    /// last week, which is the whole reason the week helper returns a year.
    #[test]
    fn date_format_week_year_rolls_back_across_january() {
        // 2021-01-01 was a Friday, so under the Monday-first four-day rule it
        // falls in the final week of 2020.
        let value = chrono::NaiveDate::from_ymd_opt(2021, 1, 1)
            .expect("date")
            .and_hms_opt(0, 0, 0)
            .expect("time");
        assert_eq!(mysql_date_format(value, "%x-%v"), "2020-53");
        assert_eq!(mysql_date_format(value, "%u"), "00");
    }

    #[test]
    fn date_format_counts_zero_parts_from_mysql_day_numbers() {
        // Answers read from MySQL 8.4 for stored dates with zero parts.
        let format = |date: &str, pattern: &str| {
            let calendar = super::temporal::stored_calendar(date).expect("fields");
            super::temporal::mysql_date_format_calendar(
                calendar,
                pattern,
                crate::calendar_locale::locale(0),
            )
        };
        // 2024-02-00 is January 31st for every counted directive.
        assert_eq!(
            format("2024-02-00", "%x-%v %a").as_deref(),
            Some("2024-05 Wed")
        );
        assert_eq!(
            format("2024-02-00", "%Y|%a|%j").as_deref(),
            Some("2024|Wed|031")
        );
        assert_eq!(
            format("2024-02-00", "%D %e %c %b").as_deref(),
            Some("0th 0 2 Feb")
        );
        // A zero month counts back into the year before, and the unsigned
        // day difference MySQL keeps prints as it does.
        assert_eq!(
            format("2024-00-15", "%Y|%a|%j").as_deref(),
            Some("2024|Fri|-16")
        );
        assert_eq!(
            format("2024-00-15", "%U|%u|%V|%v|%X|%x|%w|%W").as_deref(),
            Some("613566754|613566755|613566754|01|2024|2025|5|Friday")
        );
        assert_eq!(
            format("2023-01-00", "%U|%u|%V|%v|%X|%x|%j").as_deref(),
            Some("52|00|52|52|2022|2022|000")
        );
        assert_eq!(
            format("0001-00-00", "%Y|%a|%j|%x-%v|%X-%V|%U|%u").as_deref(),
            Some("0001|Thu|-31|0002-01|0001-613566752|613566752|613566753")
        );
        assert_eq!(
            format("0000-01-00", "%Y-%m-%d|%a|%j").as_deref(),
            Some("0000-01-00|Sat|000")
        );
        assert_eq!(
            format("0000-01-03", "%U|%u|%V|%v|%X|%x|%j").as_deref(),
            Some("01|01|01|01|0000|0000|003")
        );
        // Fields print as stored, a zero date included; a month name of a
        // zero month and a weekday of a zero year and month are NULL.
        assert_eq!(
            format("0000-00-00 00:00:00", "%Y-%m-%d %T").as_deref(),
            Some("0000-00-00 00:00:00")
        );
        assert_eq!(format("2024-00-15", "%M"), None);
        assert_eq!(format("0000-00-05", "%a"), None);
        assert_eq!(
            format("2024-02-00 23:59:59.999", "%f").as_deref(),
            Some("999000")
        );
    }

    #[test]
    fn week_modes_match_mysql_mode_inventory() {
        let value = chrono::NaiveDate::from_ymd_opt(2008, 2, 20)
            .expect("date")
            .and_hms_opt(0, 0, 0)
            .expect("time");
        let weeks = (0..=7)
            .map(|mode| date_part(value, DatePart::WeekMode(mode)))
            .collect::<Vec<_>>();
        assert_eq!(weeks, [7, 8, 7, 8, 8, 7, 8, 7]);
    }

    use crate::{ColumnVector, RecordBatch};

    #[test]
    fn parses_mysql_numeric_prefixes() {
        assert!((parse_mysql_number("  -12.5xyz") - -12.5).abs() < f64::EPSILON);
        assert!((parse_mysql_number("1.25e2 trailing") - 125.0).abs() < f64::EPSILON);
        assert!(parse_mysql_number("not a number").abs() < f64::EPSILON);
        assert!((parse_mysql_number("1e") - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn compares_mixed_bigints_without_float_precision_loss() {
        assert_eq!(
            compare_mysql(
                &Value::UInt64(9_007_199_254_740_993),
                &Value::Int64(9_007_199_254_740_992),
                Collation::default(),
            ),
            Ok(Ordering::Greater)
        );
        assert_eq!(
            compare_mysql(&Value::Int64(-1), &Value::UInt64(0), Collation::default()),
            Ok(Ordering::Less)
        );
    }

    #[test]
    fn evaluates_direct_comparison_and_between_predicates() {
        let batch = RecordBatch::new(
            3,
            vec![
                ColumnVector::new(
                    DataType::Utf8,
                    vec![
                        Value::Utf8("2023-06-01".to_owned()),
                        Value::Utf8("2024-01-01".to_owned()),
                        Value::Null,
                    ],
                )
                .expect("date values"),
            ],
        )
        .expect("date batch");
        let comparison = CompiledExpr::Binary {
            op: BinaryOp::Less,
            left: Box::new(CompiledExpr::Column(0)),
            right: Box::new(CompiledExpr::Literal(Value::Utf8("2024-01-01".to_owned()))),
            data_type: Some(DataType::Boolean),
            collation: Collation::default(),
            overflow: None,
        };
        let between = CompiledExpr::Scalar {
            function: ScalarFunction::Between { negated: false },
            args: vec![
                CompiledExpr::Column(0),
                CompiledExpr::Literal(Value::Utf8("2023-01-01".to_owned())),
                CompiledExpr::Literal(Value::Utf8("2023-12-31".to_owned())),
            ],
            data_type: Some(DataType::Boolean),
            argument_types: vec![
                Some(DataType::Date32),
                Some(DataType::Utf8),
                Some(DataType::Utf8),
            ],
            literal_regex: None,
            session_zone: None,
            variables: None,
            collation: Collation::default(),
            overflow: None,
        };

        assert_eq!(
            comparison.evaluate_predicate_direct(&batch, 0),
            Ok(Some(true))
        );
        assert_eq!(
            comparison.evaluate_predicate_direct(&batch, 1),
            Ok(Some(false))
        );
        assert_eq!(
            comparison.evaluate_predicate_direct(&batch, 2),
            Ok(Some(false))
        );
        assert_eq!(between.evaluate_predicate_direct(&batch, 0), Ok(Some(true)));
        assert_eq!(
            between.evaluate_predicate_direct(&batch, 1),
            Ok(Some(false))
        );
    }

    #[test]
    fn converts_time_zones_by_name_and_offset() {
        let convert = super::convert_tz;
        assert_eq!(
            convert("2026-03-08 06:30:00", "+00:00", "+05:30").as_deref(),
            Some("2026-03-08 12:00:00")
        );
        assert_eq!(
            convert("2026-01-15 12:00:00", "UTC", "Asia/Kolkata").as_deref(),
            Some("2026-01-15 17:30:00")
        );
        // Case-insensitive zone names, like MySQL.
        assert_eq!(
            convert("2026-01-15 12:00:00", "utc", "asia/kolkata").as_deref(),
            Some("2026-01-15 17:30:00")
        );
        // DST: July New York is UTC-4, January is UTC-5.
        assert_eq!(
            convert("2026-07-04 18:00:00", "America/New_York", "UTC").as_deref(),
            Some("2026-07-04 22:00:00")
        );
        assert_eq!(
            convert("2026-01-04 18:00:00", "America/New_York", "UTC").as_deref(),
            Some("2026-01-04 23:00:00")
        );
        // Fractional seconds keep the input's digit count.
        assert_eq!(
            convert("2026-06-15 10:00:00.250", "+00:00", "+02:00").as_deref(),
            Some("2026-06-15 12:00:00.250")
        );
        assert_eq!(convert("2026-06-15 10:00:00", "Bad/Zone", "UTC"), None);
        assert_eq!(convert("not a datetime", "+00:00", "+01:00"), None);
        assert_eq!(convert("2026-06-15 10:00:00", "+15:00", "+00:00"), None);
    }

    #[test]
    fn a_malformed_json_path_names_mysqls_character_position() {
        // Positions MySQL 8.4 reports for the same paths.
        for (path, position) in [
            ("$[", 2),
            ("abc", 1),
            ("$.", 2),
            ("$..a", 2),
            ("$[a]", 2),
            ("$.a[", 4),
            ("$**", 3),
            ("", 0),
            ("$ x", 2),
            ("$.a.b[1", 7),
        ] {
            assert!(
                matches!(
                    super::json_path_steps(path),
                    Err(super::ExecError::InvalidJsonPath { position: at }) if at == position
                ),
                "{path}"
            );
        }
        assert!(super::json_path_steps("$.a[0].b").is_ok());
        assert!(super::json_path_steps("$**.b").is_ok());
    }

    #[test]
    fn a_path_of_several_targets_and_a_bad_replacement_name_mysqls_errors() {
        use crate::execution::RegexError;
        use pintail_sql::ScalarFunction;
        use pintail_types::Value;
        let text = |value: &str| Value::Utf8(value.to_owned());
        // 3149 where one target is taken; a NULL document is NULL first.
        for (function, document, path) in [
            (ScalarFunction::JsonKeys, r#"{"a":{"b":1}}"#, "$.*"),
            (ScalarFunction::JsonKeys, r#"[{"a":1}]"#, "$[0 to 1]"),
            (ScalarFunction::JsonKeys, r#"{"a":{"b":1}}"#, "$**.a"),
        ] {
            assert_eq!(
                super::evaluate_eager_scalar(function, &[text(document), text(path)], None),
                Err(super::ExecError::JsonPathWildcard),
                "{document} {path}"
            );
        }
        for path in ["$.*", "$[*]", "$[0 to 1]", "$**.a"] {
            assert_eq!(
                super::evaluate_eager_scalar(
                    ScalarFunction::JsonContains,
                    &[text(r#"{"a":[1,2]}"#), text("1"), text(path)],
                    None
                ),
                Err(super::ExecError::JsonPathWildcard),
                "{path}"
            );
        }
        // 3686 for a numbered group the pattern lacks, 3887 for a `$` that
        // names no group; with nothing to replace neither is reached.
        let replace = |subject: &str, pattern: &str, replacement: &str| {
            super::evaluate_eager_scalar(
                ScalarFunction::RegexpReplace,
                &[text(subject), text(pattern), text(replacement)],
                None,
            )
        };
        for (pattern, replacement, error) in [
            ("b", "$1", RegexError::IndexOutOfBounds),
            ("(b)", "$2", RegexError::IndexOutOfBounds),
            ("b", "$", RegexError::InvalidCaptureGroupName),
            ("b", "$x", RegexError::InvalidCaptureGroupName),
            ("(b)", "$1$", RegexError::InvalidCaptureGroupName),
            ("(b)", "${1}", RegexError::InvalidCaptureGroupName),
            ("(?<n>b)", "${m}", RegexError::InvalidCaptureGroupName),
            ("(b)", "${", RegexError::InvalidCaptureGroupName),
        ] {
            assert_eq!(
                replace("abc", pattern, replacement),
                Err(super::ExecError::Regex(error)),
                "{pattern} {replacement}"
            );
        }
        assert!(replace("abc", "x", "$").is_ok());
        assert!(replace("abc", "(b)", "[$1]").is_ok());
        assert!(replace("abc", "(b)", "$10").is_ok());
    }

    #[test]
    fn calendar_values_keep_zero_and_partial_dates_through_conversion() {
        use pintail_types::{DataType, Value};
        let text = |value: &str| Value::Utf8(value.to_owned());
        let datetime = |fsp| Some(DataType::DateTime64 { fsp });
        // The answer of a COALESCE or IF over calendar columns.
        for (stored, target, expected) in [
            (
                "0000-00-00 00:00:00",
                datetime(6),
                "0000-00-00 00:00:00.000000",
            ),
            ("2024-00-15 10:00:00", datetime(0), "2024-00-15 10:00:00"),
            (
                "2024-02-30 10:00:00.250",
                datetime(3),
                "2024-02-30 10:00:00.250",
            ),
            ("0000-00-00", Some(DataType::Date32), "0000-00-00"),
        ] {
            assert_eq!(
                super::cast_scalar(&text(stored), target).expect("conversion"),
                text(expected),
                "{stored}"
            );
        }
        // An explicit CAST of a DATETIME keeps its zero under NO_ZERO_DATE;
        // the same CAST of a TIMESTAMP column (policy bit 4) does not.
        let zero = text("0000-00-00 00:00:00");
        let source = [Some(DataType::DateTime64 { fsp: 0 })];
        let cast = |policy: u64| {
            super::typed_calendar_cast(
                &[zero.clone(), Value::UInt64(policy)],
                &source,
                DataType::DateTime64 { fsp: 0 },
            )
        };
        assert_eq!(cast(0b0_0011), Some(zero.clone()));
        assert_eq!(cast(0b1_0011), Some(Value::Null));
        assert_eq!(cast(0b1_0000), Some(zero.clone()));
        assert_eq!(
            super::typed_calendar_cast(
                &[zero, Value::UInt64(0b1_0011)],
                &[Some(DataType::Utf8)],
                DataType::DateTime64 { fsp: 0 },
            ),
            None,
            "text is parsed under the mode elsewhere"
        );
    }

    #[test]
    fn the_copy_check_rewrites_only_what_the_mode_rejects() {
        use pintail_types::{DataType, Value};
        let text = |value: &str| Value::Utf8(value.to_owned());
        let copy = |stored: &str, policy: u64, target| {
            super::copied_calendar(&text(stored), policy | 0b10_0000, target)
        };
        let datetime = DataType::DateTime64 { fsp: 3 };
        // A day past its month's end, unless invalid dates are allowed.
        assert_eq!(
            copy("2024-02-30 10:00:00.500", 0, datetime),
            text("0000-00-00 00:00:00.000")
        );
        assert_eq!(
            copy("2024-02-30 10:00:00.500", 0b100, datetime),
            text("2024-02-30 10:00:00.500")
        );
        // A zero month or day only under NO_ZERO_IN_DATE; the zero date and
        // the year zero always stay.
        assert_eq!(copy("2024-00-15", 0, DataType::Date32), text("2024-00-15"));
        assert_eq!(
            copy("2024-00-15", 0b10, DataType::Date32),
            text("0000-00-00")
        );
        assert_eq!(
            copy("0000-00-00", 0b10, DataType::Date32),
            text("0000-00-00")
        );
        assert_eq!(
            copy("0000-01-01", 0b10, DataType::Date32),
            text("0000-01-01")
        );
        assert_eq!(
            copy("2024-02-29", 0b10, DataType::Date32),
            text("2024-02-29")
        );
    }

    #[test]
    fn canonical_temporal_text_takes_the_fast_path_only_when_exact() {
        assert_eq!(
            super::canonical_temporal("2024-02-29"),
            Some(("2024-02-29", None))
        );
        assert_eq!(
            super::canonical_temporal("2024-02-29 23:59:59.5"),
            Some(("2024-02-29", Some("23:59:59.5")))
        );
        for general in [
            "2023-02-29",
            "2024-13-01",
            "0000-01-01",
            "2024-01-01 24:00:00",
            "2024-01-01T10:00:00",
            "2024-01-01 10:00:00.1234567",
            "2024-1-01",
        ] {
            assert_eq!(super::canonical_temporal(general), None, "{general}");
        }
        assert_eq!(
            super::canonical_datetime_at("2024-01-15", 6).as_deref(),
            Some("2024-01-15 00:00:00.000000")
        );
        assert_eq!(
            super::canonical_datetime_at("2024-01-15 10:00:00.5", 6).as_deref(),
            Some("2024-01-15 10:00:00.500000")
        );
        assert_eq!(
            super::canonical_datetime_at("2024-01-15 10:00:00", 0).as_deref(),
            Some("2024-01-15 10:00:00")
        );
        // Rounding a fraction away is the general path's.
        assert_eq!(
            super::canonical_datetime_at("2024-01-15 10:00:00.123456", 3),
            None
        );
        assert_eq!(
            super::whole_second_time_number("-100:00:00"),
            Some(-1_000_000)
        );
        assert_eq!(
            super::whole_second_time_number("838:59:59"),
            Some(8_385_959)
        );
        assert_eq!(
            super::whole_second_time_number("12:30:05.000000"),
            Some(123_005)
        );
        assert_eq!(super::whole_second_time_number("12:30:05.5"), None);
        assert_eq!(super::whole_second_time_number("12:30"), None);
        assert_eq!(super::whole_second_time_number("839:00:00"), None);
    }
}

#[cfg(test)]
mod session_zone_tests;
