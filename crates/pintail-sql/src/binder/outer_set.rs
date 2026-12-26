//! The set-at-a-time form of a correlated subquery.
//!
//! `(SELECT SUM(x) FROM t JOIN u ON .. WHERE t.k = o.k AND u.c IN (SELECT ..
//! WHERE p.g = o2.g))` is one question asked once per outer row. Asked row
//! by row it is planned and executed once per row; nothing about it needs
//! that. The outer rows' values can be a relation of their own: join it to
//! the subquery's tables, group by which outer row each joined row belongs
//! to, and one execution answers every outer row at once.
//!
//! The form built here is that query. For each outer relation the subquery
//! names, the FROM clause gains a virtual relation under the same name,
//! carrying an ordinal (which outer tuple) and the columns the subquery
//! reads from it. The subquery's own text is otherwise untouched: its
//! references to the outer query now resolve to those relations because
//! they are in scope, and every rewrite the binder already applies to a
//! query's own FROM - a correlated `IN` becoming a semi join - applies to
//! them. The query groups by the ordinal and projects the ordinal and the
//! original value.
//!
//! What keeps the answers the per-row ones:
//!
//! - **Only an ungrouped aggregate over one FROM item** takes the form. It
//!   yields exactly one row per outer row whatever the data, so no outer
//!   row can raise the more-than-one-row error and none can come back with
//!   no row; an ordinal absent from the grouped result is an outer row no
//!   inner row matched, and the executor answers it with the value the
//!   aggregate has over no rows.
//! - **`ORDER BY .. LIMIT 1` over a join** is the other shape that is at
//!   most one row whatever the data. Its form ranks the joined rows of each
//!   ordinal by the same keys and keeps the first; an ordinal with no row
//!   is NULL. Rows that tie on every key have no defined first in either
//!   reading.
//! - **A subquery read row by row** - the members an `IN` tests, the rows
//!   an `EXISTS` asks for - has no ORDER BY or LIMIT to keep, so its form
//!   is the same join without the grouping: every joined row comes back
//!   under its ordinal, NULL members included, and the executor hands each
//!   outer row the rows of its own tuple. The three-valued answer of
//!   `IN` and `NOT IN` is then computed from those members exactly as it
//!   is from the members a per-row execution returns. A `DISTINCT` one is
//!   distinct over the ordinal and the value together, which is distinct
//!   within each outer row; it is taken only for a value whose equal
//!   values share one spelling (whole numbers, decimals, dates and
//!   date-times), because which of two equal rows survives is not the
//!   per-row execution's choice here.
//! - **The outer rows must join something.** With no conjunct equating the
//!   first inner table with an outer value there is nothing to join on,
//!   and the form is not built. Where the equality names a later table of
//!   an all-INNER join chain, the chain is written in the order the
//!   equalities connect it - INNER joins and their conditions commute -
//!   so the outer rows still restrict the first table read.
//! - **Names keep their meaning or the form is refused.** The inner scope
//!   shadows the outer one in the original; here both are in one FROM. So a
//!   bare name is written with its table before anything is moved
//!   (`settled_names`). An inner relation named like an outer one is a
//!   duplicate and fails to bind, and a form that fails to bind is not
//!   built: the subquery stays per-row.
//! - **Conjuncts move only where a filter and a join condition are the
//!   same thing**: a WHERE conjunct that reads nothing beyond the first
//!   inner table and the outer relations becomes that table's join
//!   condition, so the outer rows restrict it before the later joins rather
//!   than after. Later joins are INNER or LEFT with that table on the
//!   preserved side, where filtering it first or last keeps the same rows.
//! - **The outer values are compared as columns**, which is what they are;
//!   each virtual column carries its outer column's type and collation.
//!   ENUM, BIT and spatial outer columns are refused.

use std::ops::ControlFlow;

use pintail_catalog::{DatabaseId, TableId};
use pintail_types::{DataType, Value};
use sqlparser::ast::{
    BinaryOperator, Expr, GroupByExpr, Ident, Join, JoinConstraint, JoinOperator, ObjectName,
    OrderBy, OrderByKind, Query, SelectItem, SetExpr, Statement, TableAlias, TableFactor,
    TableWithJoins, WindowType,
};

