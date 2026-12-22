//! Plans whose work is all done again when they are read again.
//!
//! Work given up part way can be undone when nothing remembers it. Three
//! things here do: an aggregate over settled rows keeps its answer for the
//! process, a correlated subquery keeps its answers with the statement and
//! charged to it, and an assignment changes a user variable. A second
//! reading finds those, evaluates less than the first, and so raises fewer
//! warnings, and the statement's budget still holds what was kept.
//!
//! A scan under filters and projections keeps nothing. The caches below it
//! hold stored bytes and never what an expression made of them, so every
//! expression is evaluated for every row again and warns again. A subquery
//! that reads nothing of the outer row was answered before the plan was
//! built and is a constant or a prepared set in it.

use pintail_sql::{BoundExpr, BoundExprKind, BoundWindow, ScalarFunction, WindowFunction};

use super::PhysicalPlan;

/// Whether evaluating `expression` again gives the same answer and does the
/// same work. It may fail, and it may warn, each time.
pub(super) fn expression_is_plain(expression: &BoundExpr) -> bool {
    match &expression.kind {
        BoundExprKind::Column(_) | BoundExprKind::Literal(_) => true,
        BoundExprKind::PreparedIn { expr, .. }
        | BoundExprKind::Unary { expr, .. }
        | BoundExprKind::IsNull { expr, .. } => expression_is_plain(expr),
        BoundExprKind::Binary { left, right, .. } => {
            expression_is_plain(left) && expression_is_plain(right)
        }
        // A variable no plain expression assigns reads the same each time.
        BoundExprKind::Scalar { function, args } => {
            (*function == ScalarFunction::UserVariableRead
                || !crate::optimizer::is_volatile_function(*function))
                && args.iter().all(expression_is_plain)
        }
        _ => false,
    }
}

/// Whether `plan` is a scan under nothing but filters and projections of
/// plain expressions.
pub(super) fn plan_is_plain(plan: &PhysicalPlan) -> bool {
    match plan {
        PhysicalPlan::Scan(scan) => {
            scan.table.input.is_none()
                && scan.table.json_table.is_none()
                && scan.predicates.iter().all(expression_is_plain)
        }
        PhysicalPlan::Filter { input, predicate } => {
            plan_is_plain(input) && expression_is_plain(predicate)
        }
        PhysicalPlan::Project { input, expressions } => {
            plan_is_plain(input)
                && expressions
                    .iter()
                    .all(|projection| expression_is_plain(&projection.expr))
        }
        PhysicalPlan::Derived { input, .. } => plan_is_plain(input),
        _ => false,
    }
}

/// Whether nothing under `plan` keeps an answer for a second reading, so
/// that reading raises every warning the first one did. Wider than
/// [`plan_is_plain`]: joins, orders and unions do their work again, however
/// much of it there is.
pub(super) fn plan_is_redone(plan: &PhysicalPlan) -> bool {
    let condition = |on: &Option<BoundExpr>| on.as_ref().is_none_or(expression_is_plain);
    match plan {
        PhysicalPlan::Empty | PhysicalPlan::OneRow => true,
        PhysicalPlan::Filter { input, predicate } => {
            plan_is_redone(input) && expression_is_plain(predicate)
        }
        PhysicalPlan::Project { input, expressions } => {
            plan_is_redone(input)
                && expressions
                    .iter()
                    .all(|projection| expression_is_plain(&projection.expr))
        }
        PhysicalPlan::Derived { input, .. }
        | PhysicalPlan::Distinct { input, .. }
        | PhysicalPlan::Sort { input, .. }
        | PhysicalPlan::Limit { input, .. } => plan_is_redone(input),
        PhysicalPlan::CrossJoin { inputs, .. } | PhysicalPlan::UnionAll { inputs } => {
            inputs.iter().all(plan_is_redone)
        }
        PhysicalPlan::HashJoin {
            left,
            right,
            left_key,
            right_key,
            extra_keys,
            residual,
            ..
        } => {
            plan_is_redone(left)
                && plan_is_redone(right)
                && expression_is_plain(left_key)
                && expression_is_plain(right_key)
                && extra_keys
                    .iter()
                    .all(|(left, right)| expression_is_plain(left) && expression_is_plain(right))
                && condition(residual)
        }
        PhysicalPlan::KeyLookupJoin {
            left,
            right,
            driving_key,
            lookup_key,
            residual,
            ..
        } => {
            plan_is_redone(left)
                && plan_is_redone(right)
                && expression_is_plain(driving_key)
                && expression_is_plain(lookup_key)
                && condition(residual)
        }
        PhysicalPlan::NestedLoopJoin {
            left,
            right,
            condition: on,
            ..
        } => plan_is_redone(left) && plan_is_redone(right) && expression_is_plain(on),
        PhysicalPlan::KeyRuns { input, key } => plan_is_redone(input) && expression_is_plain(key),
        PhysicalPlan::SetOp { left, right, .. } => plan_is_redone(left) && plan_is_redone(right),
        PhysicalPlan::Window { input, windows, .. } => {
            plan_is_redone(input) && windows.iter().all(window_is_plain)
        }
        PhysicalPlan::Scan(_)
        | PhysicalPlan::HashAggregate { .. }
        | PhysicalPlan::Lateral { .. }
        | PhysicalPlan::JsonTable { .. }
        | PhysicalPlan::Recursive { .. } => plan_is_plain(plan),
    }
}

fn window_is_plain(window: &BoundWindow) -> bool {
    let function = match &window.function {
        WindowFunction::Aggregate(aggregate) => {
            aggregate.expr.as_ref().is_none_or(expression_is_plain)
        }
        WindowFunction::Offset { expr, default, .. } => {
            expression_is_plain(expr) && default.as_deref().is_none_or(expression_is_plain)
        }
        WindowFunction::Extreme { expr, .. } => expression_is_plain(expr),
        WindowFunction::RowNumber
        | WindowFunction::Rank
        | WindowFunction::DenseRank
        | WindowFunction::NTile(_) => true,
    };
    function
        && window.partition_by.iter().all(expression_is_plain)
        && window
            .order_by
            .iter()
            .all(|key| expression_is_plain(&key.expr))
}
