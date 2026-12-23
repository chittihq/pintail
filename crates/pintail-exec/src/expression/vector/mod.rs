//! Compiled expressions evaluated a batch at a time over packed columns.
//!
//! Row-at-a-time evaluation turns every input cell into a [`Value`] and a
//! temporal or decimal one into text, parses that text back, and formats
//! its answer as text again: per row, per expression. Here an expression
//! whose every node has a kernel is evaluated once per batch over the
//! packed units the scan already produced, and answers with a packed column
//! whose text is derived only when something reads it as text.
//!
//! A kernel answers exactly what row evaluation would, or declines: given
//! an input shape, a declared type or a result it does not mirror - text
//! kept as written, a year outside what canonical text can spell - it
//! returns `None` and the caller evaluates the batch row by row. A row that
//! would raise an error declines the batch too, so the error the statement
//! reports is the one row evaluation raises, at the row it reaches first.
//! Rows the batch's selection excludes are computed but never decline it.
//!
//! What evaluation does besides answering - `MySQL`'s warnings - is held as
//! [`Effects`] and recorded only once the whole expression has answered, so
//! a batch declined part way leaves nothing behind for row evaluation to
//! record a second time.

use std::borrow::Cow;

use pintail_sql::{BinaryOp, ScalarFunction};
use pintail_types::{DataType, Value};

use super::CompiledExpr;
use crate::batch::{ColumnVector, RecordBatch};

mod compare;
mod conditional;
#[cfg(test)]
mod differential;
mod functions;
mod numeric;
mod temporal;
mod text;
mod time;

/// Warnings a batch's evaluation raised, for the selected rows only.
pub(super) struct Effects {
    divisions_by_zero: u64,
    conversions: Option<Box<(Vec<crate::execution::ConversionWarning>, u64)>>,
    /// Whether a function without a kernel of its own may still be answered
    /// by the adapter that evaluates it over the batch's selected rows.
    ///
    /// A projection takes that trade: the adapter reads the same rows the
    /// row path would and saves the rest of the expression from going row
    /// by row. A filter does not. It already has a row path of its own, so
    /// an adapted answer costs a column built for every row on top of the
    /// per-row evaluation it was meant to replace - measured at 102 ms
    /// against 155 ms for `DATE(placed_at) IN (placed_at, '2025-02-28')`
    /// over 130,000 rows.
    adapter: bool,
    /// Decimal lanes already computed over this batch, when the caller
    /// evaluates several expressions over it and lends them.
    shared: Option<SharedLanes>,
}

/// Decimal subtrees one batch's evaluation computed, by the subtree, so
/// that several expressions over the batch sharing one compute it once:
/// `price * (1 - discount)` and `price * (1 - discount) * (1 + tax)` in
/// one projection. Only subtrees of columns, constants and exact decimal
/// `+`, `-` and `*` are kept, whose answer depends on nothing but the
/// batch: no function, so nothing volatile and nothing that warns.
/// Belongs to one batch; a new batch needs a new one.
#[derive(Default)]
pub(crate) struct SharedLanes {
    /// The batch the lanes are over. Held only to compare: a kernel that
    /// evaluates a part of its expression over a batch of its own must not
    /// be handed lanes of this one.
    batch: Option<*const RecordBatch>,
    /// Subtrees that occur more than once, with each one's lane once it
    /// has been computed.
    lanes: Vec<(CompiledExpr, Option<numeric::Lane>)>,
}

impl SharedLanes {
    /// What `expressions` over `batch` can share, or `None` when no
    /// subtree occurs twice among them.
    pub(crate) fn of<'expr>(
        batch: &RecordBatch,
        expressions: impl IntoIterator<Item = &'expr CompiledExpr>,
    ) -> Option<Self> {
        let mut seen = Vec::new();
        for expression in expressions {
            numeric::shareable_subtrees(expression, &mut seen);
        }
        let mut lanes: Vec<(CompiledExpr, Option<numeric::Lane>)> = Vec::new();
        for (index, subtree) in seen.iter().enumerate() {
            if seen[..index].contains(subtree) && !lanes.iter().any(|(kept, _)| kept == *subtree) {
                lanes.push(((*subtree).clone(), None));
            }
        }
        (!lanes.is_empty()).then(|| Self {
            batch: Some(std::ptr::from_ref(batch)),
            lanes,
        })
    }
}