use super::{Binder, BoundCte, and_all, bind_expr, split_and_conjuncts};
use crate::bound::{
    AggregateFunction, BinaryOp, BoundAggregate, BoundColumn, BoundExpr, BoundExprKind, BoundLimit,
    BoundQuery, BoundTable, OuterSetKind, OuterSetQuery, OuterSetRelation, ScalarFunction,
};

/// Name of the ordinal column every virtual relation carries first.
const ORDINAL_COLUMN: &str = "<ordinal>";

/// Which of the shapes that have a form a subquery is.
enum Shape {
    /// An ungrouped aggregate: one row per outer row as written.
    Aggregate,
    /// `ORDER BY .. LIMIT 1`: the first row of an ordering.
    First,
    /// Every row, in no order.
    Rows,
}

/// What an ungrouped aggregate query's select item is over no rows, as far
/// as its form shows it.
#[derive(Clone, Copy, Eq, PartialEq)]
enum OverNothing {
    Null,
    /// One value for every outer row, and not NULL.
    Known,
    /// One answer for every outer row.
    Same,
    /// It may be another for each outer row.
    Varies,
}

/// One value is taken for all outer rows that nothing matches, unless an
/// outer column beside the aggregate shows in it: `SUM(t.x) * o.rate` is
/// NULL for each of them, `COUNT(*) + o.id` is not.
fn over_nothing(expr: &BoundExpr, aggregates: &[BoundAggregate]) -> OverNothing {
    crate::planning::check();
    let strict = |operands: &mut dyn Iterator<Item = &BoundExpr>| {
        let mut all = OverNothing::Same;
        for operand in operands {
            match over_nothing(operand, aggregates) {
                OverNothing::Null => return OverNothing::Null,
                OverNothing::Varies => all = OverNothing::Varies,
                OverNothing::Known | OverNothing::Same => {}
            }
        }
        all
    };
    match &expr.kind {
        BoundExprKind::Aggregate(index) => match aggregates.get(*index).map(|one| &one.function) {
            Some(
                AggregateFunction::Sum
                | AggregateFunction::Average
                | AggregateFunction::Minimum
                | AggregateFunction::Maximum
                | AggregateFunction::StdDev { .. }
                | AggregateFunction::Variance { .. },
            ) => OverNothing::Null,
            Some(AggregateFunction::Count) => OverNothing::Known,
            _ => OverNothing::Same,
        },
        BoundExprKind::Literal(Value::Null) => OverNothing::Null,
        BoundExprKind::Literal(_) => OverNothing::Known,
        BoundExprKind::Unary { expr, .. } => strict(&mut std::iter::once(&**expr)),
        BoundExprKind::Binary {
            op:
                BinaryOp::Add
                | BinaryOp::Subtract
                | BinaryOp::Multiply
                | BinaryOp::Divide
                | BinaryOp::IntegerDivide
                | BinaryOp::Modulo
                | BinaryOp::Equal
                | BinaryOp::NotEqual
                | BinaryOp::Less
                | BinaryOp::LessOrEqual
                | BinaryOp::Greater
                | BinaryOp::GreaterOrEqual,
            left,
            right,
        } => strict(&mut [&**left, &**right].into_iter()),
        BoundExprKind::Scalar {
            function:
                ScalarFunction::Cast(_)
                | ScalarFunction::DeclaredCast { .. }
                | ScalarFunction::Round { .. }
                | ScalarFunction::Truncate { .. }
                | ScalarFunction::Ceil { .. }
                | ScalarFunction::Floor { .. }
                | ScalarFunction::Abs { .. },
            args,
        } => strict(&mut args.iter()),
        BoundExprKind::Scalar {
            function: ScalarFunction::Coalesce,
            args,
        } => args.iter().map(|arg| over_nothing(arg, aggregates)).fold(
            OverNothing::Null,
            |before, next| match before {
                OverNothing::Null => next,
                OverNothing::Same if next == OverNothing::Varies => next,
                _ => before,
            },
        ),
        _ if expr.any_column(&|column| column.outer) => OverNothing::Varies,
        _ => OverNothing::Same,
    }
}

