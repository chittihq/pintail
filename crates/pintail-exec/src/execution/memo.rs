//! Statement-local memoization of dependent subquery results.
//!
//! The dependent path answers a correlated subquery once per outer row:
//! clone the inner query, substitute that row's outer values, plan, and
//! execute. When many outer rows share their correlation values the same
//! inner question is answered again and again - measured flat in the
//! repetition, one inner execution per outer row whatever the number of
//! distinct keys (`benchmark/evidence/dependent-subquery-ratio.md`).
//!
//! A memo keyed on the substituted outer tuple turns that into one inner
//! execution per distinct tuple. It lives in one operator and dies with
//! it, so nothing crosses a statement: the provider is pinned for the
//! statement, so every inner execution within it sees the same snapshot,
//! and the pinned statement clock has already folded `NOW()` and its
//! family to literals before the query reaches here.
//!
//! What the memo must never change, and how each is kept:
//!
//! - **Volatile inner queries** (`RAND()`, `UUID()`) are answered fresh
//!   every time: a query whose body holds one is marked unmemoizable when
//!   the operator is built, and the memo is never consulted for it.
//! - **NULL** is its own key: the substituted literal is the same `NULL`
//!   for every such row and the inner answer for it is deterministic.
//! - **Collation**: keys compare bytewise, never under the session
//!   collation. `'a'` and `'A'` are two entries even where they compare
//!   equal - a miss, never a wrong hit.
//! - **Cardinality errors** and every other failure are not memoized; the
//!   error propagates from the row that raised it, as it does today.
//! - **Short-circuit**: the memo sits inside resolution, so an `IF` or
//!   `COALESCE` branch that is not taken is neither executed nor cached.
//! - **Memory**: every entry is charged to the query's tracker. A charge
//!   the ceiling refuses drops the whole memo and disables it for the rest
//!   of the operator, so memoization can only ever remove work - a query
//!   that would have run without it still runs.

use std::collections::HashMap;
use std::mem::size_of;

use pintail_sql::{
    BoundAggregate, BoundExpr, BoundExprKind, BoundQuery, BoundWindow, PreparedMembership,
    ScalarFunction, WindowFunction,
};
use pintail_types::Value;

use super::dependent_index::{IndexState, IndexStats};
use super::outer_set::SetState;
use super::{MemoryTracker, PhysicalPlan};

/// Entries one memo holds at most. Above this the key set is doing no
/// sharing worth its bookkeeping, and the bound keeps the pathological
/// case - every tuple distinct, every result wide - from growing the memo
/// to the ceiling before the charge does.
const MAX_ENTRIES: usize = 65_536;

/// The identity of one subquery inside an operator's expression: its
/// position in a pre-order walk of the expression tree. Stable across rows
/// because every row resolves a clone of the same expression.
pub(super) type SubquerySlot = usize;

/// Materialized inner results for one operator, by subquery and by the
/// outer tuple substituted into it.
pub(crate) struct DependentMemo {
    entries: HashMap<(SubquerySlot, Vec<Value>), Vec<Value>>,
    /// Bytes reserved with the tracker for `entries`, returned on drop.
    reserved: usize,
    /// Per subquery slot, whether its body is free of volatile functions.
    /// Consulted before any lookup; a volatile query is never cached.
    memoizable: Vec<bool>,
    /// Per subquery slot, its body: what a hollow copy of the expression
    /// (`super::hollow_clone`) reads in place of the body it left out.
    bodies: Vec<std::sync::Arc<BoundQuery>>,
    /// Set once a charge was refused or the entry cap was hit: from then on
    /// every lookup misses and nothing is inserted, and the operator runs
    /// exactly as it did before the memo existed.
    disabled: bool,
    /// The next slot handed out while walking a row's expression.
    cursor: SubquerySlot,
    hits: u64,
    misses: u64,
    /// Per subquery slot, the hash index answering it in place of per-row
    /// executions, once one is planned (`dependent_index`).
    pub(super) indexes: HashMap<SubquerySlot, IndexState>,
    /// Per `IN` subquery slot, the indexes that answer it by three
    /// yes-or-no questions of its table (`membership_probe`), or the fact
    /// that its shape has none.
    pub(super) probes: HashMap<SubquerySlot, super::membership_probe::ProbeState>,
    pub(super) index_stats: IndexStats,
    /// Per subquery slot, the answers its set-at-a-time form has given
    /// (`outer_set`), or the fact that it declined.
    pub(super) outer_sets: HashMap<SubquerySlot, SetState>,
    /// Slots whose missing set-at-a-time form has been explained.
    refusals_noted: Vec<SubquerySlot>,
    /// Large member sets of dependent `IN` subqueries, indexed once per
    /// slot and outer tuple, and the bytes reserved for them.
    memberships: HashMap<(SubquerySlot, Vec<Value>), PreparedMembership>,
    memberships_reserved: usize,
}

