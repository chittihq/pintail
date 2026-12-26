//! Drops the reading as plain text from what is plain text already.
//!
//! The binder reads every text column of a set operation as plain text, as
//! an ENUM or SET value would otherwise go on ordering by its place in the
//! declaration. It cannot tell a derived table's column that hands one on
//! from one that does not. Over the plan that is plain to see, and for any
//! other text the reading is a copy of the column for nothing.

//!
//! A plan can be a thousand set operations inside each other, so what is
//! plain is worked out once for each of them, from the inside out.

use std::collections::HashMap;

use pintail_catalog::{DatabaseId, TableId};
use pintail_sql::{BoundColumn, BoundExpr, BoundExprKind, ScalarFunction};
use pintail_types::{DataType, Value};

use crate::logical::LogicalPlan;

/// Drops every such reading in the select lists of `plan`.
pub(crate) fn drop_plain_readings(plan: &mut LogicalPlan) {
    if has_reading(plan) {
        drop_below(plan);
    }
}

fn is_reading(expr: &BoundExpr) -> bool {
    matches!(
        expr.kind,
        BoundExprKind::Scalar {
            function: ScalarFunction::PlainText,
            ..
        }
    )
}

fn has_reading(plan: &LogicalPlan) -> bool {
    pintail_sql::planning::visit();
    match plan {
        LogicalPlan::Empty | LogicalPlan::OneRow | LogicalPlan::Scan(_) => false,
        LogicalPlan::CrossJoin { inputs } | LogicalPlan::UnionAll { inputs } => {
            inputs.iter().any(has_reading)
        }
        LogicalPlan::SetOp { left, right, .. }
        | LogicalPlan::Join { left, right, .. }
        | LogicalPlan::Recursive {
            anchor: left,
            member: right,
            ..
        } => has_reading(left) || has_reading(right),
        LogicalPlan::Project { input, expressions } => {
            expressions
                .iter()
                .any(|projection| is_reading(&projection.expr))
                || has_reading(input)
        }
        LogicalPlan::Derived { input, .. }
        | LogicalPlan::Lateral { input, .. }
        | LogicalPlan::JsonTable { input, .. }
        | LogicalPlan::Filter { input, .. }
        | LogicalPlan::Aggregate { input, .. }
        | LogicalPlan::Window { input, .. }
        | LogicalPlan::Distinct { input, .. }
        | LogicalPlan::Sort { input, .. }
        | LogicalPlan::Limit { input, .. } => has_reading(input),
    }
}

/// The names a table goes by, each with whether its column is plain.
type Relations<'plan> = Vec<(&'plan str, bool)>;

/// Which of the values an operator above can read are a stored text column
/// of no ENUM or SET, however many derived tables hand it on. What is not
/// known to be plain is not.
#[derive(Default)]
struct Plain<'plan> {
    /// By their place in a select list.
    outputs: Vec<bool>,
    /// By their place among the keys of a GROUP BY.
    keys: Vec<bool>,
    /// By the relation of a FROM clause they are a column of.
    columns: HashMap<(DatabaseId, TableId, u32), Relations<'plan>>,
}

