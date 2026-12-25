//! Drops the reading as plain text from what is plain text already.
//!
//! The binder reads every text column of a set operation as plain text, as
//! an ENUM or SET value would otherwise go on ordering by its place in the
//! declaration. It cannot tell a derived table's column that hands one on
//! from one that does not. Over the plan that is plain to see, and for any
//! other text the reading is a copy of the column for nothing.

use pintail_sql::{BoundColumn, BoundExpr, BoundExprKind, ScalarFunction};
use pintail_types::{DataType, Value};

use crate::logical::LogicalPlan;

/// Drops every such reading in the select lists of `plan`.
pub(crate) fn drop_plain_readings(plan: &mut LogicalPlan) {
    match plan {
        LogicalPlan::Empty | LogicalPlan::OneRow | LogicalPlan::Scan(_) => {}
        LogicalPlan::CrossJoin { inputs } | LogicalPlan::UnionAll { inputs } => {
            for input in inputs {
                drop_plain_readings(input);
            }
        }
        LogicalPlan::SetOp { left, right, .. }
        | LogicalPlan::Join { left, right, .. }
        | LogicalPlan::Recursive {
            anchor: left,
            member: right,
            ..
        } => {
            drop_plain_readings(left);
            drop_plain_readings(right);
        }
        LogicalPlan::Project { input, expressions } => {
            drop_plain_readings(input);
            for projection in expressions {
                if let BoundExprKind::Scalar {
                    function: ScalarFunction::PlainText,
                    args,
                } = &mut projection.expr.kind
                    && is_plain(&args[0], input)
                    && let Some(read) = args.pop()
                {
                    projection.expr = read;
                }
            }
        }
        LogicalPlan::Derived { input, .. }
        | LogicalPlan::Lateral { input, .. }
        | LogicalPlan::JsonTable { input, .. }
        | LogicalPlan::Filter { input, .. }
        | LogicalPlan::Aggregate { input, .. }
        | LogicalPlan::Window { input, .. }
        | LogicalPlan::Distinct { input, .. }
        | LogicalPlan::Sort { input, .. }
        | LogicalPlan::Limit { input, .. } => drop_plain_readings(input),
    }
}

/// Whether `expr` over the rows of `input` is a stored text column of no
/// ENUM or SET, however many derived tables hand it on.
fn is_plain(expr: &BoundExpr, input: &LogicalPlan) -> bool {
    match &expr.kind {
        BoundExprKind::Column(column) => {
            !column.outer
                && expr.data_type == Some(DataType::Utf8)
                && column.enum_labels.is_none()
                && !column.declared_set
                && source_is_plain(column, input) == Some(true)
        }
        BoundExprKind::GroupKey(index) => match below_filters(input) {
            LogicalPlan::Aggregate {
                input, group_by, ..
            } => group_by.get(*index).is_some_and(|key| is_plain(key, input)),
            _ => false,
        },
        // A lateral table's query has the outer row's values written in, an
        // ENUM's with its place.
        BoundExprKind::Literal(value) => !matches!(value, Value::Enum { .. }),
        BoundExprKind::Scalar {
            function: ScalarFunction::PlainText,
            ..
        } => true,
        _ => false,
    }
}

fn below_filters(mut plan: &LogicalPlan) -> &LogicalPlan {
    while let LogicalPlan::Filter { input, .. } = plan {
        plan = input;
    }
    plan
}

fn same_relation(own: &BoundColumn, column: &BoundColumn) -> bool {
    own.database_id == column.database_id
        && own.table_id == column.table_id
        && own
            .relation_name
            .eq_ignore_ascii_case(&column.relation_name)
}

/// Whether the source of `column` below `plan` is plain; `None` where it is
/// not found there.
fn source_is_plain(column: &BoundColumn, plan: &LogicalPlan) -> Option<bool> {
    match plan {
        LogicalPlan::Scan(scan) => {
            // A recursive member reads its working table, whose values are
            // its anchor's.
            let own = scan
                .table
                .columns
                .iter()
                .find(|own| same_relation(own, column) && own.column_id == column.column_id)?;
            let stored = scan.table.input.is_none() && scan.table.database_id.get() != u64::MAX;
            Some(stored && own.enum_labels.is_none() && !own.declared_set)
        }
        LogicalPlan::Derived { input, columns } => {
            let index = columns
                .iter()
                .position(|own| same_relation(own, column) && own.column_id == column.column_id)?;
            Some(output_is_plain(index, input))
        }
        LogicalPlan::Filter { input, .. } | LogicalPlan::Window { input, .. } => {
            source_is_plain(column, input)
        }
        LogicalPlan::Join { left, right, .. } => {
            source_is_plain(column, left).or_else(|| source_is_plain(column, right))
        }
        LogicalPlan::CrossJoin { inputs } => inputs
            .iter()
            .find_map(|input| source_is_plain(column, input)),
        _ => Some(false),
    }
}

/// Whether the column at `index` of the rows of `plan` is plain.
fn output_is_plain(index: usize, plan: &LogicalPlan) -> bool {
    match plan {
        LogicalPlan::Project { input, expressions } => expressions
            .get(index)
            .is_some_and(|projection| is_plain(&projection.expr, input)),
        LogicalPlan::UnionAll { inputs } => {
            inputs.iter().all(|input| output_is_plain(index, input))
        }
        LogicalPlan::Distinct { input, .. }
        | LogicalPlan::Sort { input, .. }
        | LogicalPlan::Limit { input, .. } => output_is_plain(index, input),
        _ => false,
    }
}