impl DependentMemo {
    /// A memo for one table-valued query evaluated per outer tuple (a
    /// `LATERAL` derived table): a single slot, cached unless the query's
    /// body is volatile.
    pub(crate) fn for_query(query: &BoundQuery) -> Self {
        let mut memo = Self::for_expressions(std::iter::empty());
        memo.memoizable.push(!query_is_volatile(query));
        memo
    }

    /// A memo for one operator over `expression`, with each subquery in it
    /// classified by whether its body may be cached.
    pub(crate) fn for_expressions<'a>(expressions: impl Iterator<Item = &'a BoundExpr>) -> Self {
        let mut memoizable = Vec::new();
        let mut bodies = Vec::new();
        for expression in expressions {
            classify_subqueries(expression, &mut memoizable);
            collect_bodies(expression, &mut bodies);
        }
        Self {
            entries: HashMap::new(),
            reserved: 0,
            memoizable,
            bodies,
            disabled: false,
            cursor: 0,
            hits: 0,
            misses: 0,
            indexes: HashMap::new(),
            probes: HashMap::new(),
            index_stats: IndexStats::default(),
            outer_sets: HashMap::new(),
            refusals_noted: Vec::new(),
            memberships: HashMap::new(),
            memberships_reserved: 0,
        }
    }

    /// The indexed member set kept for `slot` under `key`, if there is one.
    pub(super) fn membership(
        &self,
        slot: SubquerySlot,
        key: &[Value],
    ) -> Option<PreparedMembership> {
        if self.memberships.is_empty() {
            return None;
        }
        self.memberships.get(&(slot, key.to_vec())).cloned()
    }

    /// Keeps an indexed member set for the rows that share `key`, charging
    /// the tracker. A refused charge or a full memo keeps nothing: the set
    /// is indexed again for the next row, as it was before this existed.
    pub(super) fn keep_membership(
        &mut self,
        memory: &MemoryTracker,
        slot: SubquerySlot,
        key: Vec<Value>,
        membership: &PreparedMembership,
        bytes: usize,
    ) {
        if self.disabled
            || self.memberships.len() >= MAX_ENTRIES
            || key
                .iter()
                .any(|value| matches!(value, Value::DecimalAverage(_)))
            || memory.reserve(bytes).is_err()
        {
            return;
        }
        self.memberships_reserved = self.memberships_reserved.saturating_add(bytes);
        self.memberships.insert((slot, key), membership.clone());
    }

    /// Says once, in the statement's profile, why `query` at `slot` has no
    /// set-at-a-time form.
    pub(super) fn note_refusal(
        &mut self,
        slot: SubquerySlot,
        query: &BoundQuery,
        memory: &MemoryTracker,
    ) {
        if query.outer_set.is_some() || self.refusals_noted.contains(&slot) {
            return;
        }
        self.refusals_noted.push(slot);
        if let Some(reason) = query.outer_set_refusal {
            memory.note_decline("no set form", reason, &super::subquery_tables(query));
        }
    }

    /// Whether `slot`'s body may be answered from anything but a fresh
    /// execution: the memo's own condition, which the index shares.
    pub(super) fn memoizable(&self, slot: SubquerySlot) -> bool {
        self.memoizable.get(slot).copied().unwrap_or(false)
    }

    /// Starts a row: subquery slots are handed out again from the first.
    pub(crate) fn begin_row(&mut self) {
        self.cursor = 0;
    }

    /// The body of the subquery at `slot` in the expressions this memo was
    /// made for.
    pub(super) fn body(&self, slot: SubquerySlot) -> Option<std::sync::Arc<BoundQuery>> {
        self.bodies.get(slot).cloned()
    }

    /// Claims the next subquery slot in this row's walk.
    pub(super) fn next_slot(&mut self) -> SubquerySlot {
        let slot = self.cursor;
        self.cursor += 1;
        slot
    }

    /// Advances the slot cursor past every subquery in `expression`
    /// without touching any of them: a short-circuited branch is neither
    /// executed nor cached, but the slots after it must still line up.
    pub(super) fn skip_subqueries_in(&mut self, expression: &BoundExpr) {
        let mut skipped = Vec::new();
        classify_subqueries(expression, &mut skipped);
        self.cursor += skipped.len();
    }

    /// The cached result for `slot` under `key`, if there is one.
    pub(super) fn get(&mut self, slot: SubquerySlot, key: &[Value]) -> Option<Vec<Value>> {
        // Display equality does not identify the hidden digits consumed by
        // a correlated decimal expression, so these tuples are not memo keys.
        if self.disabled
            || !self.memoizable.get(slot).copied().unwrap_or(false)
            || key
                .iter()
                .any(|value| matches!(value, Value::DecimalAverage(_)))
        {
            return None;
        }
        // The lookup allocates its key only on the miss path below; a hit
        // is answered from a borrowed probe.
        let found = self.entries.get(&(slot, key.to_vec())).cloned();
        if found.is_some() {
            self.hits += 1;
        } else {
            self.misses += 1;
        }
        found
    }

    /// Records `values` as the answer for `slot` under `key`, charging the
    /// tracker. A refused charge or a full memo disables it for the rest
    /// of the operator rather than failing the query.
    pub(super) fn insert(
        &mut self,
        memory: &MemoryTracker,
        slot: SubquerySlot,
        key: Vec<Value>,
        values: &[Value],
    ) {
        // Display equality does not identify the hidden digits consumed by
        // a correlated decimal expression, so these tuples are not memo keys.
        if self.disabled
            || !self.memoizable.get(slot).copied().unwrap_or(false)
            || key
                .iter()
                .any(|value| matches!(value, Value::DecimalAverage(_)))
        {
            return;
        }
        if self.entries.len() >= MAX_ENTRIES {
            self.disable(memory);
            return;
        }
        let bytes = entry_bytes(&key, values);
        if memory.reserve(bytes).is_err() {
            self.disable(memory);
            return;
        }
        self.reserved = self.reserved.saturating_add(bytes);
        self.entries.insert((slot, key), values.to_vec());
    }

    /// Drops every entry and returns its memory. The memo stays alive but
    /// answers nothing from here on.
    fn disable(&mut self, memory: &MemoryTracker) {
        self.entries.clear();
        memory.release(self.reserved);
        self.reserved = 0;
        self.memberships.clear();
        memory.release(self.memberships_reserved);
        self.memberships_reserved = 0;
        self.disabled = true;
    }

    /// Returns the memo's memory to the tracker. Called by the operator
    /// that owns it once its rows are collected; not a `Drop` impl because
    /// the tracker is borrowed, not owned.
    pub(crate) fn finish(mut self, memory: &MemoryTracker) -> DependentMemoStats {
        memory.release(self.reserved);
        self.reserved = 0;
        self.memberships.clear();
        memory.release(self.memberships_reserved);
        self.memberships_reserved = 0;
        for state in self.indexes.values_mut() {
            if let IndexState::Built(index) = state {
                index.release(memory);
            }
        }
        for state in self.probes.values_mut() {
            state.release(memory);
        }
        DependentMemoStats {
            hits: self.hits,
            misses: self.misses,
            disabled: self.disabled,
            index: self.index_stats,
        }
    }
}