impl Default for Effects {
    fn default() -> Self {
        Self {
            divisions_by_zero: 0,
            conversions: None,
            adapter: true,
            shared: None,
        }
    }
}

impl Effects {
    /// Notes a division by zero answered with NULL at `row`, when row
    /// evaluation would have read that row.
    fn division_by_zero(&mut self, batch: &RecordBatch, row: usize) {
        if batch.selection().is_selected(row) {
            self.divisions_by_zero = self.divisions_by_zero.saturating_add(1);
        }
    }

    fn record(self) {
        crate::execution::note_divisions_by_zero(self.divisions_by_zero);
        if let Some(warnings) = self.conversions {
            crate::execution::replay_conversion_warnings(warnings.0, warnings.1);
        }
    }

    /// Adds one selected row's captured diagnostics, preserving row order
    /// and the total while retaining only the statement's first messages.
    fn conversions(&mut self, warnings: &(Vec<crate::execution::ConversionWarning>, u64)) {
        if warnings.1 == 0 {
            return;
        }
        let pending = self.conversions.get_or_insert_with(Box::default);
        let remaining = 1024_usize.saturating_sub(pending.0.len());
        pending.0.extend(warnings.0.iter().take(remaining).cloned());
        pending.1 = pending.1.saturating_add(warnings.1);
    }

    /// Whether a function with no packed kernel may be read row by row.
    pub(super) const fn adapts(&self) -> bool {
        self.adapter
    }

    /// Whether the evaluation raised nothing to report.
    const fn quiet(&self) -> bool {
        self.divisions_by_zero == 0 && self.conversions.is_none()
    }
}

impl CompiledExpr {
    /// The expression evaluated over every row of `batch` as one column of
    /// `data_type`, when every node has a kernel; `None` sends the caller
    /// to row-at-a-time evaluation.
    pub(crate) fn evaluate_column(
        &self,
        batch: &RecordBatch,
        data_type: Option<DataType>,
    ) -> Option<ColumnVector> {
        // A declined vector attempt must not leave assignments behind before
        // the row path retries the same expression.
        if self.has_variable_effects() {
            return None;
        }
        let mut effects = Effects::default();
        let column = kernel(self, batch, data_type, &mut effects)?;
        effects.record();
        Some(column)
    }

    /// [`Self::evaluate_column`] for one of several expressions evaluated
    /// over the same `batch`, which take the decimal subtrees they share
    /// from `shared` rather than computing each again.
    pub(crate) fn evaluate_column_sharing(
        &self,
        batch: &RecordBatch,
        data_type: Option<DataType>,
        shared: &mut SharedLanes,
    ) -> Option<ColumnVector> {
        if self.has_variable_effects() {
            return None;
        }
        let mut effects = Effects {
            shared: Some(std::mem::take(shared)),
            ..Effects::default()
        };
        let column = kernel(self, batch, data_type, &mut effects);
        if let Some(lanes) = effects.shared.take() {
            *shared = lanes;
        }
        let column = column?;
        effects.record();
        Some(column)
    }

    /// `self op literal` as a mask where `self` reads a source `TIMESTAMP`
    /// column in the session's zone (see
    /// [`temporal::session_comparison_mask`]); `None` for anything else.
    pub(crate) fn session_comparison_mask(
        &self,
        batch: &RecordBatch,
        op: pintail_sql::BinaryOp,
        literal: &Value,
    ) -> Option<crate::SelectionMask> {
        temporal::session_comparison_mask(batch, self, op, literal)
    }

    /// Whether this reads a source `TIMESTAMP` in a named session zone: the
    /// reason reported when a key over one has no packed column.
    pub(crate) fn reads_named_session_zone(&self) -> bool {
        temporal::reads_named_session_zone(self)
    }