fn binds(expr: &Expr, scope: &[BoundTable]) -> bool {
    bind_expr(expr, scope, None).is_ok()
}

/// Whether `conjunct` is an equality between `table` and the relations
/// already `placed`: it binds over both and over neither alone.
fn connects(conjunct: &Expr, placed: &[BoundTable], table: &BoundTable) -> bool {
    let mut inner = conjunct;
    while let Expr::Nested(nested) = inner {
        inner = nested;
    }
    if !matches!(
        inner,
        Expr::BinaryOp {
            op: BinaryOperator::Eq,
            ..
        }
    ) || binds(conjunct, placed)
        || binds(conjunct, std::slice::from_ref(table))
    {
        return false;
    }
    let mut both = placed.to_vec();
    both.push(table.clone());
    binds(conjunct, &both)
}

fn inner_join(relation: TableFactor, condition: Expr) -> Join {
    Join {
        relation,
        global: false,
        join_operator: JoinOperator::Inner(JoinConstraint::On(condition)),
    }
}

/// `ROW_NUMBER() OVER (PARTITION BY ordinal ORDER BY keys)`. The clauses go
/// into a parsed template as syntax trees: written out and read again they
/// would lose what their text does not say - parentheses their place in the
/// tree stands for, backslashes a literal was already read from, `!` that
/// prints as the looser NOT.
///
/// ORDER BY looks a bare name up in the select list first and a window does
/// not, so a key that is the select item's alias becomes the item.
fn rank_expression(
    order: &OrderBy,
    projection: &[SelectItem],
    ordinal: &Expr,
) -> Result<Expr, &'static str> {
    let rebound = "its form does not bind";
    let OrderByKind::Expressions(keys) = &order.kind else {
        return Err(rebound);
    };
    let mut keys = keys.clone();
    if let [SelectItem::ExprWithAlias { expr, alias }] = projection {
        let is_alias = |name: &Expr| {
            matches!(name, Expr::Identifier(name)
                if name.value.eq_ignore_ascii_case(&alias.value))
        };
        for key in &mut keys {
            let mut name = &key.expr;
            while let Expr::Nested(inner) = name {
                name = inner;
            }
            if is_alias(name) {
                key.expr = Expr::Nested(Box::new(expr.clone()));
                continue;
            }
            // Inside an expression the name is a column's of the subquery,
            // then the alias, then a column's of the outer row. Here the
            // outer row's columns stand beside the subquery's.
            let mut inside = false;
            let _: ControlFlow<()> = sqlparser::ast::visit_expressions(&key.expr, |node| {
                inside |= is_alias(node);
                ControlFlow::Continue(())
            });
            if inside {
                return Err("an ORDER BY key uses the select alias inside an expression");
            }
        }
    }
    let mut rank = crate::parse_expression("ROW_NUMBER() OVER (PARTITION BY 1 ORDER BY 1)")
        .map_err(|_| rebound)?;
    let Expr::Function(function) = &mut rank else {
        return Err(rebound);
    };
    let Some(WindowType::WindowSpec(spec)) = &mut function.over else {
        return Err(rebound);
    };
    spec.partition_by = vec![ordinal.clone()];
    spec.order_by = keys;
    Ok(rank)
}

/// The rows of `ranked`, whose columns are `ordinal`, `value` and `rank`,
/// that come first.
fn first_ranks(ranked: Query) -> Option<Query> {
    let Ok(Statement::Query(mut first)) = crate::parse_statement(
        "SELECT `ordinal`, `value` FROM (SELECT 1) AS `<ranked>` WHERE `rank` = 1",
    ) else {
        return None;
    };
    let SetExpr::Select(select) = first.body.as_mut() else {
        return None;
    };
    let [source] = select.from.as_mut_slice() else {
        return None;
    };
    let TableFactor::Derived { subquery, .. } = &mut source.relation else {
        return None;
    };
    **subquery = ranked;
    Some(*first)
}