/// What one operator's memo did, for the process counters.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DependentMemoStats {
    pub(super) hits: u64,
    pub(super) misses: u64,
    pub(super) disabled: bool,
    pub(super) index: IndexStats,
}

/// Bytes one entry costs: both vectors' headers, every value's inline size
/// and heap, plus the hash-map slot they occupy.
fn entry_bytes(key: &[Value], values: &[Value]) -> usize {
    let value_bytes = |items: &[Value]| {
        items.iter().fold(size_of::<Vec<Value>>(), |total, value| {
            total
                .saturating_add(size_of::<Value>())
                .saturating_add(value.heap_bytes())
        })
    };
    value_bytes(key)
        .saturating_add(value_bytes(values))
        .saturating_add(size_of::<(SubquerySlot, Vec<Value>)>())
        .saturating_add(size_of::<u64>())
}

/// Walks `expression` in the same pre-order the resolver uses, pushing one
/// entry per subquery: whether its body is free of volatile functions.
///
/// The walk order here and in `resolve_dependent_expr_subqueries` must
/// agree, or a slot would name the wrong subquery; both visit subqueries
/// before recursing into their siblings and left before right.
/// Every subquery body of `expression`, in the order its slots are walked.
fn collect_bodies(expression: &BoundExpr, bodies: &mut Vec<std::sync::Arc<BoundQuery>>) {
    match &expression.kind {
        BoundExprKind::ScalarSubquery(query) | BoundExprKind::ExistsSubquery { query, .. } => {
            bodies.push(std::sync::Arc::new((**query).clone()));
        }
        BoundExprKind::InSubquery { expr, query, .. } => {
            collect_bodies(expr, bodies);
            bodies.push(std::sync::Arc::new((**query).clone()));
        }
        BoundExprKind::PreparedIn { expr, .. }
        | BoundExprKind::Unary { expr, .. }
        | BoundExprKind::IsNull { expr, .. } => collect_bodies(expr, bodies),
        BoundExprKind::Binary { left, right, .. } => {
            collect_bodies(left, bodies);
            collect_bodies(right, bodies);
        }
        BoundExprKind::Scalar { args, .. } => {
            for argument in args {
                collect_bodies(argument, bodies);
            }
        }
        BoundExprKind::Column(_)
        | BoundExprKind::GroupKey(_)
        | BoundExprKind::Aggregate(_)
        | BoundExprKind::Window(_)
        | BoundExprKind::Literal(_) => {}
    }
}