    /// [`Self::evaluate_column`] for a pass that decides only which rows to
    /// read, and whose rows another pass evaluates again.
    ///
    /// Two differences follow from that. A function with no packed kernel
    /// declines rather than being read row by row, because those rows are
    /// read again by the operator that keeps them. And what the evaluation
    /// raises is dropped, because that operator records it: counting it
    /// here would report one row's warning twice.
    pub(crate) fn evaluate_vector_column_quietly(
        &self,
        batch: &RecordBatch,
        data_type: Option<DataType>,
    ) -> Option<ColumnVector> {
        // A declined vector attempt must not leave assignments behind before
        // the row path retries the same expression.
        if self.has_variable_effects() {
            return None;
        }
        let mut effects = Effects {
            adapter: false,
            ..Effects::default()
        };
        // A kernel that reads rows through a scalar helper records that
        // helper's warnings on this thread, not in `effects`; holding them
        // apart keeps a pool thread's diagnostics clean and declines the
        // batch the same way.
        let column = crate::execution::without_new_warnings(|| {
            kernel(self, batch, data_type, &mut effects)
        })??;
        // A row this pass skips is a row the operator above never reads, so
        // a warning raised here would never be reported at all. A batch
        // that raised one is left to that operator whole.
        effects.quiet().then_some(column)
    }

    /// [`Self::evaluate_vector_column_quietly`] for one of several
    /// expressions evaluated over the same `batch`, sharing the decimal
    /// subtrees they hold through `shared`. A shared lane raises nothing,
    /// so sharing never changes whether a batch is quiet.
    pub(crate) fn evaluate_vector_column_quietly_sharing(
        &self,
        batch: &RecordBatch,
        data_type: Option<DataType>,
        shared: &mut SharedLanes,
    ) -> Option<ColumnVector> {
        if self.has_variable_effects() {
            return None;
        }
        let mut effects = Effects {
            adapter: false,
            shared: Some(std::mem::take(shared)),
            ..Effects::default()
        };
        let column =
            crate::execution::without_new_warnings(|| kernel(self, batch, data_type, &mut effects));
        if let Some(lanes) = effects.shared.take() {
            *shared = lanes;
        }
        let column = column??;
        effects.quiet().then_some(column)
    }
}

#[allow(clippy::too_many_lines)] // One arm per expression shape.
fn kernel(
    expr: &CompiledExpr,
    batch: &RecordBatch,
    data_type: Option<DataType>,
    effects: &mut Effects,
) -> Option<ColumnVector> {
    match expr {
        CompiledExpr::Column(index) => batch
            .column(*index)
            .filter(|column| data_type.is_none_or(|declared| declared == column.data_type()))
            .cloned(),
        CompiledExpr::IsNull { expr, negated } => {
            compare::is_null_column(batch, expr, *negated, data_type, effects)
        }
        CompiledExpr::TupleKey(components) => {
            if data_type.is_some_and(|declared| declared != DataType::Utf8) {
                return None;
            }
            attempt(effects, |effects| {
                super::tuple_key::column(batch, components, |component, declared| {
                    kernel(component, batch, declared, effects)
                })
            })
        }
        CompiledExpr::Unary {
            op,
            expr: argument,
            data_type: own,
            ..
        } => functions::unary_column(batch, *op, argument, *own, data_type, effects),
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
        } => compare::comparison_column(batch, *op, left, right, *collation, data_type, effects),
        CompiledExpr::Binary {
            op: op @ (BinaryOp::And | BinaryOp::Or | BinaryOp::Xor),
            left,
            right,
            ..
        } => compare::logic_column(batch, *op, left, right, data_type, effects),
        CompiledExpr::Binary {
            op: BinaryOp::Add | BinaryOp::Subtract | BinaryOp::Multiply | BinaryOp::Divide,
            data_type: Some(DataType::Decimal { .. }),
            ..
        } => numeric::decimal_chain_column(expr, batch, data_type, effects),
        CompiledExpr::Binary {
            op: op @ (BinaryOp::Add | BinaryOp::Subtract | BinaryOp::Multiply),
            left,
            right,
            data_type: Some(DataType::Int64),
            ..
        } => attempt(effects, |effects| {
            compare::comparison_sign_column(batch, *op, left, right, data_type, effects)
        })
        .or_else(|| numeric::integer_column(batch, *op, left, right, data_type, effects)),
        CompiledExpr::Scalar {
            function:
                function @ (ScalarFunction::If | ScalarFunction::Coalesce | ScalarFunction::NullIf),
            args,
            argument_types,
            data_type: own,
            collation,
            ..
        } => {
            // The answer takes the node's own type, as row evaluation's does.
            if data_type.is_some_and(|declared| Some(declared) != *own) {
                return None;
            }
            match function {
                ScalarFunction::If => conditional::if_column(batch, args, *own, effects),
                ScalarFunction::Coalesce => {
                    conditional::coalesce_column(batch, args, *own, effects)
                }
                _ => conditional::null_if_column(
                    batch,
                    args,
                    argument_types,
                    *own,
                    *collation,
                    effects,
                ),
            }
        }
        CompiledExpr::Scalar {
            function,
            args,
            argument_types,
            literal_regex,
            session_zone,
            data_type: own,
            collation,
            ..
        } => attempt(effects, |effects| {
            specific_scalar(batch, *function, args, data_type, effects)
        })
        .or_else(|| {
            // The answer takes the node's own type, as row evaluation's does.
            if data_type.is_some_and(|declared| Some(declared) != *own) {
                return None;
            }
            let call = functions::Call {
                function: *function,
                args,
                argument_types,
                literal_regex: literal_regex.as_ref(),
                session_zone: *session_zone,
                data_type: *own,
                collation: *collation,
            };
            functions::scalar_column(batch, &call, effects)
        }),
        _ => None,
    }
}