/// Whether `join` pairs columns by name with one the outer rows carry: a
/// USING that names it, and any NATURAL join, which takes in whatever the
/// tables to its left have.
fn pairs_by_name(join: &Join, relations: &[(String, Vec<BoundColumn>)]) -> bool {
    let (JoinOperator::Join(constraint)
    | JoinOperator::Inner(constraint)
    | JoinOperator::Left(constraint)
    | JoinOperator::LeftOuter(constraint)) = &join.join_operator
    else {
        return true;
    };
    match constraint {
        JoinConstraint::Natural => true,
        JoinConstraint::Using(names) => names.iter().any(|name| {
            let name = name.0.last().and_then(|part| part.as_ident());
            relations
                .iter()
                .flat_map(|(_, columns)| columns)
                .any(|column| name.is_none_or(|name| name.value.eq_ignore_ascii_case(&column.name)))
        }),
        JoinConstraint::On(_) | JoinConstraint::None => false,
    }
}

impl Binder<'_> {
    /// The set-at-a-time form of `query`, whose per-row binding is `bound`
    /// and whose outer scope is `visible`; the reason there is none when the
    /// shape is not one the form answers exactly.
    #[allow(clippy::too_many_lines)] // one shape check and one rewrite, read top to bottom
    pub(super) fn outer_set_form(
        &self,
        query: &Query,
        ctes: &[BoundCte],
        visible: &[BoundTable],
        bound: &BoundQuery,
    ) -> Result<OuterSetQuery, &'static str> {
        // A subquery of a subquery is substituted by its parent's per-row
        // execution before it runs; its form would hold stale references.
        if !self.outer_tables.is_empty() {
            return Err("it is nested inside another subquery");
        }
        if !bound.group_by.is_empty() || bound.having.is_some() {
            return Err("it has GROUP BY or HAVING");
        }
        // DISTINCT is kept where the rows it drops are copies of the ones it
        // keeps (decided below); elsewhere it refuses the form.
        let refuses_distinct = "it has a window function or DISTINCT";
        if !bound.windows.is_empty() {
            return Err(refuses_distinct);
        }
        if bound.from.len() != 1
            || !bound.union_all.is_empty()
            || !bound.set_ops.is_empty()
            || bound.recursive.is_some()
            || query.with.is_some()
        {
            return Err("it is not one SELECT over one FROM item");
        }
        let single = bound.projection.len() == bound.hidden_sort_columns + 1;
        // An ungrouped aggregate is one row per outer row as written. So is
        // the first row of an ordering: `ORDER BY .. LIMIT 1`. Anything else
        // is read row by row, which only an unordered, unlimited subquery
        // can be.
        let shape = if !bound.aggregates.is_empty() {
            if bound.limit.is_some() || query.order_by.is_some() || query.limit_clause.is_some() {
                return Err("its aggregate is under ORDER BY or LIMIT");
            }
            Shape::Aggregate
        } else if bound.limit.is_none() && query.order_by.is_none() && query.limit_clause.is_none()
        {
            Shape::Rows
        } else {
            let first_row = BoundLimit {
                offset: 0,
                count: 1,
            };
            let refused = "its LIMIT is not the first row of an ORDER BY";
            let order = query.order_by.as_ref().ok_or(refused)?;
            let OrderByKind::Expressions(keys) = &order.kind else {
                return Err(refused);
            };
            // A key that is a constant is a select-list position.
            if bound.limit != Some(first_row)
                || order.interpolate.is_some()
                || keys.iter().any(|key| matches!(key.expr, Expr::Value(_)))
            {
                return Err(refused);
            }
            Shape::First
        };
        // Rows read one by one stay distinct per outer row when the form is
        // distinct over the ordinal and the value. Which of two equal rows
        // survives is the execution's choice, so the value must be of a
        // type whose equal values are one spelling: text keeps one of the
        // spellings a collation holds equal, and a double one of two zeros.
        if bound.distinct
            && !(matches!(shape, Shape::Rows)
                && (!single
                    || bound.projection.first().is_some_and(|projection| {
                        matches!(
                            projection.expr.data_type,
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
                                    | DataType::Date32
                                    | DataType::DateTime64 { .. }
                            )
                        )
                    })))
        {
            return Err(refuses_distinct);
        }
        let SetExpr::Select(inner) = query.body.as_ref() else {
            return Err("it is not one SELECT over one FROM item");
        };
        let projected = match inner.projection.as_slice() {
            [
                SelectItem::UnnamedExpr(projected)
                | SelectItem::ExprWithAlias {
                    expr: projected, ..
                },
            ] if single => Some(projected),
            _ => None,
        };
        if projected.is_none() && !matches!(shape, Shape::Rows) {
            return Err("its select list is not one expression");
        }
        let [source] = inner.from.as_slice() else {
            return Err("it is not one SELECT over one FROM item");
        };
        if source.joins.iter().any(|join| {
            join.global
                || !matches!(
                    join.join_operator,
                    JoinOperator::Join(_)
                        | JoinOperator::Inner(_)
                        | JoinOperator::Left(_)
                        | JoinOperator::LeftOuter(_)
                )
        }) {
            return Err("it joins by something other than INNER or LEFT");
        }
        // Every qualified name that resolves in the outer scope. A name the
        // subquery resolves itself is also collected when an outer relation
        // answers to it; the extra column is carried and never read.
        let mut relations: Vec<(String, Vec<BoundColumn>)> = Vec::new();
        let mut refused = false;
        let flow: ControlFlow<()> = sqlparser::ast::visit_expressions(query, |node| {
            if let Expr::CompoundIdentifier(parts) = node
                && parts.len() == 2
                && let Ok(BoundExpr {
                    kind: BoundExprKind::Column(column),
                    ..
                }) = bind_expr(node, visible, None)
            {
                if column.enum_labels.is_some() || column.geometry || column.bit_width.is_some() {
                    refused = true;
                    return ControlFlow::Break(());
                }
                let position = relations
                    .iter()
                    .position(|(name, _)| name.eq_ignore_ascii_case(&column.relation_name))
                    .unwrap_or_else(|| {
                        relations.push((column.relation_name.clone(), Vec::new()));
                        relations.len() - 1
                    });
                let columns = &mut relations[position].1;
                if !columns.iter().any(|existing| {
                    existing.table_id == column.table_id && existing.column_id == column.column_id
                }) {
                    columns.push(column);
                }
            }
            ControlFlow::Continue(())
        });
        if refused || flow.is_break() {
            return Err("it reads an ENUM, BIT or spatial outer column");
        }
        if relations.is_empty() {
            return Err("it names no outer column by its relation");
        }
        if source
            .joins
            .iter()
            .any(|join| pairs_by_name(join, &relations))
        {
            return Err("it joins by column names the outer rows have too");
        }
        // From here on what is written means the same wherever it is put.
        let text = query;
        let mut settled = query.clone();
        let keys = match settled.order_by.as_mut().map(|order| &mut order.kind) {
            Some(OrderByKind::Expressions(keys)) => keys.as_mut_slice(),
            _ => &mut [],
        };
        let one_select = "it is not one SELECT over one FROM item";
        let SetExpr::Select(select) = settled.body.as_mut() else {
            return Err(one_select);
        };
        self.settle_names(select, keys, ctes, &relations)?;
        let query = &settled;
        let SetExpr::Select(inner) = query.body.as_ref() else {
            return Err(one_select);
        };
        let source = inner.from.first().ok_or(one_select)?;
        let projected = projected.and_then(|_| match inner.projection.first() {
            Some(SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. }) => {
                Some(expr)
            }
            _ => None,
        });
        // With no WHERE the outer rows can still be joined on, by an
        // equality an inner join's ON holds.
        let selection = inner.selection.as_ref();

        let database_id = DatabaseId::new(u64::MAX);
        let mut scoped_ctes = ctes.to_vec();
        let mut described = Vec::with_capacity(relations.len());
        let mut factors = Vec::with_capacity(relations.len());
        for (index, (relation, columns)) in relations.iter().enumerate() {
            let table_id = self.next_derived_id.get();
            self.next_derived_id.set(table_id.saturating_sub(1));
            let table_id = TableId::new(table_id);
            let name = format!("<outer-rows-{index}>");
            let mut served = vec![BoundColumn {
                database_id,
                table_id,
                column_id: 1,
                relation_name: relation.clone(),
                name: ORDINAL_COLUMN.to_owned(),
                data_type: DataType::UInt64,
                nullable: false,
                collation: None,
                enum_labels: None,
                geometry: false,
                timestamp: false,
                binary_width: None,
                bit_width: None,
                float_decimals: None,
                outer: false,
                scope_depth: 0,
                using_shadowed: false,
                declared_set: false,
            }];
            for (offset, column) in columns.iter().enumerate() {
                served.push(BoundColumn {
                    database_id,
                    table_id,
                    column_id: u32::try_from(offset + 2)
                        .map_err(|_| "it reads too many outer columns")?,
                    outer: false,
                    scope_depth: 0,
                    using_shadowed: false,
                    declared_set: false,
                    ..column.clone()
                });
            }
            scoped_ctes.push(BoundCte {
                name: name.clone(),
                column_names: Vec::new(),
                // Never read: a working table is scanned, not inlined.
                query: super::SharedInput::new(bound.clone()),
                working: Some(BoundTable {
                    database_id,
                    table_id,
                    database_name: String::new(),
                    table_name: name.clone(),
                    relation_name: relation.clone(),
                    schema_version: 0,
                    columns: served,
                    row_count: None,
                    estimated_rows: None,
                    key_column_ids: Vec::new(),
                    column_statistics: None,
                    input: None,
                    lateral: false,
                    json_table: None,
                }),
            });
            factors.push(TableFactor::Table {
                name: ObjectName::from(vec![Ident::with_quote('`', name)]),
                alias: Some(TableAlias {
                    explicit: true,
                    name: Ident::with_quote('`', relation.clone()),
                    columns: Vec::new(),
                    at: None,
                }),
                args: None,
                with_hints: Vec::new(),
                version: None,
                with_ordinality: false,
                partitions: Vec::new(),
                json_path: None,
                sample: None,
                index_hints: Vec::new(),
            });
            described.push(OuterSetRelation {
                table_id,
                columns: columns.clone(),
            });
        }
        let ordinal = |relation: &str| {
            Expr::CompoundIdentifier(vec![
                Ident::with_quote('`', relation.to_owned()),
                Ident::with_quote('`', ORDINAL_COLUMN.to_owned()),
            ])
        };
        let first_ordinal = ordinal(&relations[0].0);

        let unbound = "its outer rows or first table do not bind beside each other";
        let outer_scope = factors
            .iter()
            .map(|factor| self.bind_table(factor, &scoped_ctes, None))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| unbound)?;
        let first_table = self
            .bind_table(&source.relation, ctes, None)
            .map_err(|_| unbound)?;
        let mut joins = Vec::with_capacity(factors.len() + source.joins.len());
        for (index, factor) in factors.iter().enumerate().skip(1) {
            joins.push(inner_join(
                factor.clone(),
                Expr::BinaryOp {
                    left: Box::new(ordinal(&relations[index].0)),
                    op: BinaryOperator::Eq,
                    right: Box::new(first_ordinal.clone()),
                },
            ));
        }

        // Conjuncts the first inner table can take as its join condition:
        // they read it and the outer relations and nothing else.
        let conjuncts = selection.map(split_and_conjuncts).unwrap_or_default();
        let mut base_scope = outer_scope.clone();
        base_scope.push(first_table.clone());
        let (joined, kept): (Vec<&Expr>, Vec<&Expr>) = conjuncts
            .iter()
            .copied()
            .partition(|conjunct| binds(conjunct, &base_scope));
        let first_connects = joined
            .iter()
            .any(|conjunct| connects(conjunct, &outer_scope, &first_table));
        // A lookup over a single table is the hash index's.
        if matches!(shape, Shape::First) && source.joins.is_empty() {
            return Err("it is a first-row lookup over one table, which the hash index answers");
        }
        let kept = if first_connects {
            joins.push(inner_join(
                source.relation.clone(),
                and_all(&joined).ok_or(unbound)?,
            ));
            joins.extend(source.joins.iter().cloned());
            kept
        } else if let Some(kept) =
            self.connect_inner_chain(source, &conjuncts, &outer_scope, ctes, &mut joins)
        {
            kept
        } else if joined.is_empty() || matches!(shape, Shape::Rows) {
            // With nothing to join the first inner table on, every outer
            // row would pair with every row of it. The per-row path, which
            // shares answers between equal outer values, is the better plan
            // for that.
            return Err("no equality joins its tables to the outer rows");
        } else {
            joins.push(inner_join(
                source.relation.clone(),
                and_all(&joined).ok_or(unbound)?,
            ));
            joins.extend(source.joins.iter().cloned());
            kept
        };

        let from = TableWithJoins {
            relation: factors[0].clone(),
            joins,
        };
        let rebound = "its form does not bind";
        // An outer column beside an aggregate is one value for each ordinal,
        // which is not plain to see in the form. The subquery as written is
        // bound already, by the session's own rule.
        let grouped_freely = crate::ParseMode {
            permissive_grouping: true,
            ..crate::session_parse_mode()
        };
        let (set_bound, kind) = match (shape, projected) {
            (Shape::First, Some(projected)) => {
                let order = query.order_by.as_ref().ok_or(rebound)?;
                // The first row of each outer row's ordering: rank the joined
                // rows within their ordinal and keep rank one.
                let mut ranked = query.clone();
                ranked.order_by = None;
                ranked.limit_clause = None;
                let SetExpr::Select(select) = ranked.body.as_mut() else {
                    return Err(rebound);
                };
                let rank = rank_expression(order, &select.projection, &first_ordinal)?;
                select.from = vec![from];
                select.selection = and_all(&kept);
                select.projection = [
                    (first_ordinal, "ordinal"),
                    (projected.clone(), "value"),
                    (rank, "rank"),
                ]
                .map(|(expr, name)| SelectItem::ExprWithAlias {
                    expr,
                    alias: Ident::with_quote('`', name),
                })
                .to_vec();
                let set_bound = self
                    .bind_query(&first_ranks(ranked).ok_or(rebound)?, &scoped_ctes)
                    .map_err(|_| rebound)?;
                if !set_bound.aggregates.is_empty() || !set_bound.group_by.is_empty() {
                    return Err(rebound);
                }
                (set_bound, OuterSetKind::Value)
            }
            (Shape::Aggregate, Some(projected)) => {
                let mut set_query = query.clone();
                let SetExpr::Select(select) = set_query.body.as_mut() else {
                    return Err(rebound);
                };
                select.from = vec![from];
                select.selection = and_all(&kept);
                select.projection = vec![
                    SelectItem::ExprWithAlias {
                        expr: first_ordinal.clone(),
                        alias: Ident::new("ordinal"),
                    },
                    SelectItem::ExprWithAlias {
                        expr: projected.clone(),
                        alias: Ident::new("value"),
                    },
                ];
                select.group_by = GroupByExpr::Expressions(vec![first_ordinal], Vec::new());
                let set_bound = crate::with_parse_mode(grouped_freely, || {
                    self.bind_query(&set_query, &scoped_ctes)
                })
                .map_err(|_| rebound)?;
                if set_bound.aggregates.is_empty() || set_bound.group_by.len() != 1 {
                    return Err(rebound);
                }
                (set_bound, OuterSetKind::Value)
            }
            (Shape::Rows, projected) => {
                let mut set_query = query.clone();
                let SetExpr::Select(select) = set_query.body.as_mut() else {
                    return Err(rebound);
                };
                let value = match projected {
                    Some(projected) => projected.clone(),
                    None => crate::parse_expression("1").map_err(|_| rebound)?,
                };
                select.from = vec![from];
                select.selection = and_all(&kept);
                select.projection = vec![
                    SelectItem::ExprWithAlias {
                        expr: first_ordinal,
                        alias: Ident::new("ordinal"),
                    },
                    SelectItem::ExprWithAlias {
                        expr: value,
                        alias: Ident::new("value"),
                    },
                ];
                let set_bound = self
                    .bind_query(&set_query, &scoped_ctes)
                    .map_err(|_| rebound)?;
                if !set_bound.aggregates.is_empty()
                    || !set_bound.group_by.is_empty()
                    || !set_bound.windows.is_empty()
                    || set_bound.distinct != bound.distinct
                    || set_bound.limit.is_some()
                {
                    return Err(rebound);
                }
                let kind = if projected.is_some() {
                    OuterSetKind::Members
                } else {
                    OuterSetKind::Presence
                };
                (set_bound, kind)
            }
            (Shape::Aggregate | Shape::First, None) => {
                return Err("its select list is not one expression");
            }
        };
        if set_bound.projection.len() != 2
            || set_bound.hidden_sort_columns != 0
            || !set_bound.union_all.is_empty()
            || !set_bound.set_ops.is_empty()
        {
            return Err(rebound);
        }
        Ok(OuterSetQuery {
            query: set_bound,
            kind,
            text: text.to_string(),
            relations: described,
            varies_over_nothing: !bound.aggregates.is_empty()
                && bound
                    .projection
                    .iter()
                    .any(|item| over_nothing(&item.expr, &bound.aggregates) == OverNothing::Varies),
        })
    }

    /// Writes an all-INNER join chain in the order equalities connect it to
    /// the outer rows: each table joins on every conjunct that reads only
    /// it and the relations before it, the first of them an equality with
    /// those relations. Returns the conjuncts no join took, for WHERE;
    /// `None` when a join is not INNER with an ON condition or some table
    /// is connected by no equality.
    fn connect_inner_chain<'a>(
        &self,
        source: &'a TableWithJoins,
        conjuncts: &[&'a Expr],
        outer_scope: &[BoundTable],
        ctes: &[BoundCte],
        joins: &mut Vec<Join>,
    ) -> Option<Vec<&'a Expr>> {
        let mut pool: Vec<Option<&Expr>> = conjuncts.iter().copied().map(Some).collect();
        let mut tables = vec![(
            &source.relation,
            self.bind_table(&source.relation, ctes, None).ok()?,
        )];
        for join in &source.joins {
            match &join.join_operator {
                JoinOperator::Join(constraint) | JoinOperator::Inner(constraint) => {
                    match constraint {
                        JoinConstraint::On(condition) => {
                            pool.extend(split_and_conjuncts(condition).into_iter().map(Some));
                        }
                        JoinConstraint::None => {}
                        _ => return None,
                    }
                }
                _ => return None,
            }
            tables.push((
                &join.relation,
                self.bind_table(&join.relation, ctes, None).ok()?,
            ));
        }
        let mut placed = outer_scope.to_vec();
        let mut ordered = Vec::with_capacity(tables.len());
        while !tables.is_empty() {
            let next = tables.iter().position(|(_, table)| {
                pool.iter()
                    .flatten()
                    .any(|conjunct| connects(conjunct, &placed, table))
            })?;
            let (factor, table) = tables.remove(next);
            placed.push(table);
            let mut taken = Vec::new();
            for slot in &mut pool {
                if let Some(conjunct) = slot
                    && binds(conjunct, &placed)
                {
                    taken.push(*conjunct);
                    *slot = None;
                }
            }
            ordered.push(inner_join(factor.clone(), and_all(&taken)?));
        }
        joins.extend(ordered);
        Some(pool.into_iter().flatten().collect())
    }
}