fn classify_subqueries(expression: &BoundExpr, memoizable: &mut Vec<bool>) {
    match &expression.kind {
        BoundExprKind::ScalarSubquery(query) | BoundExprKind::ExistsSubquery { query, .. } => {
            memoizable.push(!query_is_volatile(query));
        }
        BoundExprKind::InSubquery { expr, query, .. } => {
            // The resolver resolves the tested expression first, then the
            // membership query; slots follow that order.
            classify_subqueries(expr, memoizable);
            memoizable.push(!query_is_volatile(query));
        }
        BoundExprKind::PreparedIn { expr, .. }
        | BoundExprKind::Unary { expr, .. }
        | BoundExprKind::IsNull { expr, .. } => {
            classify_subqueries(expr, memoizable);
        }
        BoundExprKind::Binary { left, right, .. } => {
            classify_subqueries(left, memoizable);
            classify_subqueries(right, memoizable);
        }
        BoundExprKind::Scalar { args, .. } => {
            for argument in args {
                classify_subqueries(argument, memoizable);
            }
        }
        BoundExprKind::Column(_)
        | BoundExprKind::GroupKey(_)
        | BoundExprKind::Aggregate(_)
        | BoundExprKind::Window(_)
        | BoundExprKind::Literal(_) => {}
    }
}

/// Whether any expression anywhere in the query can answer differently on
/// two evaluations of the same inputs.
pub(super) fn query_is_volatile(query: &BoundQuery) -> bool {
    query_calls(query, &Calls::new(crate::optimizer::is_volatile_function))
}

/// The optimizer's notion of volatility, extended through nested
/// subqueries: a subquery is as volatile as its body.
pub(super) fn expr_is_volatile(expression: &BoundExpr) -> bool {
    expr_calls(
        expression,
        &Calls::new(crate::optimizer::is_volatile_function),
    )
}