/// A kernel that may decline after reading part of its expression: what
/// the part recorded is taken back, so whatever answers instead records it
/// once.
fn attempt(
    effects: &mut Effects,
    kernel: impl FnOnce(&mut Effects) -> Option<ColumnVector>,
) -> Option<ColumnVector> {
    let before = effects.divisions_by_zero;
    let conversions = effects
        .conversions
        .as_ref()
        .map(|warnings| (warnings.0.len(), warnings.1));
    let column = kernel(effects);
    if column.is_none() {
        effects.divisions_by_zero = before;
        match (conversions, effects.conversions.as_mut()) {
            (Some((length, count)), Some(warnings)) => {
                warnings.0.truncate(length);
                warnings.1 = count;
            }
            (None, _) => effects.conversions = None,
            _ => {}
        }
    }
    column
}

/// The kernels written for one function.
fn specific_scalar(
    batch: &RecordBatch,
    function: ScalarFunction,
    args: &[CompiledExpr],
    data_type: Option<DataType>,
    effects: &mut Effects,
) -> Option<ColumnVector> {
    match function {
        ScalarFunction::DatePart(part) => {
            temporal::date_part_column(batch, args, part, data_type, effects)
        }
        ScalarFunction::DateInterval { unit, subtract } => {
            temporal::date_interval_column(batch, args, unit, subtract, data_type, effects)
        }
        ScalarFunction::DateFormat => temporal::date_format_column(batch, args, data_type, effects),
        ScalarFunction::SessionTimestamp => {
            temporal::session_timestamp_column(batch, args, data_type, effects)
        }
        ScalarFunction::UnixTimestamp => {
            temporal::unix_timestamp_column(batch, args, data_type, effects)
        }
        ScalarFunction::Date | ScalarFunction::LastDay => {
            temporal::date_of_column(batch, args, function, data_type, effects)
        }
        ScalarFunction::DateDiff | ScalarFunction::TimestampDiff { .. } => {
            temporal::difference_column(batch, args, function, data_type, effects)
        }
        // A written CAST with no character count casts as the binder's own
        // casts do.
        ScalarFunction::Cast(target @ DataType::Decimal { .. })
        | ScalarFunction::DeclaredCast {
            target: target @ DataType::Decimal { .. },
            characters: None,
        } => numeric::decimal_cast_column(batch, args, target, data_type, effects),
        ScalarFunction::Cast(DataType::Int64) if data_type == Some(DataType::Int64) => {
            numeric::signed_cast_column(batch, args, effects)
        }
        ScalarFunction::Cast(target @ (DataType::Date32 | DataType::DateTime64 { .. }))
            if matches!(
                args,
                [_, CompiledExpr::Literal(Value::UInt64(policy))]
                    if policy & pintail_sql::CALENDAR_COPY_CHECK != 0
            ) =>
        {
            temporal::calendar_copy_column(batch, args, target, effects)
        }
        ScalarFunction::Cast(target)
        | ScalarFunction::DeclaredCast {
            target,
            characters: None,
        } => temporal::cast_column(batch, args, target, data_type, effects),
        ScalarFunction::DecimalComparison { op } => {
            numeric::decimal_comparison_column(batch, op, args, data_type, effects)
        }
        _ => None,
    }
}