impl<'plan> Plain<'plan> {
    fn of_columns(columns: impl Iterator<Item = (&'plan BoundColumn, bool)>) -> Self {
        let mut plain = Self::default();
        for (column, is_plain) in columns {
            pintail_sql::planning::visit();
            plain
                .columns
                .entry((column.database_id, column.table_id, column.column_id))
                .or_default()
                .push((&column.relation_name, is_plain));
        }
        plain
    }

    /// The columns of a FROM clause's items together.
    fn beside(mut self, other: Self) -> Self {
        for (column, relations) in other.columns {
            pintail_sql::planning::visit();
            self.columns.entry(column).or_default().extend(relations);
        }
        Self {
            columns: self.columns,
            ..Self::default()
        }
    }

    fn holds(&self, expr: &BoundExpr) -> bool {
        match &expr.kind {
            BoundExprKind::Column(column) => {
                !column.outer
                    && expr.data_type == Some(DataType::Utf8)
                    && column.enum_labels.is_none()
                    && !column.declared_set
                    && self
                        .columns
                        .get(&(column.database_id, column.table_id, column.column_id))
                        .and_then(|relations| {
                            relations
                                .iter()
                                .find(|(name, _)| name.eq_ignore_ascii_case(&column.relation_name))
                        })
                        .is_some_and(|(_, plain)| *plain)
            }
            BoundExprKind::GroupKey(index) => self.keys.get(*index) == Some(&true),
            // A lateral table's query has the outer row's values written in,
            // an ENUM's with its place.
            BoundExprKind::Literal(value) => !matches!(value, Value::Enum { .. }),
            _ => is_reading(expr),
        }
    }
}

/// Drops the readings in `plan` and says what of its rows is plain.
fn drop_below(plan: &mut LogicalPlan) -> Plain<'_> {
    pintail_sql::planning::visit();
    match plan {
        LogicalPlan::Empty | LogicalPlan::OneRow => Plain::default(),
        LogicalPlan::Scan(scan) => {
            // A recursive member reads its working table, whose values are
            // its anchor's.
            let stored = scan.table.input.is_none() && scan.table.database_id.get() != u64::MAX;
            Plain::of_columns(scan.table.columns.iter().map(|column| {
                let text = stored && column.enum_labels.is_none() && !column.declared_set;
                (column, text)
            }))
        }
        LogicalPlan::Derived { input, columns } => {
            let outputs = drop_below(input).outputs;
            let handed_on = outputs.into_iter().chain(std::iter::repeat(false));
            Plain::of_columns(columns.iter().zip(handed_on))
        }
        LogicalPlan::Project { input, expressions } => {
            let below = drop_below(input);
            let mut outputs = Vec::with_capacity(expressions.len());
            for projection in expressions {
                pintail_sql::planning::visit();
                if let BoundExprKind::Scalar {
                    function: ScalarFunction::PlainText,
                    args,
                } = &mut projection.expr.kind
                    && below.holds(&args[0])
                    && let Some(read) = args.pop()
                {
                    projection.expr = read;
                }
                outputs.push(below.holds(&projection.expr));
            }
            Plain {
                outputs,
                ..Plain::default()
            }
        }
        LogicalPlan::Aggregate {
            input, group_by, ..
        } => {
            let below = drop_below(input);
            Plain {
                keys: group_by.iter().map(|key| below.holds(key)).collect(),
                ..Plain::default()
            }
        }
        LogicalPlan::UnionAll { inputs } => {
            let outputs = inputs
                .iter_mut()
                .map(|input| drop_below(input).outputs)
                .reduce(|mut all, branch| {
                    all.truncate(branch.len());
                    for (all, branch) in all.iter_mut().zip(branch) {
                        *all &= branch;
                    }
                    all
                });
            Plain {
                outputs: outputs.unwrap_or_default(),
                ..Plain::default()
            }
        }
        LogicalPlan::Join { left, right, .. } => drop_below(left).beside(drop_below(right)),
        LogicalPlan::CrossJoin { inputs } => inputs
            .iter_mut()
            .map(drop_below)
            .fold(Plain::default(), Plain::beside),
        LogicalPlan::Filter { input, .. } => Plain {
            outputs: Vec::new(),
            ..drop_below(input)
        },
        LogicalPlan::Window { input, .. } => Plain {
            columns: drop_below(input).columns,
            ..Plain::default()
        },
        LogicalPlan::Distinct { input, .. }
        | LogicalPlan::Sort { input, .. }
        | LogicalPlan::Limit { input, .. } => Plain {
            outputs: drop_below(input).outputs,
            ..Plain::default()
        },
        LogicalPlan::SetOp { left, right, .. }
        | LogicalPlan::Recursive {
            anchor: left,
            member: right,
            ..
        } => {
            drop_below(left);
            drop_below(right);
            Plain::default()
        }
        LogicalPlan::Lateral { input, .. } | LogicalPlan::JsonTable { input, .. } => {
            drop_below(input);
            Plain::default()
        }
    }
}