/// Whether reading `plan` assigns a user variable anywhere, so that a
/// second reading would start from where the first one ended.
pub(super) fn plan_assigns(plan: &PhysicalPlan) -> bool {
    plan_calls(
        plan,
        &Calls::new(|function| function == ScalarFunction::UserVariableAssign),
    )
}

/// Which functions a walk looks for, and the table expressions it has
/// entered: several tables can share one, which is looked at once.
struct Calls {
    wanted: fn(ScalarFunction) -> bool,
    entered: std::cell::RefCell<std::collections::HashSet<*const BoundQuery>>,
}

impl Calls {
    fn new(wanted: fn(ScalarFunction) -> bool) -> Self {
        Self {
            wanted,
            entered: std::cell::RefCell::default(),
        }
    }
}

/// Whether any expression anywhere in the query calls one of them.
fn query_calls(query: &BoundQuery, call: &Calls) -> bool {
    query
        .projection
        .iter()
        .any(|projection| expr_calls(&projection.expr, call))
        || query.filter.as_ref().is_some_and(|part| expr_calls(part, call))
        || query.group_by.iter().any(|part| expr_calls(part, call))
        || query.having.as_ref().is_some_and(|part| expr_calls(part, call))
        || query.aggregates.iter().any(|part| aggregate_calls(part, call))
        || query.windows.iter().any(|part| window_calls(part, call))
        // ORDER BY keys index the projection, which is already walked.
        || query.from.iter().any(|source| {
            table_calls(&source.base, call)
                || source.joins.iter().any(|join| {
                    table_calls(&join.table, call)
                        || join.condition.as_ref().is_some_and(|part| expr_calls(part, call))
                })
        })
        || query.union_all.iter().any(|part| query_calls(part, call))
        || query
            .set_ops
            .iter()
            .any(|(_, right)| query_calls(right, call))
        || query
            .recursive
            .as_deref()
            .is_some_and(|recursive| query_calls(&recursive.member, call))
}

fn aggregate_calls(aggregate: &BoundAggregate, call: &Calls) -> bool {
    aggregate
        .expr
        .as_ref()
        .is_some_and(|part| expr_calls(part, call))
        || aggregate
            .order_within
            .iter()
            .any(|(expression, _)| expr_calls(expression, call))
}

fn window_calls(window: &BoundWindow, call: &Calls) -> bool {
    let function = match &window.function {
        WindowFunction::Aggregate(aggregate) => aggregate
            .expr
            .as_ref()
            .is_some_and(|part| expr_calls(part, call)),
        WindowFunction::Offset { expr, default, .. } => {
            expr_calls(expr, call)
                || default
                    .as_deref()
                    .is_some_and(|part| expr_calls(part, call))
        }
        WindowFunction::Extreme { expr, .. } => expr_calls(expr, call),
        WindowFunction::RowNumber
        | WindowFunction::Rank
        | WindowFunction::DenseRank
        | WindowFunction::NTile(_) => false,
    };
    function
        || window
            .partition_by
            .iter()
            .any(|part| expr_calls(part, call))
        || window
            .order_by
            .iter()
            .any(|key| expr_calls(&key.expr, call))
}