/// The type an expression node declares for its answer; a column or a
/// constant declares none of its own.
fn declared(expr: &CompiledExpr) -> Option<DataType> {
    match expr {
        CompiledExpr::Unary { data_type, .. }
        | CompiledExpr::Binary { data_type, .. }
        | CompiledExpr::Scalar { data_type, .. } => *data_type,
        _ => None,
    }
}

/// One argument of a batch kernel, evaluated over the batch: a column the
/// batch holds or a kernel produced, or a constant.
enum Operand<'batch> {
    Column(Cow<'batch, ColumnVector>),
    Constant(&'batch Value),
}

impl Operand<'_> {
    const fn varies(&self) -> bool {
        matches!(self, Self::Column(_))
    }
}

/// `argument` over `batch`, or `None` when no kernel evaluates it.
fn operand<'batch>(
    batch: &'batch RecordBatch,
    argument: &'batch CompiledExpr,
    effects: &mut Effects,
) -> Option<Operand<'batch>> {
    match argument {
        CompiledExpr::Column(index) => batch
            .column(*index)
            .map(|column| Operand::Column(Cow::Borrowed(column))),
        CompiledExpr::Literal(value) => Some(Operand::Constant(value)),
        nested => {
            let column = kernel(nested, batch, declared(nested), effects)?;
            // A parent's other operands or its own evaluation may warn too.
            // Leave conversion diagnostics to row evaluation so they remain
            // interleaved in expression order for each selected row.
            if effects.conversions.is_some() {
                return None;
            }
            Some(Operand::Column(Cow::Owned(column)))
        }
    }
}

/// A boolean answer per row, NULL where `None`.
fn truth_column(answers: impl Iterator<Item = Option<bool>>) -> Option<ColumnVector> {
    ColumnVector::new(
        DataType::Boolean,
        answers
            .map(|answer| answer.map_or(Value::Null, Value::Boolean))
            .collect(),
    )
    .ok()
}

#[cfg(test)]
mod testing {
    use pintail_sql::ScalarFunction;
    use pintail_types::DataType;

    use super::CompiledExpr;
    use crate::batch::{ColumnVector, RecordBatch, SelectionMask};
    use crate::collation::Collation;

    /// The columns as a batch with every row selected but the fourth, which
    /// a kernel must compute and never decline or fail on.
    pub(super) fn batch_of(columns: Vec<ColumnVector>) -> RecordBatch {
        let rows = columns.first().map_or(0, ColumnVector::len);
        let mut batch = RecordBatch::new(rows, columns).expect("batch");
        let mut selection = SelectionMask::all(rows);
        selection.set(3, false).expect("row");
        batch.set_selection(selection).expect("selection");
        batch
    }

    pub(super) fn binary(
        op: pintail_sql::BinaryOp,
        left: CompiledExpr,
        right: CompiledExpr,
        data_type: DataType,
    ) -> CompiledExpr {
        CompiledExpr::Binary {
            op,
            left: Box::new(left),
            right: Box::new(right),
            data_type: Some(data_type),
            collation: Collation::default(),
            overflow: None,
        }
    }

    pub(super) fn scalar(
        function: ScalarFunction,
        args: Vec<CompiledExpr>,
        data_type: DataType,
    ) -> CompiledExpr {
        CompiledExpr::Scalar {
            function,
            argument_types: vec![None; args.len()],
            args,
            literal_regex: None,
            session_zone: None,
            variables: None,
            data_type: Some(data_type),
            collation: Collation::default(),
            overflow: None,
        }
    }

    /// The kernel's answer, when it gives one, is row evaluation's at every
    /// selected row. Returns whether it gave one.
    pub(super) fn agrees_with_rows(
        expression: &CompiledExpr,
        batch: &RecordBatch,
        data_type: DataType,
    ) -> bool {
        let Some(column) = expression.evaluate_column(batch, Some(data_type)) else {
            return false;
        };
        assert_eq!(column.data_type(), data_type);
        for row in batch.selection().selected_rows() {
            let expected = expression.evaluate(batch, row).expect("row evaluation");
            assert_eq!(
                column.value(row),
                Some(&expected),
                "{expression:?} at row {row}"
            );
        }
        true
    }
}