/// [`query_calls`] of a plan.
fn plan_calls(plan: &PhysicalPlan, call: &Calls) -> bool {
    let condition = |condition: &Option<BoundExpr>| {
        condition
            .as_ref()
            .is_some_and(|part| expr_calls(part, call))
    };
    match plan {
        PhysicalPlan::Empty | PhysicalPlan::OneRow => false,
        PhysicalPlan::Scan(scan) => {
            table_calls(&scan.table, call)
                || scan.predicates.iter().any(|part| expr_calls(part, call))
        }
        // Sort keys index the input's own columns.
        PhysicalPlan::Derived { input, .. }
        | PhysicalPlan::Distinct { input, .. }
        | PhysicalPlan::Sort { input, .. }
        | PhysicalPlan::Limit { input, .. } => plan_calls(input, call),
        PhysicalPlan::KeyRuns { input, key } => plan_calls(input, call) || expr_calls(key, call),
        PhysicalPlan::Lateral {
            input,
            query,
            condition: on,
            ..
        } => plan_calls(input, call) || query_calls(query, call) || condition(on),
        PhysicalPlan::JsonTable { input, apply } => {
            plan_calls(input, call)
                || expr_calls(&apply.table.document, call)
                || condition(&apply.condition)
        }
        PhysicalPlan::CrossJoin { inputs, .. } | PhysicalPlan::UnionAll { inputs } => {
            inputs.iter().any(|part| plan_calls(part, call))
        }
        PhysicalPlan::SetOp { left, right, .. } => {
            plan_calls(left, call) || plan_calls(right, call)
        }
        PhysicalPlan::Recursive { anchor, member, .. } => {
            plan_calls(anchor, call) || plan_calls(member, call)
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
            plan_calls(left, call)
                || plan_calls(right, call)
                || expr_calls(left_key, call)
                || expr_calls(right_key, call)
                || extra_keys
                    .iter()
                    .any(|(left, right)| expr_calls(left, call) || expr_calls(right, call))
                || condition(residual)
        }
        PhysicalPlan::KeyLookupJoin {
            left,
            right,
            driving_key,
            lookup_key,
            residual,
            ..
        } => {
            plan_calls(left, call)
                || plan_calls(right, call)
                || expr_calls(driving_key, call)
                || expr_calls(lookup_key, call)
                || condition(residual)
        }
        PhysicalPlan::NestedLoopJoin {
            left,
            right,
            condition: on,
            ..
        } => plan_calls(left, call) || plan_calls(right, call) || expr_calls(on, call),
        PhysicalPlan::Filter { input, predicate } => {
            plan_calls(input, call) || expr_calls(predicate, call)
        }
        PhysicalPlan::HashAggregate {
            input,
            group_by,
            aggregates,
        } => {
            plan_calls(input, call)
                || group_by.iter().any(|part| expr_calls(part, call))
                || aggregates.iter().any(|part| aggregate_calls(part, call))
        }
        PhysicalPlan::Project { input, expressions } => {
            plan_calls(input, call)
                || expressions
                    .iter()
                    .any(|projection| expr_calls(&projection.expr, call))
        }
        PhysicalPlan::Window { input, windows, .. } => {
            plan_calls(input, call) || windows.iter().any(|part| window_calls(part, call))
        }
    }
}

/// A FROM-clause relation calls what the query it is derived from does,
/// or the document its table function reads. A table function's column
/// defaults are constant text, so the document is its only expression.
fn table_calls(table: &pintail_sql::BoundTable, call: &Calls) -> bool {
    table.input.as_deref().is_some_and(|part| {
        call.entered.borrow_mut().insert(std::ptr::from_ref(part)) && query_calls(part, call)
    }) || table
        .json_table
        .as_ref()
        .is_some_and(|function| expr_calls(&function.document, call))
}

/// [`query_calls`] of an expression, the bodies of its subqueries included.
fn expr_calls(expression: &BoundExpr, call: &Calls) -> bool {
    match &expression.kind {
        BoundExprKind::ScalarSubquery(query) | BoundExprKind::ExistsSubquery { query, .. } => {
            query_calls(query, call)
        }
        BoundExprKind::InSubquery { expr, query, .. } => {
            expr_calls(expr, call) || query_calls(query, call)
        }
        BoundExprKind::PreparedIn { expr, .. }
        | BoundExprKind::Unary { expr, .. }
        | BoundExprKind::IsNull { expr, .. } => expr_calls(expr, call),
        BoundExprKind::Binary { left, right, .. } => {
            expr_calls(left, call) || expr_calls(right, call)
        }
        // The function itself, then its arguments by this walk: the
        // optimizer's own walk reads an aggregate or window slot under a
        // function as unknown, and `COALESCE(SUM(x), 0)` is not.
        BoundExprKind::Scalar { function, args } => {
            (call.wanted)(*function) || args.iter().any(|part| expr_calls(part, call))
        }
        BoundExprKind::Column(_)
        | BoundExprKind::GroupKey(_)
        | BoundExprKind::Aggregate(_)
        | BoundExprKind::Window(_)
        | BoundExprKind::Literal(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{DependentMemo, IndexStats, entry_bytes};
    use crate::execution::MemoryTracker;
    use pintail_types::Value;

    fn tracker(limit: usize) -> MemoryTracker {
        MemoryTracker::new(limit)
    }

    #[test]
    fn a_refused_charge_drops_the_memo_rather_than_failing_the_query() {
        let memory = tracker(entry_bytes(&[Value::UInt64(1)], &[Value::UInt64(1)]) * 2);
        let mut memo = DependentMemo {
            entries: std::collections::HashMap::new(),
            reserved: 0,
            memoizable: vec![true],
            bodies: Vec::new(),
            disabled: false,
            cursor: 0,
            hits: 0,
            misses: 0,
            indexes: std::collections::HashMap::new(),
            probes: std::collections::HashMap::new(),
            index_stats: IndexStats::default(),
            outer_sets: std::collections::HashMap::new(),
            refusals_noted: Vec::new(),
            memberships: std::collections::HashMap::new(),
            memberships_reserved: 0,
        };
        memo.insert(&memory, 0, vec![Value::UInt64(1)], &[Value::UInt64(1)]);
        memo.insert(&memory, 0, vec![Value::UInt64(2)], &[Value::UInt64(2)]);
        assert_eq!(memo.entries.len(), 2);
        let used_before = memory.used();
        assert!(used_before > 0, "entries are charged");

        // The third entry does not fit: everything is released and the
        // memo goes quiet, and the query is not told.
        memo.insert(&memory, 0, vec![Value::UInt64(3)], &[Value::UInt64(3)]);
        assert!(memo.disabled);
        assert!(memo.entries.is_empty());
        assert_eq!(memory.used(), 0, "a dropped memo owes nothing");
        assert!(memo.get(0, &[Value::UInt64(1)]).is_none());
        let stats = memo.finish(&memory);
        assert!(stats.disabled);
    }

    #[test]
    fn null_and_bytewise_distinct_text_are_separate_keys() {
        let memory = tracker(1 << 20);
        let mut memo = DependentMemo {
            entries: std::collections::HashMap::new(),
            reserved: 0,
            memoizable: vec![true],
            bodies: Vec::new(),
            disabled: false,
            cursor: 0,
            hits: 0,
            misses: 0,
            indexes: std::collections::HashMap::new(),
            probes: std::collections::HashMap::new(),
            index_stats: IndexStats::default(),
            outer_sets: std::collections::HashMap::new(),
            refusals_noted: Vec::new(),
            memberships: std::collections::HashMap::new(),
            memberships_reserved: 0,
        };
        memo.insert(&memory, 0, vec![Value::Null], &[Value::UInt64(0)]);
        memo.insert(
            &memory,
            0,
            vec![Value::Utf8("a".into())],
            &[Value::UInt64(1)],
        );
        assert_eq!(memo.get(0, &[Value::Null]), Some(vec![Value::UInt64(0)]));
        assert_eq!(
            memo.get(0, &[Value::Utf8("a".into())]),
            Some(vec![Value::UInt64(1)])
        );
        // Case-insensitive collation would call these equal; the memo does
        // not, and answers with a miss.
        assert_eq!(memo.get(0, &[Value::Utf8("A".into())]), None);
        let stats = memo.finish(&memory);
        assert_eq!((stats.hits, stats.misses), (2, 1));
        assert_eq!(memory.used(), 0);
    }

    #[test]
    fn hidden_decimal_digits_do_not_share_a_display_only_memo_key() {
        let memory = tracker(1 << 20);
        let mut memo = DependentMemo {
            entries: std::collections::HashMap::new(),
            reserved: 0,
            memoizable: vec![true],
            bodies: Vec::new(),
            disabled: false,
            cursor: 0,
            hits: 0,
            misses: 0,
            indexes: std::collections::HashMap::new(),
            probes: std::collections::HashMap::new(),
            index_stats: IndexStats::default(),
            outer_sets: std::collections::HashMap::new(),
            refusals_noted: Vec::new(),
            memberships: std::collections::HashMap::new(),
            memberships_reserved: 0,
        };
        let average = Value::DecimalAverage(Box::new(pintail_types::DecimalQuotient {
            label: "0.3333".to_owned(),
            units: 10_000,
            count: 3,
            scale: 4,
        }));
        memo.insert(
            &memory,
            0,
            vec![Value::Utf8("0.3333".into())],
            &[Value::UInt64(1)],
        );
        assert!(memo.get(0, std::slice::from_ref(&average)).is_none());
        memo.insert(&memory, 0, vec![average], &[Value::UInt64(2)]);
        assert_eq!(memo.entries.len(), 1);
        assert_eq!(
            memo.get(0, &[Value::Utf8("0.3333".into())]),
            Some(vec![Value::UInt64(1)])
        );
        memo.finish(&memory);
        assert_eq!(memory.used(), 0);
    }

    #[test]
    fn a_volatile_slot_is_never_consulted() {
        let memory = tracker(1 << 20);
        let mut memo = DependentMemo {
            entries: std::collections::HashMap::new(),
            reserved: 0,
            memoizable: vec![false],
            bodies: Vec::new(),
            disabled: false,
            cursor: 0,
            hits: 0,
            misses: 0,
            indexes: std::collections::HashMap::new(),
            probes: std::collections::HashMap::new(),
            index_stats: IndexStats::default(),
            outer_sets: std::collections::HashMap::new(),
            refusals_noted: Vec::new(),
            memberships: std::collections::HashMap::new(),
            memberships_reserved: 0,
        };
        memo.insert(&memory, 0, vec![Value::UInt64(1)], &[Value::UInt64(9)]);
        assert!(memo.entries.is_empty());
        assert!(memo.get(0, &[Value::UInt64(1)]).is_none());
        let stats = memo.finish(&memory);
        assert_eq!((stats.hits, stats.misses), (0, 0), "not even counted");
    }

    #[test]
    fn a_hollow_copy_reads_each_body_by_the_slot_it_walks_to() {
        use pintail_sql::{BoundExpr, BoundExprKind, BoundProjection, ScalarFunction};
        use pintail_types::DataType;

        let truth = BoundExpr {
            data_type: Some(DataType::Boolean),
            nullable: false,
            kind: BoundExprKind::Literal(Value::Boolean(true)),
        };
        let body = |name: &str| {
            let mut query = crate::execution::hollow_query();
            query.projection.push(BoundProjection {
                name: name.to_owned(),
                expr: truth.clone(),
            });
            Box::new(query)
        };
        let node = |kind| BoundExpr {
            data_type: Some(DataType::Boolean),
            nullable: true,
            kind,
        };
        // IF((SELECT a), EXISTS (SELECT b), (SELECT c) IN (SELECT d)): the
        // tested value's subquery is walked before its membership query.
        let expression = node(BoundExprKind::Scalar {
            function: ScalarFunction::If,
            args: vec![
                node(BoundExprKind::ScalarSubquery(body("a"))),
                node(BoundExprKind::ExistsSubquery {
                    query: body("b"),
                    negated: false,
                }),
                node(BoundExprKind::InSubquery {
                    expr: Box::new(node(BoundExprKind::ScalarSubquery(body("c")))),
                    query: body("d"),
                    negated: false,
                }),
            ],
        });
        let memo = DependentMemo::for_expressions(std::iter::once(&expression));
        let names = (0..4)
            .map(|slot| {
                memo.body(slot).expect("a body per slot").projection[0]
                    .name
                    .clone()
            })
            .collect::<Vec<_>>();
        assert_eq!(names, ["a", "b", "c", "d"]);
        assert!(memo.body(4).is_none());

        let hollow = crate::execution::hollow_clone(&expression);
        let BoundExprKind::Scalar { args, .. } = &hollow.kind else {
            panic!("the copy keeps its shape");
        };
        let BoundExprKind::InSubquery { expr, query, .. } = &args[2].kind else {
            panic!("the copy keeps its shape");
        };
        assert!(query.projection.is_empty(), "no body is copied");
        assert!(
            matches!(&expr.kind, BoundExprKind::ScalarSubquery(inner) if inner.projection.is_empty())
        );
    }
}
