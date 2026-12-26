mod branch_filter;
mod calendar_copy;
mod collation_identity;
pub use calendar_copy::COPY_CHECK as CALENDAR_COPY_CHECK;
mod dependency;
mod function;
mod index_read;
pub use index_read::with_source_indexes;
mod json_table;
mod keyed_branch;
mod outer_aggregate;
mod outer_set;
mod pre_aggregate;
mod rollup;
mod row;
mod session_database;
mod settled_names;

use function::{
    bind_between, bind_case, bind_cast, bind_convert, bind_in_list, bind_interval_arithmetic,
    bind_like, bind_scalar, bind_scalar_function, bind_window_function,
    ensure_supported_text_collation,
};

use std::{cell::Cell, fmt, sync::Arc};

use pintail_catalog::{CatalogSnapshot, DatabaseEntry, TableEntry};
use pintail_types::{DataType, Value};
use sqlparser::ast::{
    BinaryOperator, CastKind, CeilFloorKind, DateTimeField, Distinct, DuplicateTreatment, Expr,
    Function, FunctionArg, FunctionArgExpr, FunctionArguments, GroupByExpr, Ident, Join,
    JoinConstraint, JoinOperator, LimitClause, ObjectName, OrderByKind, Query, Select, SelectItem,
    SelectItemQualifiedWildcardKind, SetExpr, SetOperator, SetQuantifier, Spanned, Statement,
    TableAlias, TableFactor, TableWithJoins, UnaryOperator, Value as SqlValue,
    WildcardAdditionalOptions,
};

use crate::bound::{
    AggregateFunction, BinaryOp, BoundAggregate, BoundColumn, BoundExpr, BoundExprKind,
    BoundFrameBound, BoundFrameOffset, BoundFrom, BoundJoin, BoundJoinKind, BoundLimit,
    BoundOrderKey, BoundProjection, BoundQuery, BoundRecursive, BoundSetOpKind, BoundTable,
    BoundWindow, BoundWindowFrame, BoundWindowOrderKey, DEFAULT_TEXT_COLLATION, DatePart,
    IntervalUnit, ScalarFunction, UnaryOp, WindowFunction,
};

/// Binds parsed SQL against one immutable catalog view.
pub struct Binder<'catalog> {
    catalog: &'catalog CatalogSnapshot,
    current_database: Option<&'catalog str>,
    next_derived_id: Cell<u64>,
    /// Relations visible only to expressions in this query. They are never
    /// added to its FROM plan; their columns carry `outer = true`.
    outer_tables: Vec<BoundTable>,
    /// The statement's text, when the caller has it. `MySQL` names an
    /// unaliased output column by the exact text the user typed for it -
    /// `floor(5.5)`, `round(5.64,1)` - and only the text can reproduce that.
    source: Option<&'catalog str>,
}

#[derive(Clone)]
struct BoundCte {
    name: String,
    column_names: Vec<String>,
    /// The body, as every table that reads it shares it.
    query: SharedInput,
    /// Recursive self-reference target: scans of this table read the
    /// working delta instead of inlining the CTE body.
    working: Option<BoundTable>,
}

/// A query ready to be the input of tables.
#[derive(Clone)]
struct SharedInput {
    query: Arc<BoundQuery>,
    /// The columns that hand on the instant a TIMESTAMP stores.
    instants: Vec<bool>,
}

impl SharedInput {
    /// Makes a bound query the input of the tables that will read it.
    fn new(mut input: BoundQuery) -> Self {
        // ORDER BY over an unprojected column appends hidden trailing sort
        // columns that the sort trims after ordering; they are not part of
        // the derived table's row, so they get no column here.
        let visible = input
            .projection
            .len()
            .saturating_sub(input.hidden_sort_columns);
        // A TIMESTAMP leaves a derived table as the instant it stores and
        // is read in the session's zone by whoever selects it, so ordering,
        // grouping and comparing outside still see instants. Branches of a
        // set operation must agree on what they carry: they carry instants
        // when every branch reads a stored TIMESTAMP there and the mode
        // keeps instants in the union's copy, and the reading otherwise.
        let mut instants = vec![false; visible];
        if input.union_all.is_empty() && input.set_ops.is_empty() && input.recursive.is_none() {
            for (index, projection) in input.projection.iter_mut().take(visible).enumerate() {
                if let Some(stored) = stored_instant(&projection.expr).cloned() {
                    projection.expr = stored;
                    instants[index] = true;
                }
            }
        } else if input.recursive.is_none()
            && !crate::session_parse_mode().copies_temporals_by_reading()
        {
            for (index, carried) in instants.iter_mut().enumerate() {
                if branches_read_instants(&input, index) {
                    carry_branch_instants(&mut input, index);
                    *carried = true;
                }
            }
        }
        input.levels = input.plan_levels();
        Self {
            query: Arc::new(input),
            instants,
        }
    }
}

type SubqueryResolver<'resolver> = dyn Fn(&Query) -> Result<BoundQuery, BindError> + 'resolver;
type ProjectionSubqueryResolver<'resolver> =
    dyn Fn(&Query, &[BoundColumn]) -> Result<BoundQuery, BindError> + 'resolver;

impl<'catalog> Binder<'catalog> {
    /// Constructs a binder with an optional current database.
    #[must_use]
    pub const fn new(
        catalog: &'catalog CatalogSnapshot,
        current_database: Option<&'catalog str>,
    ) -> Self {
        Self {
            catalog,
            current_database,
            next_derived_id: Cell::new(u64::MAX),
            outer_tables: Vec::new(),
            source: None,
        }
    }

    /// Supplies the statement text the AST was parsed from, so unaliased
    /// output columns can be named the way `MySQL` names them.
    #[must_use]
    pub const fn with_source(mut self, source: &'catalog str) -> Self {
        self.source = Some(source);
        self
    }

    fn bind_subquery(
        &self,
        query: &Query,
        ctes: &[BoundCte],
        visible_tables: &[BoundTable],
    ) -> Result<BoundQuery, BindError> {
        let mut outer_tables = visible_tables.to_vec();
        for table in &mut outer_tables {
            for column in &mut table.columns {
                column.outer = true;
                column.scope_depth = column.scope_depth.saturating_add(1);
            }
        }
        let nested = Self {
            catalog: self.catalog,
            current_database: self.current_database,
            next_derived_id: Cell::new(self.next_derived_id.get()),
            outer_tables,
            source: self.source,
        };
        let result = nested.bind_query(query, ctes);
        self.next_derived_id.set(nested.next_derived_id.get());
        let mut bound = result?;
        match self.outer_set_form(query, ctes, visible_tables, &bound) {
            Ok(form) => bound.outer_set = Some(std::sync::Arc::new(form)),
            Err(reason) => bound.outer_set_refusal = Some(reason),
        }
        Ok(bound)
    }

    fn bind_subquery_outputs(
        &self,
        query: &Query,
        ctes: &[BoundCte],
        visible_tables: &[BoundTable],
        columns: &[BoundColumn],
    ) -> Result<BoundQuery, BindError> {
        let mut scope = visible_tables.to_vec();
        for column in columns {
            scope.push(BoundTable {
                database_id: column.database_id,
                table_id: column.table_id,
                database_name: String::new(),
                table_name: column.relation_name.clone(),
                relation_name: column.relation_name.clone(),
                schema_version: 0,
                columns: vec![column.clone()],
                row_count: None,
                estimated_rows: None,
                key_column_ids: Vec::new(),
                column_statistics: None,
                input: None,
                lateral: false,
                json_table: None,
            });
        }
        self.bind_subquery(query, ctes, &scope)
    }

    /// Resolves and type-checks a parsed query statement.
    ///
    /// # Errors
    ///
    /// Returns an explicit catalog, ambiguity, type, literal, or unsupported
    /// syntax error. Only query statements are accepted by this entry point.
    pub fn bind(&self, statement: &Statement) -> Result<BoundQuery, BindError> {
        /// The tokens of a long text are not kept behind its binding.
        struct Forget;
        impl Drop for Forget {
            fn drop(&mut self) {
                SOURCE_TOKENS.with(|kept| {
                    kept.borrow_mut()
                        .take_if(|kept| kept.sql.len() > KEPT_TOKENS_OF);
                });
            }
        }
        let _forget = Forget;
        let Statement::Query(query) = statement else {
            return Err(BindError::UnsupportedStatement(statement.to_string()));
        };
        let named = session_database::rewrite(query, self.current_database);
        let mut bound = self.bind_query(named.as_ref().unwrap_or(query), &[])?;
        within_levels(bound.plan_levels())?;
        deduplicate_union_by_instants(&mut bound);
        // sql_select_limit caps a statement's own result when the statement
        // sets no LIMIT; subqueries and a written LIMIT are untouched.
        if bound.limit.is_none()
            && let Some(count) = crate::bound::session_select_limit()
        {
            bound.limit = Some(BoundLimit { offset: 0, count });
        }
        // Each expression was checked for a single supported collation as it
        // was bound. This resolves the query as a whole, which is the level
        // the executor works at: one comparison rule for the whole plan. A
        // query whose filter is general_ci and whose ORDER BY is 0900_ai_ci
        // passes every per-expression check and still has no single answer.
        bound.text_collation = resolve_query_collation(&bound.source_collations())?;
        Ok(bound)
    }

    /// `SELECT * ... GROUP BY ... WITH ROLLUP` over one base table, with the
    /// `*` written out as its columns. The rollup rewrite turns a rolled-up
    /// key into NULL wherever the select list names it, and a `*` names
    /// nothing: the subtotal rows showed a group's value in the key column.
    fn rollup_wildcard_expanded(&self, query: &Query, outer_ctes: &[BoundCte]) -> Option<Query> {
        let SetExpr::Select(select) = query.body.as_ref() else {
            return None;
        };
        let GroupByExpr::Expressions(_, modifiers) = &select.group_by else {
            return None;
        };
        if modifiers.is_empty()
            || query.with.is_some()
            || !select.projection.iter().any(|item| {
                matches!(
                    item,
                    SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(..)
                )
            })
        {
            return None;
        }
        let [
            TableWithJoins {
                relation:
                    TableFactor::Table {
                        name, args: None, ..
                    },
                joins,
            },
        ] = select.from.as_slice()
        else {
            return None;
        };
        if !joins.is_empty() {
            return None;
        }
        if let Ok([single]) = object_name_parts(name).as_deref()
            && outer_ctes
                .iter()
                .any(|cte| cte.name.eq_ignore_ascii_case(single))
        {
            return None;
        }
        let (_, table) = self.resolve_table(name).ok()?;
        let columns = table
            .schema()
            .columns()
            .iter()
            .map(|column| {
                let name = column.name();
                let plain = name
                    .chars()
                    .all(|letter| letter.is_ascii_alphanumeric() || letter == '_')
                    && !name.starts_with(|first: char| first.is_ascii_digit());
                SelectItem::UnnamedExpr(Expr::Identifier(if plain {
                    Ident::new(name)
                } else {
                    Ident::with_quote('`', name)
                }))
            })
            .collect::<Vec<_>>();
        let mut expanded = query.clone();
        let SetExpr::Select(select) = expanded.body.as_mut() else {
            return None;
        };
        select.projection = std::mem::take(&mut select.projection)
            .into_iter()
            .flat_map(|item| match item {
                // One table is read, so a qualified `*` can only be its own.
                SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(..) => columns.clone(),
                other => vec![other],
            })
            .collect();
        Some(expanded)
    }

    /// Binds the grouped branches a `WITH ROLLUP` query was rewritten into.
    fn bind_rollup(
        &self,
        query: &Query,
        rollup: &rollup::Rewritten,
        outer_ctes: &[BoundCte],
    ) -> Result<BoundQuery, BindError> {
        // MySQL computes a rollup by sorting the rows and totalling
        // each run, with no intermediate copy of the grouped values,
        // so its groups are always instants.
        struct Restore(bool);
        impl Drop for Restore {
            fn drop(&mut self) {
                ROLLUP_GROUPING.set(self.0);
            }
        }
        let _restore = Restore(ROLLUP_GROUPING.replace(true));
        let mut bound = self.bind_query(&rollup.query, outer_ctes)?;
        // The hidden key columns have to be the last ones, with nothing
        // after them: an ORDER BY that needed a hidden column of its own
        // would have added it to the first branch alone.
        let hidden = rollup::hidden_names(rollup.hidden / 2).collect::<Vec<_>>();
        let in_place = bound
            .projection
            .len()
            .checked_sub(rollup.hidden)
            .is_some_and(|start| {
                bound.projection[start..]
                    .iter()
                    .map(|item| item.name.as_str())
                    .eq(hidden.iter().map(String::as_str))
            });
        if !in_place || bound.hidden_sort_columns != 0 {
            return Err(BindError::InvalidOrderBy(query.to_string()));
        }
        // The groups come out in the order of their instants: a hidden
        // key that reads a TIMESTAMP sorts by what it stores.
        let start = bound.projection.len() - rollup.hidden;
        for value in (start + 1..bound.projection.len()).step_by(2) {
            carry_branch_instants(&mut bound, value);
        }
        bound.hidden_sort_columns = rollup.hidden;
        Ok(bound)
    }

    fn bind_query(&self, query: &Query, outer_ctes: &[BoundCte]) -> Result<BoundQuery, BindError> {
        crate::planning::check();
        if query.fetch.is_some()
            || !query.locks.is_empty()
            || query.for_clause.is_some()
            || query.settings.is_some()
            || query.format_clause.is_some()
            || !query.pipe_operators.is_empty()
        {
            return Err(BindError::UnsupportedQueryClause(query.to_string()));
        }
        let expanded = self.rollup_wildcard_expanded(query, outer_ctes);
        let query = expanded.as_ref().unwrap_or(query);
        if let Some(rollup) = rollup::rewrite(query, self.source)? {
            return self.bind_rollup(query, &rollup, outer_ctes);
        }

        let mut ctes = outer_ctes.to_vec();
        if let Some(with) = &query.with {
            for cte in &with.cte_tables {
                if cte.from.is_some() || cte.materialized.is_some() {
                    return Err(BindError::UnsupportedQueryClause(cte.to_string()));
                }
                if ctes
                    .iter()
                    .any(|existing| existing.name.eq_ignore_ascii_case(&cte.alias.name.value))
                {
                    return Err(BindError::DuplicateRelation(cte.alias.name.value.clone()));
                }
                // Under WITH RECURSIVE, a CTE that fails to bind normally
                // (its body references itself) binds as a recursive
                // fixpoint instead.
                // A body that reads the CTE's own name is the fixpoint even
                // when a table of that name exists: under RECURSIVE the name
                // is the CTE's inside its own body, and binding it normally
                // read the table instead.
                let normally = if with.recursive && reads_own_name(cte) {
                    self.bind_recursive_cte(cte, &ctes)
                        .or_else(|_| self.bind_query(&cte.query, &ctes))
                } else {
                    self.bind_query(&cte.query, &ctes)
                };
                let bound = match normally {
                    Ok(bound) => bound,
                    Err(error) if with.recursive => {
                        self.bind_recursive_cte(cte, &ctes).map_err(|_| error)?
                    }
                    Err(error) => return Err(error),
                };
                let produced = bound.projection.len() - bound.hidden_sort_columns;
                if !cte.alias.columns.is_empty() && cte.alias.columns.len() != produced {
                    return Err(BindError::IncompatibleSetOperation(format!(
                        "CTE {} declares {} columns but produces {}",
                        cte.alias.name.value,
                        cte.alias.columns.len(),
                        produced
                    )));
                }
                let query = SharedInput::new(bound);
                // Each may read the one before it.
                within_levels(query.query.levels)?;
                ctes.push(BoundCte {
                    name: cte.alias.name.value.clone(),
                    column_names: cte
                        .alias
                        .columns
                        .iter()
                        .map(|column| column.name.value.clone())
                        .collect(),
                    query,
                    working: None,
                });
            }
        }

        let mut bound = self.bind_set_expr(&query.body, &ctes)?;
        if matches!(query.body.as_ref(), SetExpr::Query(_))
            && (bound.limit.is_some() || !bound.order_by.is_empty())
        {
            bound = self.wrap_set_operand(bound);
        }
        let scope = expression_scope(&bound.tables, &self.outer_tables);
        let resolve_subquery = |query: &Query, columns: &[BoundColumn]| {
            self.bind_subquery_outputs(query, &ctes, &scope, columns)
        };
        // A table value constructor's own ORDER BY is read and not applied:
        // `MySQL` returns the rows as written, and LIMIT counts from there.
        if !matches!(query.body.as_ref(), SetExpr::Values(_)) {
            bind_order_by(
                self.source,
                query,
                &mut bound,
                &self.outer_tables,
                &resolve_subquery,
                &self.next_derived_id,
            )?;
        }
        bound.limit = query.limit_clause.as_ref().map(bind_limit).transpose()?;
        calendar_copy::check_copies(&mut bound);
        let bound = pre_aggregate::apply(bound, |table, relation, input| {
            self.bind_derived_table(table, relation, &[], input)
        });
        let bound = keyed_branch::apply(bound, |table, relation, input| {
            self.bind_derived_table(table, relation, &[], input)
        });
        Ok(bound)
    }

    /// Binds one `WITH RECURSIVE` CTE whose body is `anchor UNION [ALL]
    /// member`. The anchor binds without the CTE in scope and fixes the
    /// column layout; the member binds against a synthetic working table
    /// and re-executes per iteration. Canonical restrictions apply —
    /// aggregates, windows, DISTINCT, GROUP BY, ORDER BY, LIMIT, and
    /// nested set chains reject, and the member must scan the working
    /// table exactly once.
    #[allow(clippy::too_many_lines)] // linear anchor->working->member validation sequence
    fn bind_recursive_cte(
        &self,
        cte: &sqlparser::ast::Cte,
        ctes: &[BoundCte],
    ) -> Result<BoundQuery, BindError> {
        let unsupported = || BindError::UnsupportedQueryClause(cte.to_string());
        let query = &cte.query;
        if query.order_by.is_some() || query.with.is_some() || query.fetch.is_some() {
            return Err(unsupported());
        }
        // The UNION chain splits into anchors, which do not read the CTE and
        // come first, and recursive members, which do; every link in it must
        // agree on ALL or DISTINCT.
        let mut operands = Vec::new();
        let mut quantifiers = Vec::new();
        flatten_union(query.body.as_ref(), &mut operands, &mut quantifiers);
        let distinct = match quantifiers.as_slice() {
            [] => return Err(unsupported()),
            [first, rest @ ..] => {
                let all = matches!(first, SetQuantifier::All);
                if rest
                    .iter()
                    .any(|quantifier| matches!(quantifier, SetQuantifier::All) != all)
                {
                    return Err(unsupported());
                }
                !all
            }
        };
        let name = &cte.alias.name.value;
        let anchors = operands
            .iter()
            .take_while(|operand| !set_expr_reads_relation(operand, name))
            .count();
        if anchors == 0
            || anchors == operands.len()
            || operands[anchors..]
                .iter()
                .any(|operand| !set_expr_reads_relation(operand, name))
        {
            return Err(unsupported());
        }
        let chain = |operands: &[&SetExpr]| {
            operands
                .iter()
                .map(|operand| (*operand).clone())
                .reduce(|left, right| SetExpr::SetOperation {
                    op: SetOperator::Union,
                    set_quantifier: if distinct {
                        SetQuantifier::Distinct
                    } else {
                        SetQuantifier::All
                    },
                    left: Box::new(left),
                    right: Box::new(right),
                })
        };
        let (Some(left), Some(right)) = (chain(&operands[..anchors]), {
            // Members run as one UNION ALL over the delta; a DISTINCT CTE
            // deduplicates what they produce against every row so far.
            operands[anchors..]
                .iter()
                .map(|operand| (*operand).clone())
                .reduce(|left, right| SetExpr::SetOperation {
                    op: SetOperator::Union,
                    set_quantifier: SetQuantifier::All,
                    left: Box::new(left),
                    right: Box::new(right),
                })
        }) else {
            return Err(unsupported());
        };
        let mut anchor = self.bind_set_expr(&left, ctes)?;
        // A lone anchor that sorts by a column it does not select holds that
        // column too, and the working table has the selected ones only.
        if anchor.hidden_sort_columns != 0 {
            anchor = self.wrap_set_operand(anchor);
        }
        if !cte.alias.columns.is_empty() && cte.alias.columns.len() != anchor.projection.len() {
            return Err(unsupported());
        }
        // A lone anchor went through no union, and the recursion is one.
        for projection in &mut anchor.projection {
            without_declared_order(&mut projection.expr);
        }

        // The working table carries the anchor's layout under the CTE name;
        // recursive scans of it read the previous iteration's delta.
        let table_id = self.next_derived_id.get();
        self.next_derived_id.set(table_id.saturating_sub(1));
        let table_id = pintail_catalog::TableId::new(table_id);
        let database_id = pintail_catalog::DatabaseId::new(u64::MAX);
        let columns = anchor
            .projection
            .iter()
            .enumerate()
            .map(|(index, projection)| BoundColumn {
                database_id,
                table_id,
                column_id: u32::try_from(index + 1).unwrap_or(u32::MAX - 3),
                relation_name: cte.alias.name.value.clone(),
                name: cte.alias.columns.get(index).map_or_else(
                    || projection.name.clone(),
                    |column| column.name.value.clone(),
                ),
                data_type: projection.expr.data_type.unwrap_or(DataType::Utf8),
                nullable: true,
                collation: anchor.result_collation(&projection.expr),
                enum_labels: None,
                geometry: false,
                timestamp: false,
                binary_width: anchor.result_binary_width(&projection.expr),
                bit_width: anchor.output_bit_width(index),
                float_decimals: projection.expr.numeric_decimals(&anchor.aggregates),
                outer: false,
                scope_depth: 0,
                using_shadowed: false,
                declared_set: false,
            })
            .collect();
        let working = BoundTable {
            database_id,
            table_id,
            database_name: String::new(),
            table_name: cte.alias.name.value.clone(),
            relation_name: cte.alias.name.value.clone(),
            schema_version: 0,
            columns,
            row_count: None,
            estimated_rows: None,
            key_column_ids: Vec::new(),
            column_statistics: None,
            input: None,
            lateral: false,
            json_table: None,
        };
        let mut scope = ctes.to_vec();
        scope.push(BoundCte {
            name: cte.alias.name.value.clone(),
            column_names: cte
                .alias
                .columns
                .iter()
                .map(|column| column.name.value.clone())
                .collect(),
            // Never read: a working table is scanned, not inlined.
            query: SharedInput::new(anchor.clone()),
            working: Some(working.clone()),
        });

        let member = self.bind_set_expr(&right, &scope)?;
        let branches = std::iter::once(&member)
            .chain(&member.union_all)
            .collect::<Vec<_>>();
        for branch in &branches {
            let canonical = branch.recursive.is_none()
                && branch.set_ops.is_empty()
                && !branch.union_distinct
                && branch.aggregates.is_empty()
                && branch.windows.is_empty()
                && !branch.distinct
                && branch.group_by.is_empty()
                && branch.having.is_none()
                && branch.order_by.is_empty()
                && branch.limit.is_none()
                && branch.projection.len() == anchor.projection.len();
            if !canonical {
                return Err(unsupported());
            }
            // Each member reads the working table exactly once, as MySQL
            // requires of every recursive query block.
            let references = branch
                .tables
                .iter()
                .filter(|table| table.table_id == table_id && table.database_id == database_id)
                .count();
            if references != 1 {
                return Err(unsupported());
            }
            // Iteration deltas append to batches typed by the anchor layout,
            // so member columns must already execute as the same storage type.
            for (anchor_item, member_item) in anchor.projection.iter().zip(&branch.projection) {
                let compatible = match (anchor_item.expr.data_type, member_item.expr.data_type) {
                    (Some(anchor_type), Some(member_type)) => {
                        anchor_type.storage_type() == member_type.storage_type()
                    }
                    (Some(_) | None, None) => true,
                    (None, Some(_)) => false,
                };
                if !compatible {
                    return Err(unsupported());
                }
            }
        }
        if distinct && has_json_projection(&anchor) {
            return Err(unsupported());
        }
        let limit = query.limit_clause.as_ref().map(bind_limit).transpose()?;
        anchor.recursive = Some(Box::new(BoundRecursive {
            database_id,
            table_id,
            member,
            distinct,
            limit,
        }));
        Ok(anchor)
    }

    fn bind_set_expr(
        &self,
        expression: &SetExpr,
        ctes: &[BoundCte],
    ) -> Result<BoundQuery, BindError> {
        let _descent = descend()?;
        match expression {
            SetExpr::Select(select) => self.bind_select(select, ctes),
            SetExpr::Query(query) => self.bind_query(query, ctes),
            SetExpr::SetOperation {
                left,
                op: SetOperator::Union,
                set_quantifier:
                    quantifier @ (SetQuantifier::All | SetQuantifier::Distinct | SetQuantifier::None),
                right,
            } => {
                // A chain of UNIONs is a tree as deep as it is long on its
                // left, so it is gone down in a loop.
                let mut later = vec![(quantifier, right)];
                let mut first = left;
                while let SetExpr::SetOperation {
                    left,
                    op: SetOperator::Union,
                    set_quantifier:
                        quantifier
                        @ (SetQuantifier::All | SetQuantifier::Distinct | SetQuantifier::None),
                    right,
                } = first.as_ref()
                {
                    later.push((quantifier, right));
                    first = left;
                }
                let mut bound = self.bind_set_operand(first, ctes)?;
                for (quantifier, right) in later.into_iter().rev() {
                    let right = self.bind_set_operand(right, ctes)?;
                    bound =
                        self.append_union(bound, right, matches!(quantifier, SetQuantifier::All))?;
                }
                Ok(bound)
            }
            SetExpr::SetOperation {
                left,
                op: op @ (SetOperator::Intersect | SetOperator::Except),
                set_quantifier:
                    quantifier @ (SetQuantifier::All | SetQuantifier::Distinct | SetQuantifier::None),
                right,
            } => {
                let mut left = self.bind_set_operand(left, ctes)?;
                let mut right = self.bind_set_operand(right, ctes)?;
                if !left.order_by.is_empty() || left.limit.is_some() {
                    left = self.wrap_set_operand(left);
                }
                unify_union_layout(&mut left, &mut right)?;
                let all = matches!(quantifier, SetQuantifier::All);
                let kind = match (op, all) {
                    (SetOperator::Intersect, false) => BoundSetOpKind::Intersect,
                    (SetOperator::Intersect, true) => BoundSetOpKind::IntersectAll,
                    (_, false) => BoundSetOpKind::Except,
                    (_, true) => BoundSetOpKind::ExceptAll,
                };
                left.set_ops.push((kind, right));
                Ok(left)
            }
            SetExpr::Values(values) if values.explicit_row => {
                let mut rows = row::values_rows(values)?.into_iter();
                let first = rows
                    .next()
                    .ok_or_else(|| BindError::UnsupportedQueryBody(expression.to_string()))?;
                let mut bound = self.bind_set_expr(&first, ctes)?;
                for row in rows {
                    let row = self.bind_set_expr(&row, ctes)?;
                    bound = self.append_union(bound, row, true)?;
                }
                Ok(bound)
            }
            _ => Err(BindError::UnsupportedQueryBody(expression.to_string())),
        }
    }

    /// `left UNION [ALL] right`.
    fn append_union(
        &self,
        mut left: BoundQuery,
        mut right: BoundQuery,
        all: bool,
    ) -> Result<BoundQuery, BindError> {
        // The flat UNION chain applies one final DISTINCT. Preserve a
        // completed DISTINCT or INTERSECT/EXCEPT left subtree behind an
        // internal derived boundary before appending a later UNION.
        if !left.set_ops.is_empty()
            || !left.order_by.is_empty()
            || left.limit.is_some()
            || all && left.union_distinct
        {
            left = self.wrap_set_operand(left);
            // Every other one of a chain puts the ones before it inside.
            within_levels(left.plan_levels())?;
        }
        unify_union_layout(&mut left, &mut right)?;
        if !all {
            left.union_distinct = true;
        }
        left.union_all.push(right);
        Ok(left)
    }

    fn bind_set_operand(
        &self,
        expression: &SetExpr,
        ctes: &[BoundCte],
    ) -> Result<BoundQuery, BindError> {
        let bound = self.bind_set_expr(expression, ctes)?;
        if matches!(expression, SetExpr::Query(_)) {
            Ok(self.wrap_set_operand(bound))
        } else {
            Ok(bound)
        }
    }

    fn wrap_set_operand(&self, input: BoundQuery) -> BoundQuery {
        let relation =
            self.bind_derived_table(SET_OPERAND.to_owned(), SET_OPERAND.to_owned(), &[], input);
        let projection = relation
            .columns
            .iter()
            .cloned()
            .map(|column| BoundProjection {
                name: column.name.clone(),
                expr: BoundExpr::column(column),
            })
            .collect();
        BoundQuery {
            // Overwritten by bind() once the whole query is known.
            text_collation: DEFAULT_TEXT_COLLATION,
            from: vec![BoundFrom {
                base: relation.clone(),
                joins: Vec::new(),
            }],
            tables: vec![relation],
            projection,
            filter: None,
            group_by: Vec::new(),
            aggregates: Vec::new(),
            windows: Vec::new(),
            having: None,
            distinct: false,
            order_by: Vec::new(),
            hidden_sort_columns: 0,
            union_all: Vec::new(),
            union_distinct: false,
            set_ops: Vec::new(),
            limit: None,
            recursive: None,
            outer_set: None,
            outer_set_refusal: None,
            levels: 0,
        }
    }

    #[allow(clippy::too_many_lines)] // linear clause-binding sequence reads best unsplit
    fn bind_select(&self, select: &Select, ctes: &[BoundCte]) -> Result<BoundQuery, BindError> {
        crate::planning::check();
        validate_select_shape(select)?;
        if tables_joined(&select.from) > MAX_JOINED_TABLES {
            return Err(BindError::TooManyTables);
        }

        // An INNER join's ON and the WHERE clause filter the same rows, so a
        // correlated subquery written in one can be read in the other. Only
        // WHERE is offered to the decorrelation rewrites below, so a
        // predicate that would have become a semi-join resolves per outer
        // tuple purely for sitting a few words to the left. Moving it lets
        // the existing rewrites see it. An OUTER join's ON does NOT filter
        // the same rows - it decides which right rows match, while the left
        // row survives either way - so those are left exactly where they are.
        let hoisted = hoist_inner_join_subqueries(select);
        let select = hoisted.as_ref().unwrap_or(select);

        let BoundFromScope {
            mut from,
            mut tables,
            wildcard_order,
        } = self.bind_from(select, ctes)?;
        let filter_scope = expression_scope(&tables, &self.outer_tables);
        let resolve_filter_subquery =
            |query: &Query| self.bind_subquery(query, ctes, &filter_scope);
        // Correlated EXISTS conjuncts decorrelate into semi/anti joins
        // before general binding; everything else re-ANDs below.
        let mut residual_filter = Vec::new();
        if let Some(selection) = &select.selection {
            let set_input = branch_filter::has_set_input(&tables);
            for conjunct in split_and_conjuncts(selection) {
                // A condition on a derived set operation that hands on an
                // ENUM or SET is tested inside its branches, as `MySQL`
                // tests it.
                if set_input
                    && self.filter_set_branches(conjunct, selection, select, &mut from, &mut tables)
                {
                    continue;
                }
                // A row's membership in a subquery is an EXISTS here, which
                // may decorrelate like any other.
                let membership = match conjunct {
                    Expr::InSubquery {
                        expr,
                        subquery,
                        negated,
                    } => row::in_subquery(expr, subquery, *negated, true)?,
                    _ => None,
                };
                let conjunct = membership.as_ref().unwrap_or(conjunct);
                let bound = if let Expr::Exists { subquery, negated } = conjunct
                    && self.bind_query(subquery, ctes).is_err()
                {
                    if self
                        .decorrelate_exists(subquery, *negated, &mut from, &mut tables, ctes)
                        .is_ok()
                        || self
                            .decorrelate_through_derived(
                                subquery,
                                None,
                                *negated,
                                &mut from,
                                &mut tables,
                                ctes,
                            )
                            .is_ok()
                    {
                        continue;
                    }
                    bind_expr(conjunct, &filter_scope, Some(&resolve_filter_subquery))?
                } else if let Expr::InSubquery {
                    expr,
                    subquery,
                    negated,
                } = conjunct
                    && self.bind_query(subquery, ctes).is_err()
                {
                    if self
                        .decorrelate_in(expr, subquery, *negated, &mut from, &mut tables, ctes)
                        .is_ok()
                        || self
                            .decorrelate_through_derived(
                                subquery,
                                Some(expr),
                                *negated,
                                &mut from,
                                &mut tables,
                                ctes,
                            )
                            .is_ok()
                        || (*negated
                            && self
                                .decorrelate_not_in(expr, subquery, &mut from, &mut tables, ctes)
                                .is_ok())
                    {
                        continue;
                    }
                    bind_expr(conjunct, &filter_scope, Some(&resolve_filter_subquery))?
                } else {
                    bind_expr(conjunct, &filter_scope, Some(&resolve_filter_subquery))?
                };
                residual_filter.push(bound);
            }
        }
        let filter = crate::join_all(residual_filter, &and_bound)
            .map(choice_as_number)
            .map(json_truth);
        if let Some(filter) = &filter
            && !is_truth_value(filter.data_type)
        {
            return Err(BindError::ExpectedPredicate {
                actual: filter.data_type,
            });
        }
        // Correlated scalar subqueries in the select list decorrelate into
        // LEFT JOINs for per-key aggregates and unique-key lookups;
        // non-canonical shapes keep their original unsupported error.
        let mut projection_items: Vec<SelectItem> = select.projection.clone();
        // `OVER w` resolves against the WINDOW clause before anything is
        // bound. Substituting here keeps the named-window map out of the
        // expression walk, which would otherwise have to thread it through
        // every recursive call to reach the one place that reads it.
        if !select.named_window.is_empty() {
            for item in &mut projection_items {
                let (SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. }) = item
                else {
                    continue;
                };
                substitute_named_windows(expr, &select.named_window)?;
            }
        }
        let mut zero_folds: Vec<String> = Vec::new();
        let mut scalar_correlations: Vec<ScalarCorrelation> = Vec::new();
        for item in &mut projection_items {
            let (original, alias) = match item {
                SelectItem::UnnamedExpr(expr) => (expr.clone(), None),
                SelectItem::ExprWithAlias { expr, alias } => (expr.clone(), Some(alias.clone())),
                _ => continue,
            };
            let Expr::Subquery(subquery) = &original else {
                continue;
            };
            if self.bind_query(subquery, ctes).is_ok() {
                continue;
            }
            let Ok((replacement, counts, correlation)) =
                self.decorrelate_scalar(subquery, &mut from, &mut tables, ctes)
            else {
                continue;
            };
            scalar_correlations.push(correlation);
            if counts
                && let Expr::CompoundIdentifier(identifiers) = &replacement
                && let Some(relation) = identifiers.first()
            {
                zero_folds.push(relation.value.clone());
            }
            let alias = alias.unwrap_or_else(|| {
                Ident::new(projection_name(
                    &original,
                    self.source,
                    SourceClause::Projection,
                ))
            });
            *item = SelectItem::ExprWithAlias {
                expr: replacement,
                alias,
            };
        }
        let mut aggregates = Vec::new();
        let mut windows = Vec::new();
        let expression_tables = expression_scope(&tables, &self.outer_tables);
        let resolve_subquery = |query: &Query| self.bind_subquery(query, ctes, &expression_tables);
        let resolve_projection_subquery = |query: &Query, columns: &[BoundColumn]| {
            self.bind_subquery_outputs(query, ctes, &expression_tables, columns)
        };
        let mut projection = bind_projection(
            self.source,
            &projection_items,
            &tables,
            &expression_tables,
            &wildcard_order,
            Some(&mut aggregates),
            Some(&mut windows),
            &resolve_projection_subquery,
            &self.next_derived_id,
        )?;
        // A missing group leaves scalar COUNT at NULL through the LEFT
        // JOIN; MySQL returns 0 there.
        for relation in &zero_folds {
            for item in &mut projection {
                let folds = matches!(&item.expr.kind, BoundExprKind::Column(column)
                    if column.relation_name == *relation && column.name == SCALAR_VALUE_COLUMN);
                if folds {
                    let inner = item.expr.clone();
                    item.expr = BoundExpr {
                        data_type: inner.data_type,
                        nullable: false,
                        kind: BoundExprKind::Scalar {
                            function: ScalarFunction::Coalesce,
                            args: vec![
                                inner,
                                BoundExpr {
                                    data_type: Some(DataType::Int64),
                                    nullable: false,
                                    kind: BoundExprKind::Literal(Value::Int64(0)),
                                },
                            ],
                        },
                    };
                }
            }
        }
        let group_by = bind_group_by(
            &select.group_by,
            &projection_items,
            &expression_tables,
            Some(&resolve_subquery),
        )?;
        // A subquery answered through a join is still a subquery to the
        // statement: an ENUM or SET it selects is a string, in a grouped
        // query too, where the value below the wrapper is matched against
        // the grouping as the column it is.
        {
            for correlation in &scalar_correlations {
                let label = tables
                    .iter()
                    .find(|table| table.relation_name == correlation.alias)
                    .and_then(|table| table.input.as_deref())
                    .is_some_and(|input| {
                        input.projection.iter().any(|item| {
                            item.name == SCALAR_VALUE_COLUMN && selects_enum(input, &item.expr)
                        })
                    });
                if !label {
                    continue;
                }
                for item in &mut projection {
                    let value = matches!(&item.expr.kind, BoundExprKind::Column(column)
                        if column.relation_name == correlation.alias
                            && column.name == SCALAR_VALUE_COLUMN);
                    if value {
                        item.expr = plain_text(item.expr.clone());
                    }
                }
            }
        }
        // What MySQL reads through a covering source index keeps instants.
        let unfiltered = filter.is_none() && from.iter().all(|source| source.joins.is_empty());
        let through_index = |key: &BoundExpr| {
            index_read::reads_instants_through_index(
                &tables,
                !unfiltered,
                key,
                projection.iter().map(|item| &item.expr).chain(
                    aggregates
                        .iter()
                        .filter_map(|aggregate| aggregate.expr.as_ref()),
                ),
            )
        };
        let by_index = matches!(group_by.as_slice(), [key] if through_index(key));
        let mut group_by = group_by
            .into_iter()
            // A TIMESTAMP groups by the instant it stores, unless the mode
            // has MySQL copy it into the grouping by its wall clock.
            .map(|key| {
                if crate::session_parse_mode().copies_temporals_by_reading()
                    && !ROLLUP_GROUPING.get()
                    && !by_index
                {
                    key
                } else {
                    key.instant_key()
                }
            })
            .collect::<Vec<_>>();
        // HAVING resolves grouping columns before SELECT aliases; an alias
        // still outranks an unrelated source column with the same name.
        let having_expr = select.having.as_ref().map(|expr| {
            substitute_projection_aliases(expr, &select.projection, &group_by, &[], &tables, true)
        });
        let having = having_expr
            .as_ref()
            .map(|expr| {
                bind_aggregate_expr(
                    expr,
                    &expression_tables,
                    &mut aggregates,
                    Some(&resolve_subquery),
                )
            })
            .transpose()?;
        let mut having = having.map(|predicate| json_truth(choice_as_number(predicate)));
        if let Some(predicate) = &having
            && !is_truth_value(predicate.data_type)
        {
            return Err(BindError::ExpectedPredicate {
                actual: predicate.data_type,
            });
        }
        for item in &mut projection {
            outer_aggregate::lift(
                &mut item.expr,
                &mut aggregates,
                &expression_tables,
                &self.next_derived_id,
            );
        }
        if let Some(predicate) = &mut having {
            outer_aggregate::lift(
                predicate,
                &mut aggregates,
                &expression_tables,
                &self.next_derived_id,
            );
        }
        // `ANY_VALUE` is not an aggregate in MySQL — it is a passthrough that
        // exempts its argument from the ONLY_FULL_GROUP_BY check. So a query
        // whose only aggregate-looking call is `ANY_VALUE`, with no GROUP BY,
        // is not aggregated at all and yields one row per input row.
        // Treating it as an aggregate turned `SELECT ANY_VALUE(name) FROM t
        // WHERE <no matches>` into one NULL row where MySQL returns none.
        if group_by.is_empty()
            && !aggregates.is_empty()
            && aggregates
                .iter()
                .all(|aggregate| aggregate.function == AggregateFunction::AnyValue)
        {
            let inlined = aggregates
                .iter()
                .map(|aggregate| aggregate.expr.clone())
                .collect::<Vec<_>>();
            for item in &mut projection {
                inline_any_value(&mut item.expr, &inlined)?;
            }
            if let Some(predicate) = &mut having {
                inline_any_value(predicate, &inlined)?;
            }
            aggregates.clear();
        }
        // Without GROUP BY `MySQL` computes MIN and MAX as it reads the rows
        // and an expression around one takes the label's text, so
        // `MAX(e) + 0` reads that text as a number. Alone in the select
        // list the value keeps its declaration, which is what a derived
        // table hands on.
        if group_by.is_empty()
            && aggregates.iter().any(|aggregate| {
                matches!(
                    aggregate.function,
                    AggregateFunction::Minimum | AggregateFunction::Maximum
                ) && aggregate.expr.as_ref().is_some_and(is_declared_column)
            })
        {
            for item in &mut projection {
                extremes_as_text(&mut item.expr, &aggregates, true);
            }
            if let Some(predicate) = &mut having {
                extremes_as_text(predicate, &aggregates, true);
            }
        }
        if !group_by.is_empty() || !aggregates.is_empty() {
            // A correlated scalar whose keys are ALL grouping keys has exactly
            // one value per group, so referencing it is legal and MySQL
            // answers it. Adding that value to the grouping set cannot split a
            // group for the same reason it is legal - it is functionally
            // determined by keys already present. A scalar correlating on
            // anything else keeps refusing: it genuinely has several values
            // per group, and returning an arbitrary one would be silently
            // wrong where today's error is merely unhelpful.
            let grouped: Vec<(pintail_catalog::TableId, u32)> = group_by
                .iter()
                .filter_map(|key| match &key.kind {
                    BoundExprKind::Column(column) => Some((column.table_id, column.column_id)),
                    _ => None,
                })
                .collect();
            for correlation in &scalar_correlations {
                if !correlation.complete
                    || correlation.outer.is_empty()
                    || !correlation
                        .outer
                        .iter()
                        .all(|key| grouped.iter().any(|group| group == key))
                {
                    continue;
                }
                // Bind the value column directly rather than hunting it in
                // the projection: a COUNT subquery is wrapped by the
                // zero-fold rewrite, so it is not the projection root.
                let reference = Expr::CompoundIdentifier(vec![
                    Ident::new(correlation.alias.clone()),
                    Ident::new(SCALAR_VALUE_COLUMN),
                ]);
                if let Ok(value) = bind_expr(&reference, &tables, None) {
                    group_by.push(value);
                }
            }
            // What the grouping keys already decide. A column MySQL proves
            // single-valued per group is answered rather than refused, so
            // this is computed once and consulted by every rewrite below.
            let determined =
                dependency::determined_columns(&group_by, &from, &tables, filter.as_ref());
            let materialize_assignments = crate::session_parse_mode().permissive_grouping
                && (from.len() > 1 || from.iter().any(|source| !source.joins.is_empty()));
            for item in &mut projection {
                materialize_group_variables(
                    &mut item.expr,
                    &mut aggregates,
                    materialize_assignments,
                    !group_by.is_empty(),
                );
            }
            for item in &mut projection {
                rewrite_group_references(&mut item.expr, &group_by, &determined, &mut aggregates)?;
            }
            if let Some(predicate) = &mut having {
                rewrite_group_references(predicate, &group_by, &determined, &mut aggregates)?;
            }
            if crate::session_parse_mode().permissive_grouping {
                for item in &mut projection {
                    outer_aggregate::retain_correlated_inputs(
                        &mut item.expr,
                        &mut aggregates,
                        &expression_tables,
                        &group_by,
                    );
                }
                if let Some(predicate) = &mut having {
                    outer_aggregate::retain_correlated_inputs(
                        predicate,
                        &mut aggregates,
                        &expression_tables,
                        &group_by,
                    );
                }
            }
            // Windows evaluate above the aggregation, so their arguments,
            // PARTITION BY, and ORDER BY re-express in terms of group keys
            // and aggregate outputs (q07's share-of-category shape).
            for window in &mut windows {
                match &mut window.function {
                    WindowFunction::Aggregate(aggregate) => {
                        if let Some(expr) = &mut aggregate.expr {
                            rewrite_group_references(
                                expr,
                                &group_by,
                                &determined,
                                &mut aggregates,
                            )?;
                        }
                    }
                    WindowFunction::Offset { expr, default, .. } => {
                        rewrite_group_references(expr, &group_by, &determined, &mut aggregates)?;
                        if let Some(default) = default {
                            rewrite_group_references(
                                default,
                                &group_by,
                                &determined,
                                &mut aggregates,
                            )?;
                        }
                    }
                    WindowFunction::Extreme { expr, .. } => {
                        rewrite_group_references(expr, &group_by, &determined, &mut aggregates)?;
                    }
                    _ => {}
                }
                for expr in &mut window.partition_by {
                    rewrite_group_references(expr, &group_by, &determined, &mut aggregates)?;
                }
                for key in &mut window.order_by {
                    rewrite_group_references(
                        &mut key.expr,
                        &group_by,
                        &determined,
                        &mut aggregates,
                    )?;
                }
            }
        }
        // With neither GROUP BY nor an aggregate, MySQL still accepts HAVING:
        // it filters the rows by the select list, aliases included. The
        // aliases were substituted above, so what remains is a predicate over
        // the FROM scope and the planner's filter placement serves it.

        let distinct = match select.distinct {
            None | Some(Distinct::All) => false,
            Some(Distinct::Distinct) => true,
            Some(Distinct::On(_)) => {
                return Err(BindError::UnsupportedQueryClause("DISTINCT ON".to_owned()));
            }
        };
        if distinct {
            for item in &projection {
                ensure_supported_text_collation(&[&item.expr])?;
            }
        }
        // DISTINCT over a session-zone reading of a TIMESTAMP keeps one row
        // per instant, as MySQL does: in the hour a zone repeats, two
        // instants read as the same wall clock and are still two rows. The
        // reading alone would merge them, so the query groups by its select
        // list with the stored column in the reading's place. Under
        // NO_ZERO_DATE, NO_ZERO_IN_DATE or ALLOW_INVALID_DATES MySQL removes
        // duplicates by the wall clock instead, which is what the reading
        // does.
        // A query MySQL answers from a covering source index of a grouped,
        // distinct or counted TIMESTAMP keeps its instants in any mode.
        let index_key = if group_by.is_empty() {
            projection
                .iter()
                .map(|item| &item.expr)
                .chain(
                    aggregates
                        .iter()
                        .filter(|aggregate| {
                            aggregate.distinct && aggregate.function == AggregateFunction::Count
                        })
                        .filter_map(|aggregate| aggregate.expr.as_ref()),
                )
                .find(|expr| column_instant(expr).is_some())
                .is_some_and(|key| {
                    windows.is_empty()
                        && having.is_none()
                        && index_read::reads_instants_through_index(
                            &tables,
                            !unfiltered,
                            key,
                            projection.iter().map(|item| &item.expr).chain(
                                aggregates
                                    .iter()
                                    .filter_map(|aggregate| aggregate.expr.as_ref()),
                            ),
                        )
                })
        } else {
            by_index
        };
        let by_reading = crate::session_parse_mode().copies_temporals_by_reading() && !index_key;
        let by_instant = distinct
            && !by_reading
            && group_by.is_empty()
            && aggregates.is_empty()
            && windows.is_empty()
            && having.is_none()
            && projection.iter().any(|item| {
                item.expr
                    .session_timestamp_source()
                    .is_some_and(|source| matches!(source.kind, BoundExprKind::Column(_)))
            })
            && projection
                .iter()
                .all(|item| item.expr.data_type != Some(DataType::Json));
        if by_instant {
            for item in &mut projection {
                let key = item.expr.clone().instant_key();
                let index = group_by
                    .iter()
                    .position(|group| *group == key)
                    .unwrap_or_else(|| {
                        group_by.push(key.clone());
                        group_by.len() - 1
                    });
                let reference = BoundExpr {
                    kind: BoundExprKind::GroupKey(index),
                    data_type: key.data_type,
                    nullable: key.nullable,
                };
                if key == item.expr {
                    item.expr = reference;
                } else if let BoundExprKind::Scalar { args, .. } = &mut item.expr.kind {
                    args[0] = reference;
                }
            }
        }
        let distinct = distinct && !by_instant;
        // COUNT(DISTINCT) counts instants under the same modes.
        if !by_reading {
            for aggregate in &mut aggregates {
                if aggregate.distinct && aggregate.function == AggregateFunction::Count {
                    aggregate.expr = aggregate.expr.take().map(BoundExpr::instant_key);
                }
            }
        }
        Ok(BoundQuery {
            // Overwritten by bind() once the whole query is known.
            text_collation: DEFAULT_TEXT_COLLATION,
            from,
            tables,
            projection,
            filter,
            group_by,
            aggregates,
            having,
            distinct,
            order_by: Vec::new(),
            hidden_sort_columns: 0,
            union_all: Vec::new(),
            union_distinct: false,
            set_ops: Vec::new(),
            recursive: None,
            outer_set: None,
            outer_set_refusal: None,
            levels: 0,
            windows,
            limit: None,
        })
    }

    /// Rewrites a correlated `[NOT] EXISTS` conjunct into a semi/anti join
    /// when the subquery is the canonical single-table, single-equality
    /// form; anything else keeps the original unsupported-subquery error.
    #[allow(clippy::too_many_lines)] // linear canonical-shape validation reads best unsplit
    fn decorrelate_exists(
        &self,
        subquery: &Query,
        negated: bool,
        from: &mut Vec<BoundFrom>,
        tables: &mut Vec<BoundTable>,
        ctes: &[BoundCte],
    ) -> Result<(), BindError> {
        let unsupported = || BindError::UnsupportedSubquery(subquery.to_string());
        let SetExpr::Select(inner) = subquery.body.as_ref() else {
            return Err(unsupported());
        };
        let simple = inner.from.len() == 1
            && inner.from[0].joins.is_empty()
            && matches!(inner.group_by, GroupByExpr::Expressions(ref exprs, _) if exprs.is_empty())
            && inner.having.is_none()
            && subquery.limit_clause.is_none()
            && subquery.order_by.is_none();
        if !simple {
            return Err(unsupported());
        }
        // An ungrouped aggregate yields its one row even over no input, so
        // such an EXISTS holds for every outer row, while the semi join would
        // ask whether input rows exist. The dependent path answers it.
        if inner.projection.iter().any(select_item_has_aggregate) {
            return Err(unsupported());
        }
        let probe_table = self.bind_table(&inner.from[0].relation, ctes, None)?;
        // Inside the subquery its own alias hides an outer relation of the
        // same name, as SQL scoping has it: the correlated conjuncts bind
        // without the hidden one, and the decorrelated relation takes a name
        // of its own, so the two never share an identity.
        let alias = probe_table.relation_name.clone();
        let collides = tables
            .iter()
            .any(|existing| existing.relation_name.eq_ignore_ascii_case(&alias));
        let Some(selection) = &inner.selection else {
            return Err(unsupported());
        };
        // Conjuncts that bind against the inner table alone stay inside a
        // derived filtered input; exactly one leftover conjunct must be the
        // correlation equality.
        let probe_scope = vec![probe_table.clone()];
        let mut inner_only: Vec<&Expr> = Vec::new();
        let mut correlated: Vec<&Expr> = Vec::new();
        for conjunct in split_and_conjuncts(selection) {
            if bind_expr(conjunct, &probe_scope, None).is_ok() {
                inner_only.push(conjunct);
            } else {
                correlated.push(conjunct);
            }
        }
        if correlated.is_empty() {
            return Err(unsupported());
        }
        let inner_table = if inner_only.is_empty() {
            probe_table
        } else {
            self.filtered_join_input(subquery, &probe_table, &inner_only, ctes)
                .ok_or_else(unsupported)?
        };
        let mut scope = tables
            .iter()
            .filter(|existing| !existing.relation_name.eq_ignore_ascii_case(&alias))
            .cloned()
            .collect::<Vec<_>>();
        scope.push(inner_table.clone());
        // Every correlated conjunct must be an equality spanning exactly
        // the inner table and the outer scope; together they become the
        // (possibly multi-key) join condition.
        let inner_key = relation_key(&inner_table);
        let mut equalities = Vec::with_capacity(correlated.len());
        for conjunct in correlated {
            let bound = bind_expr(conjunct, &scope, None).map_err(|_| unsupported())?;
            if !is_correlation_equality(&bound, &inner_key) {
                return Err(unsupported());
            }
            equalities.push(bound);
        }
        let mut condition =
            crate::join_all(equalities, &and_bound).expect("correlated conjuncts are non-empty");
        let mut inner_table = inner_table;
        if collides {
            // More candidates than relations, so one is always free.
            let renamed = (2..=tables.len() + 2)
                .map(|suffix| format!("{alias}#{suffix}"))
                .find(|candidate| {
                    tables
                        .iter()
                        .all(|existing| !existing.relation_name.eq_ignore_ascii_case(candidate))
                })
                .expect("an unused suffix exists");
            let identity = (inner_table.database_id, inner_table.table_id);
            if !rename_relation(&mut condition, identity, &alias, &renamed) {
                return Err(unsupported());
            }
            inner_table.relation_name.clone_from(&renamed);
            for column in &mut inner_table.columns {
                column.relation_name.clone_from(&renamed);
            }
        }
        let Some(last) = join_chain(from, Some(&condition)) else {
            return Err(unsupported());
        };
        tables.push(inner_table.clone());
        last.joins.push(BoundJoin {
            scalar_aggregate: false,
            kind: if negated {
                BoundJoinKind::Anti
            } else {
                BoundJoinKind::Semi
            },
            table: inner_table,
            condition: Some(condition),
        });
        shadow_joined_table(tables);
        Ok(())
    }

    /// Rewrites a correlated `IN`/`NOT IN` conjunct as a semi/anti join.
    /// The projected inner expression pairs with the outer operand as one
    /// join equality; correlated inner conjuncts add further equalities and
    /// inner-only conjuncts stay in a derived filtered input. `NOT IN`
    /// additionally requires both membership sides to be non-nullable —
    /// with a possible NULL on either side, `MySQL`'s three-valued `NOT IN`
    /// diverges from an anti join.
    #[allow(clippy::too_many_lines)] // linear canonical-shape validation reads best unsplit
    fn decorrelate_in(
        &self,
        outer: &Expr,
        subquery: &Query,
        negated: bool,
        from: &mut Vec<BoundFrom>,
        tables: &mut Vec<BoundTable>,
        ctes: &[BoundCte],
    ) -> Result<(), BindError> {
        // Not a failure: an IN that cannot decorrelate falls back to the
        // dependent path. (A forced backtrace used to be printed here on
        // every such bind - one per outer row on that path - which put a
        // stack walk into the server's stderr and into the cost of every
        // correlated IN the rewrite could not take.)
        let unsupported = || BindError::UnsupportedSubquery(subquery.to_string());
        let SetExpr::Select(inner) = subquery.body.as_ref() else {
            return Err(unsupported());
        };
        let simple = inner.from.len() == 1
            && inner.from[0].joins.is_empty()
            && matches!(inner.group_by, GroupByExpr::Expressions(ref exprs, _) if exprs.is_empty())
            && inner.having.is_none()
            && subquery.limit_clause.is_none()
            && subquery.order_by.is_none();
        if !simple {
            return Err(unsupported());
        }
        let [
            SelectItem::UnnamedExpr(projected)
            | SelectItem::ExprWithAlias {
                expr: projected, ..
            },
        ] = inner.projection.as_slice()
        else {
            return Err(unsupported());
        };
        let probe_table = self.bind_table(&inner.from[0].relation, ctes, None)?;
        if tables.iter().any(|existing| {
            existing
                .relation_name
                .eq_ignore_ascii_case(&probe_table.relation_name)
        }) {
            return Err(unsupported());
        }
        let probe_scope = vec![probe_table.clone()];
        let mut inner_only: Vec<&Expr> = Vec::new();
        let mut correlated: Vec<&Expr> = Vec::new();
        if let Some(selection) = &inner.selection {
            for conjunct in split_and_conjuncts(selection) {
                if bind_expr(conjunct, &probe_scope, None).is_ok() {
                    inner_only.push(conjunct);
                } else {
                    correlated.push(conjunct);
                }
            }
        }
        let inner_table = if inner_only.is_empty() {
            probe_table
        } else {
            self.filtered_join_input(subquery, &probe_table, &inner_only, ctes)
                .ok_or_else(unsupported)?
        };
        let inner_key = relation_key(&inner_table);
        // The outer operand must not reference the inner relation; the
        // projected expression must reference only the inner relation.
        let outer_value = bind_expr(outer, tables, None)?;
        // `RAND() IN (...)` is one draw for the row, and as a join condition
        // would be a draw for each candidate.
        if outer_value.draws_per_row() || expr_tables(&outer_value).contains(&inner_key) {
            return Err(unsupported());
        }
        tables.push(inner_table.clone());
        let projected_value = bind_expr(projected, tables, None).map_err(|_| {
            tables.pop();
            unsupported()
        })?;
        let projected_tables = expr_tables(&projected_value);
        if projected_tables.is_empty() || projected_tables.iter().any(|key| *key != inner_key) {
            tables.pop();
            return Err(unsupported());
        }
        if negated && (outer_value.nullable || projected_value.nullable) {
            tables.pop();
            return Err(unsupported());
        }
        let (outer_value, projected_value) = unify_temporal_operands(outer_value, projected_value);
        let membership = BoundExpr {
            data_type: Some(DataType::Boolean),
            nullable: outer_value.nullable || projected_value.nullable,
            kind: BoundExprKind::Binary {
                op: BinaryOp::Equal,
                left: Box::new(outer_value),
                right: Box::new(projected_value),
            },
        };
        let mut conditions = vec![membership];
        for conjunct in correlated {
            let bound = bind_expr(conjunct, tables, None).map_err(|_| {
                tables.pop();
                unsupported()
            })?;
            if !is_correlation_equality(&bound, &inner_key) {
                tables.pop();
                return Err(unsupported());
            }
            conditions.push(bound);
        }
        let condition =
            crate::join_all(conditions, &and_bound).expect("the membership is one of them");
        let Some(last) = join_chain(from, Some(&condition)) else {
            tables.pop();
            return Err(unsupported());
        };
        last.joins.push(BoundJoin {
            scalar_aggregate: false,
            kind: if negated {
                BoundJoinKind::Anti
            } else {
                BoundJoinKind::Semi
            },
            table: inner_table,
            condition: Some(condition),
        });
        shadow_joined_table(tables);
        Ok(())
    }

    /// Rewrites a correlated `x NOT IN (SELECT y FROM ... WHERE w)` conjunct
    /// of a `WHERE` - where a NULL answer rejects the row as false does -
    /// into anti joins. `MySQL`'s `NOT IN` is true exactly when no member
    /// equals `x`, no member is NULL, and `x` is not NULL unless there are
    /// no members at all; each clause is one `NOT EXISTS` over the same
    /// rows:
    ///
    /// - `NOT EXISTS (... WHERE w AND y = x)`
    /// - `NOT EXISTS (... WHERE w AND y IS NULL)`
    /// - `NOT EXISTS (... WHERE w AND x IS NULL)`, left out when `x` cannot
    ///   be NULL.
    ///
    /// All of them decorrelate or none is taken.
    fn decorrelate_not_in(
        &self,
        operand: &Expr,
        subquery: &Query,
        from: &mut Vec<BoundFrom>,
        tables: &mut Vec<BoundTable>,
        ctes: &[BoundCte],
    ) -> Result<(), BindError> {
        let unsupported = || BindError::UnsupportedSubquery(subquery.to_string());
        let SetExpr::Select(inner) = subquery.body.as_ref() else {
            return Err(unsupported());
        };
        let [SelectItem::UnnamedExpr(member) | SelectItem::ExprWithAlias { expr: member, .. }] =
            inner.projection.as_slice()
        else {
            return Err(unsupported());
        };
        let grouped =
            !matches!(inner.group_by, GroupByExpr::Expressions(ref exprs, _) if exprs.is_empty());
        if row::columns(operand).is_some()
            || grouped
            || inner.having.is_some()
            || subquery.limit_clause.is_some()
            || inner.projection.iter().any(select_item_has_aggregate)
        {
            return Err(unsupported());
        }
        let bound = bind_expr(operand, tables, None).map_err(|_| unsupported())?;
        // The clauses below would each draw again, for every candidate row.
        if bound.draws_per_row() {
            return Err(unsupported());
        }
        let operand_nullable = bound.nullable;
        let nested = |expr: &Expr| Expr::Nested(Box::new(expr.clone()));
        let mut clauses = vec![
            Expr::BinaryOp {
                left: Box::new(nested(member)),
                op: BinaryOperator::Eq,
                right: Box::new(nested(operand)),
            },
            Expr::IsNull(Box::new(nested(member))),
        ];
        if operand_nullable {
            clauses.push(Expr::IsNull(Box::new(nested(operand))));
        }
        let mut trial_from = from.clone();
        let mut trial_tables = tables.clone();
        for clause in clauses {
            let mut exists = subquery.clone();
            exists.order_by = None;
            let SetExpr::Select(select) = exists.body.as_mut() else {
                return Err(unsupported());
            };
            select.projection = vec![SelectItem::UnnamedExpr(Expr::Value(
                SqlValue::Number("1".into(), false).into(),
            ))];
            select.distinct = None;
            select.selection = Some(match select.selection.take() {
                Some(existing) => Expr::BinaryOp {
                    left: Box::new(nested(&existing)),
                    op: BinaryOperator::And,
                    right: Box::new(clause),
                },
                None => clause,
            });
            if self
                .decorrelate_exists(&exists, true, &mut trial_from, &mut trial_tables, ctes)
                .is_err()
            {
                self.decorrelate_through_derived(
                    &exists,
                    None,
                    true,
                    &mut trial_from,
                    &mut trial_tables,
                    ctes,
                )?;
            }
        }
        *from = trial_from;
        *tables = trial_tables;
        Ok(())
    }

    /// Rewrites a correlated `[NOT] EXISTS`, or a non-negated `IN`, whose
    /// subquery the single-table forms above cannot take - joins in its
    /// `FROM`, a `GROUP BY` under `EXISTS` - into a semi or anti join
    /// against a derived table.
    ///
    /// The subquery's `WHERE` splits into conjuncts that read only its own
    /// relations, which stay inside the derived table, and comparisons
    /// between one of its expressions and an expression of the outer query,
    /// which become the join condition over the derived table's projected
    /// inner sides. `IN` adds `operand = projected`. Under `EXISTS` a
    /// `GROUP BY` without `HAVING` leaves a row wherever an input row exists,
    /// so it is dropped; an ungrouped aggregate always yields a row, so it
    /// is refused, as is anything else this reading does not cover.
    #[allow(clippy::too_many_lines)] // one shape check and one rewrite, read top to bottom
    fn decorrelate_through_derived(
        &self,
        subquery: &Query,
        operand: Option<&Expr>,
        negated: bool,
        from: &mut Vec<BoundFrom>,
        tables: &mut Vec<BoundTable>,
        ctes: &[BoundCte],
    ) -> Result<(), BindError> {
        let unsupported = || BindError::UnsupportedSubquery(subquery.to_string());
        let SetExpr::Select(inner) = subquery.body.as_ref() else {
            return Err(unsupported());
        };
        if let Some(operand) = operand
            && bind_expr(operand, tables, None)?.draws_per_row()
        {
            return Err(unsupported());
        }
        let grouped =
            !matches!(inner.group_by, GroupByExpr::Expressions(ref exprs, _) if exprs.is_empty());
        let aggregated = inner.projection.iter().any(select_item_has_aggregate);
        if inner.from.is_empty()
            || inner.having.is_some()
            || subquery.limit_clause.is_some()
            || !inner.named_window.is_empty()
            || (operand.is_some() && (negated || grouped || aggregated))
            || (operand.is_none() && aggregated && !grouped)
        {
            return Err(unsupported());
        }
        let projected = match operand {
            None => None,
            Some(_) => match inner.projection.as_slice() {
                [SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. }] => {
                    Some(expr)
                }
                _ => return Err(unsupported()),
            },
        };
        // Whether an expression reads only the subquery's own relations:
        // it binds as the projection of a query over its FROM alone.
        let reads_inner = |exprs: Vec<Expr>, filter: Option<Expr>| {
            let mut probe = subquery.clone();
            probe.order_by = None;
            let SetExpr::Select(select) = probe.body.as_mut() else {
                return false;
            };
            select.projection = exprs.into_iter().map(SelectItem::UnnamedExpr).collect();
            select.selection = filter;
            select.group_by = GroupByExpr::Expressions(Vec::new(), Vec::new());
            select.distinct = None;
            self.bind_query(&probe, ctes).is_ok()
        };
        let one = || Expr::Value(SqlValue::Number("1".into(), false).into());
        if !reads_inner(vec![one()], None) {
            return Err(unsupported());
        }
        let mut inner_only: Vec<Expr> = Vec::new();
        // Conjuncts over the outer query alone decide whether an outer row
        // can match at all; they join the condition.
        let mut outer_only: Vec<Expr> = Vec::new();
        // (inner side, operator, outer side, inner side written first)
        let mut correlated: Vec<(Expr, BinaryOperator, Expr, bool)> = Vec::new();
        if let Some(selection) = &inner.selection {
            for conjunct in split_and_conjuncts(selection) {
                if reads_inner(vec![one()], Some(conjunct.clone())) {
                    inner_only.push(conjunct.clone());
                    continue;
                }
                // A name the subquery can resolve is the subquery's, even
                // when an outer relation carries the same one.
                let mut shadowed = false;
                let _ = sqlparser::ast::visit_expressions(conjunct, |node| {
                    if matches!(node, Expr::Identifier(_) | Expr::CompoundIdentifier(_))
                        && reads_inner(vec![node.clone()], None)
                    {
                        shadowed = true;
                        return std::ops::ControlFlow::Break(());
                    }
                    std::ops::ControlFlow::Continue(())
                });
                if !shadowed && bind_expr(conjunct, tables, None).is_ok() {
                    outer_only.push(conjunct.clone());
                    continue;
                }
                let Expr::BinaryOp { left, op, right } = conjunct else {
                    return Err(unsupported());
                };
                if !matches!(
                    op,
                    BinaryOperator::Eq
                        | BinaryOperator::NotEq
                        | BinaryOperator::Lt
                        | BinaryOperator::LtEq
                        | BinaryOperator::Gt
                        | BinaryOperator::GtEq
                        | BinaryOperator::Spaceship
                ) {
                    return Err(unsupported());
                }
                let outer_reads = |side: &Expr| bind_expr(side, tables, None).is_ok();
                let (inner_side, outer_side, inner_first) =
                    if reads_inner(vec![(**left).clone()], None) && outer_reads(right) {
                        (left, right, true)
                    } else if reads_inner(vec![(**right).clone()], None) && outer_reads(left) {
                        (right, left, false)
                    } else {
                        return Err(unsupported());
                    };
                // A side that also reads as inner belongs to the subquery
                // (its names resolve there first), so it cannot be outer.
                if reads_inner(vec![(**outer_side).clone()], None) {
                    return Err(unsupported());
                }
                correlated.push((
                    (**inner_side).clone(),
                    op.clone(),
                    (**outer_side).clone(),
                    inner_first,
                ));
            }
        }
        if correlated.is_empty() {
            return Err(unsupported());
        }
        if let Some(operand) = operand
            && (bind_expr(operand, tables, None).is_err()
                || reads_inner(vec![operand.clone()], None))
        {
            return Err(unsupported());
        }
        let alias = (1..=tables.len() + 1)
            .map(|n| format!("<semi-join-{n}>"))
            .find(|candidate| {
                tables
                    .iter()
                    .all(|existing| !existing.relation_name.eq_ignore_ascii_case(candidate))
            })
            .expect("more names than relations, so one is free");
        let key = |index: usize| {
            Expr::CompoundIdentifier(vec![
                Ident::with_quote('`', alias.clone()),
                Ident::with_quote('`', format!("k{index}")),
            ])
        };
        let mut derived = subquery.clone();
        derived.order_by = None;
        let SetExpr::Select(select) = derived.body.as_mut() else {
            return Err(unsupported());
        };
        select.projection = correlated
            .iter()
            .map(|(inner_side, ..)| inner_side.clone())
            .chain(projected.cloned())
            .enumerate()
            .map(|(index, expr)| SelectItem::ExprWithAlias {
                expr,
                alias: Ident::new(format!("k{index}")),
            })
            .collect();
        select.selection = crate::join_all(inner_only, &and_ast);
        select.group_by = GroupByExpr::Expressions(Vec::new(), Vec::new());
        select.distinct = None;
        let input = self.bind_query(&derived, ctes).map_err(|_| unsupported())?;
        let derived_table = self.bind_derived_table(alias.clone(), alias.clone(), &[], input);
        let mut conditions = correlated
            .iter()
            .enumerate()
            .map(|(index, (_, op, outer_side, inner_first))| {
                let (left, right) = if *inner_first {
                    (key(index), outer_side.clone())
                } else {
                    (outer_side.clone(), key(index))
                };
                Expr::BinaryOp {
                    left: Box::new(left),
                    op: op.clone(),
                    right: Box::new(right),
                }
            })
            .collect::<Vec<_>>();
        if let Some(operand) = operand {
            conditions.push(Expr::BinaryOp {
                left: Box::new(operand.clone()),
                op: BinaryOperator::Eq,
                right: Box::new(key(correlated.len())),
            });
        }
        conditions.extend(outer_only);
        let mut scope = tables.clone();
        scope.push(derived_table.clone());
        let bound = conditions
            .iter()
            .map(|conjunct| bind_expr(conjunct, &scope, None).map_err(|_| unsupported()))
            .collect::<Result<Vec<_>, _>>()?;
        let condition = crate::join_all(bound, &and_bound);
        let Some(last) = join_chain(from, condition.as_ref()) else {
            return Err(unsupported());
        };
        tables.push(derived_table.clone());
        last.joins.push(BoundJoin {
            scalar_aggregate: false,
            kind: if negated {
                BoundJoinKind::Anti
            } else {
                BoundJoinKind::Semi
            },
            table: derived_table,
            condition,
        });
        shadow_joined_table(tables);
        Ok(())
    }

    /// The first `IN` or `EXISTS` conjunct of a join condition that needs the
    /// join's left side: it binds neither on its own nor against the right
    /// side by itself.
    fn left_correlated_subquery<'a>(
        &self,
        condition: &'a Expr,
        right_tables: &[BoundTable],
        ctes: &[BoundCte],
    ) -> Option<&'a Query> {
        let right_scope = expression_scope(right_tables, &self.outer_tables);
        split_and_conjuncts(condition)
            .into_iter()
            .filter_map(|conjunct| match conjunct {
                Expr::Exists { subquery, .. } | Expr::InSubquery { subquery, .. } => {
                    Some(subquery.as_ref())
                }
                _ => None,
            })
            .find(|subquery| {
                self.bind_query(subquery, ctes).is_err()
                    && self.bind_subquery(subquery, ctes, &right_scope).is_err()
            })
    }

    /// The widened form of a LEFT join whose ON reaches its left side through
    /// a subquery, bound: its right input and its condition. `None` when the
    /// shape does not widen or the widened form does not bind, which leaves
    /// the join as written for the dependent join path.
    fn widened_outer_join(
        &self,
        factor: &TableFactor,
        condition: &Expr,
        tables: &[BoundTable],
        right_tables: &[BoundTable],
        ctes: &[BoundCte],
    ) -> Option<(BoundJoinRelation, Expr)> {
        let (factor, widened) =
            self.widen_outer_join_right(factor, condition, tables, right_tables, ctes)?;
        let mut relation = self.bind_join_relation(&factor, ctes, &[]).ok()?;
        if relation
            .tables
            .iter()
            .any(|visible| reject_duplicate_relation(tables, visible).is_err())
        {
            return None;
        }
        // The pair table's columns are the rewrite's, not the query's, so
        // `*` never shows them.
        relation
            .wildcard_order
            .retain(|column| !column.relation_name.starts_with(WIDENED_PAIRS_PREFIX));
        let mut visible = tables.to_vec();
        visible.extend(relation.tables.iter().cloned());
        let scope = expression_scope(&visible, &self.outer_tables);
        let resolve_subquery = |query: &Query| self.bind_subquery(query, ctes, &scope);
        bind_expr(&widened, &scope, Some(&resolve_subquery)).ok()?;
        Some((relation, widened))
    }

    /// Answers a LEFT join whose ON condition reaches its left side through
    /// a correlated `IN` or `EXISTS`, by widening the right input.
    ///
    /// `L LEFT JOIN R ON p AND x IN (SELECT y FROM t WHERE t.c = l.k AND q)`
    /// asks, per left row, for the right rows satisfying `p` whose `x` is
    /// the `y` of some `t` row that `q` keeps and whose `c` equals that left
    /// row's `k`. Those are the pairs `(y, c)` of the rows `q` keeps, and
    /// the pairs do not depend on the left row - only which `c` a left row
    /// asks for does. So `R` is joined to the DISTINCT pairs on `x = y`, and
    /// `c = k` joins the rest of the ON:
    ///
    /// ```text
    /// L LEFT JOIN (R JOIN (SELECT DISTINCT y, c FROM t WHERE q) d
    ///                ON x = d.y)
    ///   ON p AND d.c = l.k
    /// ```
    ///
    /// DISTINCT is what keeps the answer: a right row meets at most one pair
    /// for a given left row, so no match is duplicated, and a right row with
    /// no pair for it leaves the left row null-extended exactly as the failed
    /// membership test did. ON reads NULL as false, so a NULL on either side
    /// of the membership fails the join equality as it failed the `IN`.
    ///
    /// Every equality whose outer side reads only the right input anchors
    /// the pairs to `R`; the others join the ON. Conditions on the right
    /// input alone move in beside the anchors, which filters `R` before it
    /// is widened rather than after. A shape with no anchor would widen `R`
    /// by every pair, so it, the negated forms (whose NULL semantics an
    /// anti join does not share), and anything outside the single-table
    /// equality form return `None` and keep the refusal.
    #[allow(clippy::too_many_lines)] // linear canonical-shape validation reads best unsplit
    fn widen_outer_join_right(
        &self,
        factor: &TableFactor,
        condition: &Expr,
        left_tables: &[BoundTable],
        right_tables: &[BoundTable],
        ctes: &[BoundCte],
    ) -> Option<(TableFactor, Expr)> {
        let right_scope = expression_scope(right_tables, &self.outer_tables);
        // Reads the right input and nothing else. Binding against the left
        // side too rules out an unqualified name both sides carry, which
        // the full scope reports as ambiguous and the right alone would not.
        let right_only = |expr: &Expr| {
            bind_expr(expr, right_tables, None).is_ok()
                && bind_expr(expr, left_tables, None).is_err()
        };
        let equal = |left: Expr, right: Expr| Expr::BinaryOp {
            left: Box::new(left),
            op: BinaryOperator::Eq,
            right: Box::new(right),
        };
        let mut outer_on: Vec<Expr> = Vec::new();
        let mut right_filters: Vec<Expr> = Vec::new();
        // One pair table per rewritten conjunct: its query, alias, and the
        // equalities anchoring it to the right input.
        let mut pair_tables: Vec<(Query, String, Vec<Expr>)> = Vec::new();
        for conjunct in split_and_conjuncts(condition) {
            let needs_left = match conjunct {
                Expr::Exists { subquery, .. } | Expr::InSubquery { subquery, .. } => {
                    self.bind_query(subquery, ctes).is_err()
                        && self.bind_subquery(subquery, ctes, &right_scope).is_err()
                }
                _ => false,
            };
            if !needs_left {
                if right_only(conjunct) {
                    right_filters.push(conjunct.clone());
                } else {
                    outer_on.push(conjunct.clone());
                }
                continue;
            }
            let (operand, subquery) = match conjunct {
                Expr::InSubquery {
                    expr,
                    subquery,
                    negated: false,
                } => (Some(expr.as_ref()), subquery.as_ref()),
                Expr::Exists {
                    subquery,
                    negated: false,
                } => (None, subquery.as_ref()),
                _ => return None,
            };
            let SetExpr::Select(inner) = subquery.body.as_ref() else {
                return None;
            };
            let simple = inner.from.len() == 1
                && inner.from[0].joins.is_empty()
                && matches!(inner.group_by, GroupByExpr::Expressions(ref exprs, _) if exprs.is_empty())
                && inner.having.is_none()
                // An aggregate yields a row over nothing as well.
                && !inner.projection.iter().any(select_item_has_aggregate)
                && subquery.limit_clause.is_none()
                && subquery.order_by.is_none();
            if !simple {
                return None;
            }
            let probe_scope = vec![self.bind_table(&inner.from[0].relation, ctes, None).ok()?];
            let binds_inner = |expr: &Expr| bind_expr(expr, &probe_scope, None).is_ok();
            // (outer side, inner side) of each equality the membership is.
            let mut pairs: Vec<(Expr, Expr)> = Vec::new();
            if let Some(operand) = operand {
                let [
                    SelectItem::UnnamedExpr(projected)
                    | SelectItem::ExprWithAlias {
                        expr: projected, ..
                    },
                ] = inner.projection.as_slice()
                else {
                    return None;
                };
                if !binds_inner(projected) {
                    return None;
                }
                pairs.push((operand.clone(), projected.clone()));
            }
            let mut local: Vec<&Expr> = Vec::new();
            if let Some(selection) = &inner.selection {
                for conjunct in split_and_conjuncts(selection) {
                    if binds_inner(conjunct) {
                        local.push(conjunct);
                        continue;
                    }
                    let Expr::BinaryOp {
                        left,
                        op: BinaryOperator::Eq,
                        right,
                    } = conjunct
                    else {
                        return None;
                    };
                    match (binds_inner(left), binds_inner(right)) {
                        (true, false) => pairs.push(((**right).clone(), (**left).clone())),
                        (false, true) => pairs.push(((**left).clone(), (**right).clone())),
                        _ => return None,
                    }
                }
            }
            // Two of the DISTINCT pairs that both equal one row's values
            // would answer that row twice.
            let mut both_sides = left_tables.to_vec();
            both_sides.extend(right_tables.iter().cloned());
            if !pairs.iter().all(|(outer, inner)| {
                match (
                    bind_expr(inner, &probe_scope, None),
                    bind_expr(outer, &both_sides, None),
                ) {
                    (Ok(inner), Ok(outer)) => distinct_when_compared(&inner, &outer),
                    _ => false,
                }
            }) {
                return None;
            }
            let alias = format!(
                "{WIDENED_PAIRS_PREFIX}{}_{}",
                left_tables.len(),
                pair_tables.len()
            );
            let key = |index: usize| {
                Expr::CompoundIdentifier(vec![
                    Ident::new(alias.clone()),
                    Ident::new(format!("k{index}")),
                ])
            };
            let mut anchors = Vec::new();
            for (index, (outer, _)) in pairs.iter().enumerate() {
                if right_only(outer) {
                    anchors.push(equal(outer.clone(), key(index)));
                } else {
                    outer_on.push(equal(key(index), outer.clone()));
                }
            }
            if anchors.is_empty() {
                return None;
            }
            let mut pairs_query = subquery.clone();
            let SetExpr::Select(select) = pairs_query.body.as_mut() else {
                return None;
            };
            select.distinct = Some(Distinct::Distinct);
            select.projection = pairs
                .into_iter()
                .enumerate()
                .map(|(index, (_, inner))| SelectItem::ExprWithAlias {
                    expr: inner,
                    alias: Ident::new(format!("k{index}")),
                })
                .collect();
            select.selection = and_all(&local);
            pair_tables.push((pairs_query, alias, anchors));
        }
        if let Some((_, _, anchors)) = pair_tables.first_mut() {
            anchors.append(&mut right_filters);
        } else {
            return None;
        }
        let joins = pair_tables
            .into_iter()
            .map(|(query, alias, anchors)| {
                let anchors = anchors.iter().collect::<Vec<_>>();
                Join {
                    relation: TableFactor::Derived {
                        lateral: false,
                        subquery: Box::new(query),
                        alias: Some(TableAlias {
                            explicit: true,
                            name: Ident::new(alias),
                            columns: Vec::new(),
                            at: None,
                        }),
                        sample: None,
                    },
                    global: false,
                    join_operator: JoinOperator::Inner(JoinConstraint::On(
                        and_all(&anchors).expect("every pair table has an anchor"),
                    )),
                }
            })
            .collect();
        let widened = TableFactor::NestedJoin {
            table_with_joins: Box::new(TableWithJoins {
                relation: factor.clone(),
                joins,
            }),
            alias: None,
        };
        let outer_on = outer_on.iter().collect::<Vec<_>>();
        let condition =
            and_all(&outer_on).unwrap_or_else(|| Expr::Value(SqlValue::Boolean(true).into()));
        Some((widened, condition))
    }

    /// Rewrites one correlated scalar subquery from the select list into a
    /// scalar or LEFT JOIN. Aggregate forms group by their correlation keys;
    /// non-aggregate lookups use scalar-join semantics so the executor raises
    /// `MySQL`'s cardinality error if an outer row matches more than one row.
    /// Returns the replacement expression and whether the caller must fold
    /// NULL to zero (COUNT over an absent group).
    #[allow(clippy::too_many_lines)] // linear canonical-shape validation reads best unsplit
    fn decorrelate_scalar(
        &self,
        subquery: &Query,
        from: &mut Vec<BoundFrom>,
        tables: &mut Vec<BoundTable>,
        ctes: &[BoundCte],
    ) -> Result<(Expr, bool, ScalarCorrelation), BindError> {
        let unsupported = || BindError::UnsupportedSubquery(subquery.to_string());
        let SetExpr::Select(inner) = subquery.body.as_ref() else {
            return Err(unsupported());
        };
        let simple = inner.from.len() == 1
            && inner.from[0].joins.is_empty()
            && matches!(inner.group_by, GroupByExpr::Expressions(ref exprs, _) if exprs.is_empty())
            && inner.having.is_none()
            && inner.distinct.is_none()
            && subquery.limit_clause.is_none()
            && subquery.order_by.is_none();
        if !simple {
            return Err(unsupported());
        }
        let [
            SelectItem::UnnamedExpr(projected)
            | SelectItem::ExprWithAlias {
                expr: projected, ..
            },
        ] = inner.projection.as_slice()
        else {
            return Err(unsupported());
        };
        let function_name = match projected {
            Expr::Function(function) => Some(function.name.to_string().to_ascii_uppercase()),
            _ => None,
        };
        // A window function is computed over the rows the correlation
        // admits, one outer row at a time. Read once for every outer row
        // instead, it has to keep those rows apart, which a partition by
        // the correlation keys does; `SUM(x) OVER ()` is then no aggregate
        // of the subquery either.
        let windowed = has_window_function(projected);
        let aggregate = !windowed
            && function_name
                .as_deref()
                .is_some_and(|name| matches!(name, "COUNT" | "SUM" | "MIN" | "MAX" | "AVG"));
        let counts = aggregate && function_name.as_deref() == Some("COUNT");
        let probe_table = self.bind_table(&inner.from[0].relation, ctes, None)?;
        if tables.iter().any(|existing| {
            existing
                .relation_name
                .eq_ignore_ascii_case(&probe_table.relation_name)
        }) {
            return Err(unsupported());
        }
        let Some(selection) = &inner.selection else {
            return Err(unsupported());
        };
        let probe_scope = vec![probe_table.clone()];
        if !aggregate && !windowed && bind_expr(projected, &probe_scope, None).is_err() {
            return Err(unsupported());
        }
        let mut inner_only: Vec<&Expr> = Vec::new();
        let mut keys: Vec<(String, &Expr)> = Vec::new();
        for conjunct in split_and_conjuncts(selection) {
            if bind_expr(conjunct, &probe_scope, None).is_ok() {
                inner_only.push(conjunct);
                continue;
            }
            let Expr::BinaryOp {
                left,
                op: BinaryOperator::Eq,
                right,
            } = conjunct
            else {
                return Err(unsupported());
            };
            let inner_column = |expr: &Expr| -> Option<String> {
                let bound = bind_expr(expr, &probe_scope, None).ok()?;
                match bound.kind {
                    BoundExprKind::Column(column) => Some(column.name),
                    _ => None,
                }
            };
            let (key, outer_side) = if let Some(name) = inner_column(left) {
                (name, right.as_ref())
            } else if let Some(name) = inner_column(right) {
                (name, left.as_ref())
            } else {
                return Err(unsupported());
            };
            if bind_expr(outer_side, tables, None).is_err()
                || keys
                    .iter()
                    .any(|(existing, _)| existing.eq_ignore_ascii_case(&key))
            {
                return Err(unsupported());
            }
            keys.push((key, outer_side));
        }
        if keys.is_empty() {
            return Err(unsupported());
        }
        // The aggregate is grouped by the inner keys, once for every outer
        // row, so the rows a group folds must be the ones the correlation
        // holds equal.
        if (aggregate || windowed)
            && !keys.iter().all(|(name, outer_side)| {
                let inner = Expr::Identifier(Ident::new(name.clone()));
                match (
                    bind_expr(&inner, &probe_scope, None),
                    bind_expr(outer_side, tables, None),
                ) {
                    (Ok(inner), Ok(outer)) => distinct_when_compared(&inner, &outer),
                    _ => false,
                }
            })
        {
            return Err(unsupported());
        }
        let mut derived_query = subquery.clone();
        let SetExpr::Select(derived_select) = derived_query.body.as_mut() else {
            return Err(unsupported());
        };
        let mut projected = projected.clone();
        if windowed {
            let partitioned: std::ops::ControlFlow<()> =
                sqlparser::ast::visit_expressions_mut(&mut projected, |node| {
                    let Expr::Function(function) = node else {
                        return std::ops::ControlFlow::Continue(());
                    };
                    match &mut function.over {
                        Some(sqlparser::ast::WindowType::WindowSpec(spec))
                            if spec.window_name.is_none() =>
                        {
                            spec.partition_by.extend(
                                keys.iter()
                                    .map(|(name, _)| Expr::Identifier(Ident::new(name.clone()))),
                            );
                            std::ops::ControlFlow::Continue(())
                        }
                        Some(_) => std::ops::ControlFlow::Break(()),
                        None => std::ops::ControlFlow::Continue(()),
                    }
                });
            if partitioned.is_break() {
                return Err(unsupported());
            }
        }
        derived_select.projection = keys
            .iter()
            .map(|(name, _)| SelectItem::UnnamedExpr(Expr::Identifier(Ident::new(name.clone()))))
            .chain(std::iter::once(SelectItem::ExprWithAlias {
                expr: projected,
                alias: Ident::new(SCALAR_VALUE_COLUMN),
            }))
            .collect();
        derived_select.selection = crate::join_all(
            inner_only.iter().map(|conjunct| (*conjunct).clone()),
            &and_ast,
        );
        if aggregate {
            derived_select.group_by = GroupByExpr::Expressions(
                keys.iter()
                    .map(|(name, _)| Expr::Identifier(Ident::new(name.clone())))
                    .collect(),
                Vec::new(),
            );
        }
        let outer_scope = tables.clone();
        let alias = format!("{SCALAR_TABLE_PREFIX}{}", tables.len());
        let input = self.bind_query(&derived_query, ctes)?;
        // An aggregate under the window would have made one row of the
        // correlated rows first; the partitions cannot stand in for that.
        if windowed && !input.aggregates.is_empty() {
            return Err(unsupported());
        }
        let mut derived = self.bind_derived_table(alias.clone(), alias.clone(), &[], input);
        // The derived table is the rewrite's, not the query's: its key
        // columns carry the inner table's names, and an unqualified name in
        // the outer query - `SELECT id, (SELECT COUNT(*) FROM r WHERE
        // r.id = o.id) FROM o` - must keep meaning the outer query's own
        // column rather than become ambiguous with them. Everything the
        // rewrite itself writes reaches them qualified.
        for column in &mut derived.columns {
            column.using_shadowed = true;
        }
        tables.push(derived.clone());
        let equalities = keys.iter().map(|(name, outer_side)| Expr::BinaryOp {
            left: Box::new(Expr::CompoundIdentifier(vec![
                Ident::new(alias.clone()),
                Ident::new(name.clone()),
            ])),
            op: BinaryOperator::Eq,
            right: Box::new((*outer_side).clone()),
        });
        let condition_ast =
            crate::join_all(equalities, &and_ast).expect("correlation keys are non-empty");
        let condition = match bind_expr(&condition_ast, tables, None) {
            Ok(condition) => condition,
            Err(error) => {
                tables.pop();
                return Err(error);
            }
        };
        let Some(last) = join_chain(from, Some(&condition)) else {
            tables.pop();
            return Err(unsupported());
        };
        last.joins.push(BoundJoin {
            scalar_aggregate: aggregate,
            kind: if aggregate {
                BoundJoinKind::Left
            } else {
                BoundJoinKind::Scalar
            },
            table: derived,
            condition: Some(condition),
        });
        // The OUTER half of each correlation key. Physical identity, not
        // the whole expression: GROUP BY binds against the table list AFTER
        // this derived table joins it, so two bindings of the same column
        // are equal in meaning and not necessarily in structure.
        let outer = keys
            .iter()
            .filter_map(
                |(_, outer_side)| match bind_expr(outer_side, &outer_scope, None) {
                    Ok(BoundExpr {
                        kind: BoundExprKind::Column(column),
                        ..
                    }) => Some((column.table_id, column.column_id)),
                    _ => None,
                },
            )
            .collect::<Vec<_>>();
        let complete = outer.len() == keys.len();
        Ok((
            Expr::CompoundIdentifier(vec![
                Ident::new(alias.clone()),
                Ident::new(SCALAR_VALUE_COLUMN),
            ]),
            counts,
            ScalarCorrelation {
                alias,
                outer,
                complete,
            },
        ))
    }

    /// Rebinds a decorrelated subquery as a derived relation that keeps its
    /// inner-only conjuncts as a filter, exposing every inner column under
    /// the original relation name so the correlation equality still binds.
    fn filtered_join_input(
        &self,
        subquery: &Query,
        probe_table: &BoundTable,
        inner_only: &[&Expr],
        ctes: &[BoundCte],
    ) -> Option<BoundTable> {
        let filter = crate::join_all(
            inner_only.iter().map(|conjunct| (*conjunct).clone()),
            &and_ast,
        )?;
        let mut derived_query = subquery.clone();
        let SetExpr::Select(derived_select) = derived_query.body.as_mut() else {
            return None;
        };
        derived_select.projection =
            vec![SelectItem::Wildcard(WildcardAdditionalOptions::default())];
        derived_select.selection = Some(filter);
        let input = self.bind_query(&derived_query, ctes).ok()?;
        Some(self.bind_derived_table(
            probe_table.relation_name.clone(),
            probe_table.relation_name.clone(),
            &[],
            input,
        ))
    }

    #[allow(clippy::too_many_lines)] // linear join-constraint dispatch reads best unsplit
    fn bind_from(&self, select: &Select, ctes: &[BoundCte]) -> Result<BoundFromScope, BindError> {
        // FROM DUAL is MySQL's spelling of no table at all; DUAL cannot be
        // a real table there.
        if let [
            TableWithJoins {
                relation: TableFactor::Table { name, .. },
                joins,
            },
        ] = select.from.as_slice()
            && joins.is_empty()
            && name.0.len() == 1
            && name.0[0]
                .as_ident()
                .is_some_and(|ident| ident.value.eq_ignore_ascii_case("dual"))
        {
            return self.bind_from_items(&[], ctes);
        }
        self.bind_from_items(&select.from, ctes)
    }

    #[allow(clippy::too_many_lines)] // linear join-constraint dispatch reads best unsplit
    fn bind_from_items(
        &self,
        from_items: &[TableWithJoins],
        ctes: &[BoundCte],
    ) -> Result<BoundFromScope, BindError> {
        let mut from = Vec::with_capacity(from_items.len());
        let mut tables = Vec::new();
        // Column order an unqualified `*` expands to. USING/NATURAL joins
        // reorder it per the standard MySQL follows: join columns first
        // (left occurrence), then the remaining left columns, then the
        // remaining right columns.
        let mut wildcard_order: Vec<BoundColumn> = Vec::new();
        for table_with_joins in from_items {
            let flattened = flatten_parenthesized_root_joins(table_with_joins)?;
            let table_with_joins = flattened.as_ref().unwrap_or(table_with_joins);
            // MySQL RIGHT JOIN is LEFT JOIN with swapped inputs. In a longer
            // chain, everything joined so far is the left operand, so the
            // rewrite wraps that prefix as a nested group and makes it the
            // LEFT JOIN's right input - the bushy shape bind_join_relation
            // already lowers as a derived input.
            let flipped = rewrite_right_joins(table_with_joins);
            let written_order = flipped
                .as_ref()
                .and_then(|_| on_join_relation_order(table_with_joins));
            let table_with_joins = flipped.as_ref().unwrap_or(table_with_joins);
            let base = self.bind_from_factor(&table_with_joins.relation, ctes, &tables)?;
            reject_duplicate_relation(&tables, &base)?;
            tables.push(base.clone());
            let mut item_wildcard: Vec<BoundColumn> = base.columns.clone();

            let mut joins = Vec::with_capacity(table_with_joins.joins.len());
            for join in &table_with_joins.joins {
                if join.global {
                    return Err(BindError::UnsupportedQueryClause(join.to_string()));
                }
                let (kind, mut constraint) = bind_join_operator(&join.join_operator)?;
                let mut relation = self.bind_join_relation(&join.relation, ctes, &tables)?;
                for visible in &relation.tables {
                    reject_duplicate_relation(&tables, visible)?;
                }
                let lateral = relation.table.lateral;
                // A LATERAL table is evaluated per row of what precedes it,
                // so only the joins that keep those rows in place can carry
                // one.
                if lateral
                    && !matches!(
                        kind,
                        BoundJoinKind::Inner | BoundJoinKind::Cross | BoundJoinKind::Left
                    )
                {
                    return Err(BindError::UnsupportedLateral(format!(
                        "a LATERAL derived table in this kind of join: {join}"
                    )));
                }
                // A LEFT join whose ON reaches its left side through a
                // subquery is answered by widening the right input when the
                // shape allows (widen_outer_join_right): hash joins, no
                // per-row executions. Anything the widening cannot take -
                // negated forms, inequality correlations, a subquery with its
                // own joins or grouping - stays as written and runs on the
                // dependent join path, which resolves the subquery against
                // each candidate pair of rows.
                let widened_constraint;
                if kind == BoundJoinKind::Left
                    && let JoinConstraint::On(condition) = constraint
                    && self
                        .left_correlated_subquery(condition, &relation.tables, ctes)
                        .is_some()
                    && let Some((widened_relation, widened)) = self.widened_outer_join(
                        &join.relation,
                        condition,
                        &tables,
                        &relation.tables,
                        ctes,
                    )
                {
                    relation = widened_relation;
                    widened_constraint = JoinConstraint::On(widened);
                    constraint = &widened_constraint;
                }
                if matches!(kind, BoundJoinKind::Left | BoundJoinKind::Scalar) {
                    for column in &mut relation.table.columns {
                        column.nullable = true;
                    }
                    for column in &mut relation.wildcard_order {
                        column.nullable = true;
                    }
                    for visible in &mut relation.tables {
                        for column in &mut visible.columns {
                            column.nullable = true;
                        }
                    }
                }
                // Kept for the outer-join check below: a subquery that binds
                // against the right side alone needs nothing from the left.
                let right_tables = relation.tables.clone();
                tables.extend(relation.tables);
                let table = relation.table;
                let condition = match constraint {
                    JoinConstraint::On(condition) => {
                        item_wildcard.extend(relation.wildcard_order.iter().cloned());
                        // An INNER join's ON was hoisted to WHERE before
                        // binding, and a LEFT join's runs on the dependent
                        // join path when it was not widened above. Any other
                        // kind reaching its left side through a subquery has
                        // no path that answers it, and a refusal beats a
                        // wrong number nobody can see is wrong.
                        if !matches!(kind, BoundJoinKind::Inner | BoundJoinKind::Left)
                            && let Some(subquery) =
                                self.left_correlated_subquery(condition, &right_tables, ctes)
                        {
                            return Err(outer_join_refusal(subquery));
                        }
                        let join_scope = expression_scope(&tables, &self.outer_tables);
                        let resolve_subquery =
                            |query: &Query| self.bind_subquery(query, ctes, &join_scope);
                        Some(bind_expr(condition, &join_scope, Some(&resolve_subquery))?)
                    }
                    JoinConstraint::None if kind == BoundJoinKind::Cross => {
                        item_wildcard.extend(relation.wildcard_order.iter().cloned());
                        None
                    }
                    JoinConstraint::None if kind == BoundJoinKind::Inner => {
                        item_wildcard.extend(relation.wildcard_order.iter().cloned());
                        None
                    }
                    JoinConstraint::Using(names) if kind != BoundJoinKind::Cross => {
                        let columns = names
                            .iter()
                            .map(|name| {
                                let parts = object_name_parts(name)?;
                                match parts.as_slice() {
                                    [column] => Ok((*column).to_owned()),
                                    _ => Err(BindError::UnsupportedJoinConstraint(format!(
                                        "USING({name})"
                                    ))),
                                }
                            })
                            .collect::<Result<Vec<_>, _>>()?;
                        Some(Self::bind_using_join(
                            &columns,
                            &relation.wildcard_order,
                            &mut item_wildcard,
                            &mut tables,
                        )?)
                    }
                    JoinConstraint::Natural if kind != BoundJoinKind::Cross => {
                        // NATURAL join columns are the shared names, in the
                        // order the left side exposes them. No shared names
                        // means a plain unconditioned inner join.
                        let columns = item_wildcard
                            .iter()
                            .filter(|column| !column.using_shadowed)
                            .filter(|column| {
                                relation
                                    .wildcard_order
                                    .iter()
                                    .any(|right| right.name.eq_ignore_ascii_case(&column.name))
                            })
                            .map(|column| column.name.clone())
                            .collect::<Vec<_>>();
                        if columns.is_empty() {
                            item_wildcard.extend(relation.wildcard_order.iter().cloned());
                            None
                        } else {
                            Some(Self::bind_using_join(
                                &columns,
                                &relation.wildcard_order,
                                &mut item_wildcard,
                                &mut tables,
                            )?)
                        }
                    }
                    JoinConstraint::Using(_) | JoinConstraint::Natural | JoinConstraint::None => {
                        return Err(BindError::UnsupportedJoinConstraint(format!(
                            "{constraint:?}"
                        )));
                    }
                };
                if let Some(condition) = &condition
                    && !is_truth_value(condition.data_type)
                {
                    return Err(BindError::ExpectedPredicate {
                        actual: condition.data_type,
                    });
                }
                // The ON condition of a LATERAL join is tested pair by pair
                // as the pairs are produced, with no subquery to resolve.
                if lateral
                    && let Some(condition) = &condition
                    && bound_contains_subquery(condition)
                {
                    return Err(BindError::UnsupportedLateral(
                        "a subquery in the ON condition of a join to a LATERAL derived table"
                            .to_owned(),
                    ));
                }
                joins.push(BoundJoin {
                    scalar_aggregate: false,
                    kind,
                    table,
                    condition,
                });
            }
            if let Some(order) = written_order {
                item_wildcard.sort_by_key(|column| {
                    order
                        .iter()
                        .position(|name| name.eq_ignore_ascii_case(&column.relation_name))
                        .unwrap_or(usize::MAX)
                });
            }
            from.push(BoundFrom { base, joins });
            wildcard_order.append(&mut item_wildcard);
        }
        Ok(BoundFromScope {
            from,
            tables,
            wildcard_order,
        })
    }

    /// Binds the right side of a join. `preceding` holds the relations to
    /// its left in the FROM clause, which a `LATERAL` derived table may
    /// read.
    fn bind_join_relation(
        &self,
        factor: &TableFactor,
        ctes: &[BoundCte],
        preceding: &[BoundTable],
    ) -> Result<BoundJoinRelation, BindError> {
        let TableFactor::NestedJoin {
            table_with_joins,
            alias,
        } = factor
        else {
            let table = self.bind_from_factor(factor, ctes, preceding)?;
            return Ok(BoundJoinRelation {
                wildcard_order: table.columns.clone(),
                tables: vec![table.clone()],
                table,
            });
        };
        if alias.is_some() {
            return Err(BindError::UnsupportedTableFactor(factor.to_string()));
        }
        // A join group is evaluated as one derived input, with nothing to
        // its left in reach, so a LATERAL table inside it could not be
        // given the rows it may read.
        if joins_contain_lateral(table_with_joins) {
            return Err(BindError::UnsupportedLateral(format!(
                "a LATERAL derived table inside a parenthesized join, or to the left of a \
                 RIGHT JOIN that follows another join: {factor}"
            )));
        }

        let scope = self.bind_from_items(std::slice::from_ref(table_with_joins), ctes)?;
        if scope
            .from
            .iter()
            .flat_map(|source| &source.joins)
            .any(|join| {
                !matches!(
                    join.kind,
                    BoundJoinKind::Inner | BoundJoinKind::Cross | BoundJoinKind::Left
                )
            })
        {
            return Err(BindError::UnsupportedTableFactor(factor.to_string()));
        }
        let columns = scope
            .tables
            .iter()
            .flat_map(|table| table.columns.iter().cloned())
            .collect::<Vec<_>>();
        let projection = columns
            .iter()
            .cloned()
            .map(|column| BoundProjection {
                name: column.name.clone(),
                expr: BoundExpr::column(column),
            })
            .collect();
        let input = BoundQuery {
            // Overwritten by bind() once the whole query is known.
            text_collation: DEFAULT_TEXT_COLLATION,
            from: scope.from,
            tables: scope.tables.clone(),
            projection,
            filter: None,
            group_by: Vec::new(),
            aggregates: Vec::new(),
            windows: Vec::new(),
            having: None,
            distinct: false,
            order_by: Vec::new(),
            hidden_sort_columns: 0,
            union_all: Vec::new(),
            union_distinct: false,
            set_ops: Vec::new(),
            limit: None,
            recursive: None,
            outer_set: None,
            outer_set_refusal: None,
            levels: 0,
        };
        let table_id = self.next_derived_id.get();
        self.next_derived_id.set(table_id.saturating_sub(1));
        let table = BoundTable {
            database_id: pintail_catalog::DatabaseId::new(u64::MAX),
            table_id: pintail_catalog::TableId::new(table_id),
            database_name: String::new(),
            table_name: "<join-group>".to_owned(),
            relation_name: "<join-group>".to_owned(),
            schema_version: 0,
            columns,
            row_count: None,
            estimated_rows: None,
            key_column_ids: Vec::new(),
            column_statistics: None,
            input: Some(Arc::new(input)),
            lateral: false,
            json_table: None,
        };
        Ok(BoundJoinRelation {
            table,
            tables: scope.tables,
            wildcard_order: scope.wildcard_order,
        })
    }

    /// Desugars one `USING`/`NATURAL` join: binds the equality condition
    /// against the left occurrence of every join column, shadows the right
    /// occurrences from unqualified resolution, and reorders the wildcard
    /// expansion to the standard join-columns-first layout.
    fn bind_using_join(
        columns: &[String],
        right: &[BoundColumn],
        item_wildcard: &mut Vec<BoundColumn>,
        tables: &mut [BoundTable],
    ) -> Result<BoundExpr, BindError> {
        let mut equalities = Vec::with_capacity(columns.len());
        let mut front = Vec::with_capacity(columns.len());
        for name in columns {
            let left_matches = item_wildcard
                .iter()
                .filter(|column| !column.using_shadowed && column.name.eq_ignore_ascii_case(name))
                .cloned()
                .collect::<Vec<_>>();
            let left = match left_matches.as_slice() {
                [column] => column.clone(),
                [] => return Err(BindError::UnknownColumn(name.clone())),
                _ => return Err(BindError::AmbiguousColumn(name.clone())),
            };
            let right_column = right
                .iter()
                .find(|column| column.name.eq_ignore_ascii_case(name))
                .cloned()
                .ok_or_else(|| BindError::UnknownColumn(name.clone()))?;
            let equality = Expr::BinaryOp {
                left: Box::new(Expr::CompoundIdentifier(vec![
                    Ident::new(left.relation_name.clone()),
                    Ident::new(left.name.clone()),
                ])),
                op: BinaryOperator::Eq,
                right: Box::new(Expr::CompoundIdentifier(vec![
                    Ident::new(right_column.relation_name.clone()),
                    Ident::new(right_column.name.clone()),
                ])),
            };
            equalities.push(bind_expr(&equality, tables, None)?);
            // Move the left occurrence to the join-column block up front.
            item_wildcard.retain(|column| {
                !(column.relation_name == left.relation_name && column.name == left.name)
            });
            front.push(left);
        }
        // Shadow the consumed right-side columns in the resolution scope
        // only; the executed join schema is untouched.
        for table in tables {
            for column in &mut table.columns {
                if columns
                    .iter()
                    .any(|name| column.name.eq_ignore_ascii_case(name))
                    && right.iter().any(|visible| {
                        visible.relation_name == column.relation_name && visible.name == column.name
                    })
                {
                    column.using_shadowed = true;
                }
            }
        }
        front.append(item_wildcard);
        item_wildcard.extend(front);
        item_wildcard.extend(
            right
                .iter()
                .filter(|column| {
                    !columns
                        .iter()
                        .any(|name| column.name.eq_ignore_ascii_case(name))
                })
                .cloned(),
        );
        Ok(crate::join_all(equalities, &and_bound).expect("USING joins carry at least one column"))
    }

    /// Binds one FROM-clause relation. `preceding` holds the relations to
    /// its left in the same FROM clause: a `LATERAL` derived table may read
    /// their columns, and nothing else may.
    fn bind_from_factor(
        &self,
        factor: &TableFactor,
        ctes: &[BoundCte],
        preceding: &[BoundTable],
    ) -> Result<BoundTable, BindError> {
        // A table function reads the relations written before it as plain
        // columns of its input, not as outer references.
        if matches!(factor, TableFactor::JsonTable { .. }) {
            return self.bind_json_table(factor, preceding);
        }
        let TableFactor::Derived {
            lateral: true,
            subquery,
            ..
        } = factor
        else {
            return self.bind_table(factor, ctes, None);
        };
        // The relations to the left are one more enclosing scope for the
        // derived table's query: its own tables shadow them, and a column
        // read from them is an outer reference like any other.
        let mut outer_tables = expression_scope(preceding, &self.outer_tables);
        for table in &mut outer_tables {
            for column in &mut table.columns {
                column.outer = true;
                column.scope_depth = column.scope_depth.saturating_add(1);
            }
        }
        let nested = Self {
            catalog: self.catalog,
            current_database: self.current_database,
            next_derived_id: Cell::new(self.next_derived_id.get()),
            outer_tables,
            source: self.source,
        };
        let input = nested.bind_query(subquery, ctes);
        self.next_derived_id.set(nested.next_derived_id.get());
        let input = input?;
        // Only a table that does read what precedes it is evaluated per
        // row; one that reads nothing there is an ordinary derived table.
        let reads_preceding = input.any_column(&|column| {
            column.outer
                && preceding.iter().any(|table| {
                    table.database_id == column.database_id
                        && table.table_id == column.table_id
                        && table
                            .relation_name
                            .eq_ignore_ascii_case(&column.relation_name)
                })
        });
        let mut table = self.bind_table(factor, ctes, Some(input))?;
        table.lateral = reads_preceding;
        Ok(table)
    }

    /// Binds a table reference or a derived table. `lateral_input` is the
    /// already-bound query of a `LATERAL` derived table.
    #[allow(clippy::too_many_lines)]
    fn bind_table(
        &self,
        factor: &TableFactor,
        ctes: &[BoundCte],
        lateral_input: Option<BoundQuery>,
    ) -> Result<BoundTable, BindError> {
        if let TableFactor::Derived {
            lateral,
            subquery,
            alias,
            sample,
        } = factor
        {
            if (*lateral && lateral_input.is_none()) || sample.is_some() {
                return Err(BindError::UnsupportedTableFactor(factor.to_string()));
            }
            let alias = alias
                .as_ref()
                .ok_or_else(|| BindError::UnsupportedTableFactor(factor.to_string()))?;
            if alias.at.is_some() {
                return Err(BindError::UnsupportedTableFactor(factor.to_string()));
            }
            let input = match lateral_input {
                Some(input) => input,
                None => self.bind_query(subquery, ctes)?,
            };
            // `(SELECT ..) AS d (a, b)` names the derived table's columns
            // itself, in order, whatever the query calls them.
            let column_names = alias
                .columns
                .iter()
                .map(|column| column.name.value.clone())
                .collect::<Vec<_>>();
            let produced = input
                .projection
                .len()
                .saturating_sub(input.hidden_sort_columns);
            if !column_names.is_empty() && column_names.len() != produced {
                return Err(BindError::IncompatibleSetOperation(format!(
                    "derived table {} declares {} columns but produces {produced}",
                    alias.name.value,
                    column_names.len(),
                )));
            }
            return Ok(self.bind_derived_table(
                alias.name.value.clone(),
                alias.name.value.clone(),
                &column_names,
                input,
            ));
        }

        let TableFactor::Table {
            name,
            alias,
            args,
            with_hints,
            version,
            with_ordinality,
            partitions,
            json_path,
            sample,
            index_hints,
        } = factor
        else {
            return Err(BindError::UnsupportedTableFactor(factor.to_string()));
        };
        if args.is_some()
            || !with_hints.is_empty()
            || version.is_some()
            || *with_ordinality
            || !partitions.is_empty()
            || json_path.is_some()
            || sample.is_some()
            || !index_hints.is_empty()
        {
            return Err(BindError::UnsupportedTableFactor(factor.to_string()));
        }
        if let Some(alias) = alias
            && (!alias.columns.is_empty() || alias.at.is_some())
        {
            return Err(BindError::UnsupportedTableFactor(factor.to_string()));
        }

        let parts = object_name_parts(name)?;
        if let [name] = parts.as_slice()
            && let Some(cte) = ctes
                .iter()
                .rev()
                .find(|cte| cte.name.eq_ignore_ascii_case(name))
        {
            let relation_name = alias
                .as_ref()
                .map_or_else(|| cte.name.clone(), |alias| alias.name.value.clone());
            // A recursive self-reference scans the working table rather
            // than inlining the CTE body.
            if let Some(working) = &cte.working {
                let mut table = working.clone();
                table.relation_name.clone_from(&relation_name);
                for column in &mut table.columns {
                    column.relation_name.clone_from(&relation_name);
                }
                return Ok(table);
            }
            return Ok(self.derived_table(
                cte.name.clone(),
                relation_name,
                &cte.column_names,
                cte.query.clone(),
            ));
        }

        let (database, table) = self.resolve_table(name)?;
        let relation_name = alias
            .as_ref()
            .map_or_else(|| table.name().to_owned(), |alias| alias.name.value.clone());
        let columns = table
            .schema()
            .columns()
            .iter()
            .map(|column| BoundColumn {
                database_id: database.id(),
                table_id: table.id(),
                column_id: column.id(),
                relation_name: relation_name.clone(),
                name: column.name().to_owned(),
                data_type: column.data_type(),
                nullable: column.is_nullable(),
                collation: column.collation().map(str::to_owned),
                enum_labels: column
                    .enum_labels()
                    .map(|labels| std::sync::Arc::new(labels.to_vec())),
                geometry: column.is_geometry(),
                timestamp: column.is_timestamp(),
                binary_width: column.binary_width(),
                bit_width: column.bit_width(),
                float_decimals: column.float_decimals(),
                outer: false,
                scope_depth: 0,
                using_shadowed: false,
                declared_set: column.set_members().is_some(),
            })
            .collect();

        Ok(BoundTable {
            database_id: database.id(),
            table_id: table.id(),
            database_name: database.name().to_owned(),
            table_name: table.name().to_owned(),
            relation_name,
            schema_version: table.schema().version(),
            columns,
            row_count: table.statistics().row_count(),
            estimated_rows: table.statistics().estimated_row_count(),
            key_column_ids: table.key_column_ids().to_vec(),
            column_statistics: table.column_statistics().cloned(),
            input: None,
            lateral: false,
            json_table: None,
        })
    }

    fn bind_derived_table(
        &self,
        table_name: String,
        relation_name: String,
        column_names: &[String],
        input: BoundQuery,
    ) -> BoundTable {
        let input = SharedInput::new(input);
        self.derived_table(table_name, relation_name, column_names, input)
    }

    fn derived_table(
        &self,
        table_name: String,
        relation_name: String,
        column_names: &[String],
        input: SharedInput,
    ) -> BoundTable {
        let SharedInput {
            query: input,
            instants,
        } = input;
        let table_id = self.next_derived_id.get();
        self.next_derived_id.set(table_id.saturating_sub(1));
        let table_id = pintail_catalog::TableId::new(table_id);
        let database_id = pintail_catalog::DatabaseId::new(u64::MAX);
        let columns = input
            .projection
            .iter()
            .take(instants.len())
            .enumerate()
            .inspect(|_| crate::planning::check())
            .map(|(index, projection)| BoundColumn {
                database_id,
                table_id,
                column_id: u32::try_from(index + 1).unwrap_or(u32::MAX - 3),
                relation_name: relation_name.clone(),
                name: column_names
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| projection.name.clone()),
                data_type: projection.expr.data_type.unwrap_or(DataType::Utf8),
                // A step may answer NULL where the first part does not.
                nullable: projection.expr.nullable || input.recursive.is_some(),
                collation: input.result_collation(&projection.expr),
                enum_labels: None,
                geometry: false,
                timestamp: instants[index],
                binary_width: input.result_binary_width(&projection.expr),
                bit_width: input.output_bit_width(index),
                float_decimals: projection.expr.numeric_decimals(&input.aggregates),
                outer: false,
                scope_depth: 0,
                using_shadowed: false,
                declared_set: false,
            })
            .collect();
        BoundTable {
            database_id,
            table_id,
            database_name: String::new(),
            table_name,
            relation_name,
            schema_version: 0,
            columns,
            row_count: None,
            estimated_rows: None,
            key_column_ids: Vec::new(),
            column_statistics: None,
            input: Some(input),
            lateral: false,
            json_table: None,
        }
    }

    fn resolve_table(&self, name: &ObjectName) -> Result<(&DatabaseEntry, &TableEntry), BindError> {
        let parts = object_name_parts(name)?;
        let (database_name, table_name) = match parts.as_slice() {
            [table] => (
                self.current_database.ok_or(BindError::NoCurrentDatabase)?,
                *table,
            ),
            [database, table] => (*database, *table),
            _ => return Err(BindError::InvalidObjectName(name.to_string())),
        };
        let database = self
            .catalog
            .database(database_name)
            .ok_or_else(|| BindError::UnknownDatabase(database_name.to_owned()))?;
        let table = database
            .table(table_name)
            .ok_or_else(|| BindError::UnknownTable {
                database: database.name().to_owned(),
                table: table_name.to_owned(),
            })?;
        Ok((database, table))
    }
}

/// Whether a join tree holds a `LATERAL` derived table at any depth.
fn joins_contain_lateral(item: &TableWithJoins) -> bool {
    fn factor(factor: &TableFactor) -> bool {
        match factor {
            TableFactor::Derived { lateral, .. } => *lateral,
            TableFactor::NestedJoin {
                table_with_joins, ..
            } => joins_contain_lateral(table_with_joins),
            _ => false,
        }
    }
    factor(&item.relation) || item.joins.iter().any(|join| factor(&join.relation))
}

/// Whether a bound expression still holds a subquery to resolve.
fn bound_contains_subquery(expr: &BoundExpr) -> bool {
    match &expr.kind {
        BoundExprKind::ScalarSubquery(_)
        | BoundExprKind::ExistsSubquery { .. }
        | BoundExprKind::InSubquery { .. } => true,
        BoundExprKind::PreparedIn { expr, .. }
        | BoundExprKind::Unary { expr, .. }
        | BoundExprKind::IsNull { expr, .. } => bound_contains_subquery(expr),
        BoundExprKind::Binary { left, right, .. } => {
            bound_contains_subquery(left) || bound_contains_subquery(right)
        }
        BoundExprKind::Scalar { args, .. } => args.iter().any(bound_contains_subquery),
        BoundExprKind::Column(_)
        | BoundExprKind::GroupKey(_)
        | BoundExprKind::Aggregate(_)
        | BoundExprKind::Window(_)
        | BoundExprKind::Literal(_) => false,
    }
}

fn reject_duplicate_relation(tables: &[BoundTable], table: &BoundTable) -> Result<(), BindError> {
    if tables.iter().any(|existing| {
        existing
            .relation_name
            .eq_ignore_ascii_case(&table.relation_name)
    }) {
        Err(BindError::DuplicateRelation(table.relation_name.clone()))
    } else {
        Ok(())
    }
}

/// The stored TIMESTAMP column under a session-zone reading of it.
fn column_instant(expr: &BoundExpr) -> Option<&BoundExpr> {
    expr.session_timestamp_source()
        .filter(|source| matches!(source.kind, BoundExprKind::Column(_)))
}

/// The stored TIMESTAMP under a session-zone reading, when `expr` is one.
fn stored_instant(expr: &BoundExpr) -> Option<&BoundExpr> {
    expr.session_timestamp_source().filter(|source| {
        matches!(
            source.kind,
            BoundExprKind::Column(_) | BoundExprKind::GroupKey(_)
        )
    })
}

/// Whether every branch of a set operation reads a stored TIMESTAMP in
/// output column `index`.
fn branches_read_instants(query: &BoundQuery, index: usize) -> bool {
    query
        .projection
        .get(index)
        .is_some_and(|projection| stored_instant(&projection.expr).is_some())
        && query
            .union_all
            .iter()
            .all(|branch| branches_read_instants(branch, index))
        && query
            .set_ops
            .iter()
            .all(|(_, branch)| branches_read_instants(branch, index))
}

/// A set operation that returns TIMESTAMP columns to the client compares
/// its rows by the instants they store, as `MySQL`'s union result does when
/// the mode keeps instants in its copy, while the client still reads each
/// in the session zone. Each such column gains a hidden twin carrying the
/// instant in every branch: rows differ where their instants do, ORDER BY
/// over the column sorts by the twin, and the twins are trimmed after it.
fn deduplicate_union_by_instants(query: &mut BoundQuery) {
    if query.recursive.is_some()
        || (query.union_all.is_empty() && query.set_ops.is_empty())
        || crate::session_parse_mode().copies_temporals_by_reading()
    {
        return;
    }
    let visible = query.projection.len() - query.hidden_sort_columns;
    for index in 0..visible {
        if !branches_read_instants(query, index) {
            continue;
        }
        let twin = query.projection.len();
        append_instant_twin(query, index);
        for key in &mut query.order_by {
            if key.index == index {
                key.index = twin;
            }
        }
        query.hidden_sort_columns += 1;
    }
}

/// Appends the instant output column `index` reads to every branch.
fn append_instant_twin(query: &mut BoundQuery, index: usize) {
    if let Some(stored) = stored_instant(&query.projection[index].expr).cloned() {
        query.projection.push(BoundProjection {
            name: format!("<instant-{index}>"),
            expr: stored,
        });
    }
    for branch in &mut query.union_all {
        append_instant_twin(branch, index);
    }
    for (_, branch) in &mut query.set_ops {
        append_instant_twin(branch, index);
    }
}

/// Replaces output column `index` of every branch by the instant it reads.
fn carry_branch_instants(query: &mut BoundQuery, index: usize) {
    if let Some(projection) = query.projection.get_mut(index)
        && let Some(stored) = stored_instant(&projection.expr).cloned()
    {
        projection.expr = stored;
    }
    for branch in &mut query.union_all {
        carry_branch_instants(branch, index);
    }
    for (_, branch) in &mut query.set_ops {
        carry_branch_instants(branch, index);
    }
}

/// Marks an explicit calendar CAST of a TIMESTAMP column in its policy
/// (bit 4): `MySQL` reads that column's zero as no date under
/// `NO_ZERO_DATE`, where a zero DATE or DATETIME casts to itself.
fn refuse_cast_timestamp_zero(mut cast: BoundExpr) -> BoundExpr {
    if let BoundExprKind::Scalar {
        function:
            ScalarFunction::Cast(DataType::Date32 | DataType::DateTime64 { .. })
            | ScalarFunction::DeclaredCast {
                target: DataType::Date32 | DataType::DateTime64 { .. },
                ..
            },
        args,
    } = &mut cast.kind
        && let [source, policy] = args.as_mut_slice()
        && source.is_source_timestamp()
        && let BoundExprKind::Literal(Value::UInt64(policy)) = &mut policy.kind
    {
        *policy |= 0b1_0000;
    }
    cast
}

/// The name of the derived table a set operation is read through as an
/// operand of the next.
pub(super) const SET_OPERAND: &str = "<set-operand>";

fn unify_union_layout(left: &mut BoundQuery, right: &mut BoundQuery) -> Result<(), BindError> {
    if left.projection.len() != right.projection.len() {
        return Err(BindError::IncompatibleSetOperation(
            "UNION ALL branches have different column counts".to_owned(),
        ));
    }
    for index in 0..left.projection.len() {
        let left_expr = &left.projection[index].expr;
        let right_expr = &right.projection[index].expr;
        let mut unified = unify_union_types(left_expr.data_type, right_expr.data_type);
        // A BIT beside a FLOAT makes it a DOUBLE.
        if unified == Some(Some(DataType::Float32))
            && (left.output_bit_width(index).is_some() || right.output_bit_width(index).is_some())
        {
            unified = Some(Some(DataType::Float64));
        }
        let Some(unified) = unified else {
            return Err(BindError::IncompatibleSetOperation(format!(
                "UNION ALL column {} has types {:?} and {:?}",
                index + 1,
                left_expr.data_type,
                right_expr.data_type
            )));
        };
        // Two text columns whose collations tie have no collation the
        // result could carry.
        if matches!(left_expr.kind, BoundExprKind::Column(_))
            && matches!(right_expr.kind, BoundExprKind::Column(_))
            && let (Some(left_collation), Some(right_collation)) =
                (left_expr.text_collation(), right_expr.text_collation())
            && collations_tie(left_collation, right_collation)
        {
            return Err(BindError::IllegalCollationMix {
                message: "Illegal mix of collations for operation 'UNION'".to_owned(),
                pair: false,
            });
        }
        let nullable = left_expr.nullable || right_expr.nullable;
        // Branches united before have this type already, and going through
        // all of them for each new one would take the square of a long list.
        let left_expr = &left.projection[index].expr;
        let united = !left.union_all.is_empty()
            && left_expr.data_type == unified
            && left_expr.nullable == nullable;
        if !united {
            coerce_union_projection(left, index, unified, nullable);
        }
        coerce_union_projection(right, index, unified, nullable);
    }

    Ok(())
}

fn coerce_union_projection(
    query: &mut BoundQuery,
    index: usize,
    target: Option<DataType>,
    nullable: bool,
) {
    if let Some(target) = target {
        release_wrapped_year(query, index, target);
    }
    let expression = &mut query.projection[index].expr;
    if let Some(target) = target {
        if target == DataType::Binary && expression.data_type == Some(DataType::Utf8) {
            *expression = crate::text_charset::encoded(expression.clone());
        }
        release_clamped_year(expression, target);
        if expression.data_type == Some(DataType::Year) {
            clamp_year_beside_tinyint(expression, target);
        }
        // Integers execute as 64-bit values of their sign, so widening one
        // within its sign only changes the declared type. An unsigned one
        // in a signed column is converted: the column holds signed values.
        let source = expression.data_type.filter(|source| integral(*source));
        match source {
            Some(source) if integral(target) => {
                let carrier = target.storage_type();
                if source.storage_type() != carrier {
                    wrap_in_cast(expression, carrier);
                }
            }
            _ => wrap_in_cast(expression, target),
        }
    }
    expression.data_type = target;
    expression.nullable = nullable;
    if target == Some(DataType::Utf8) {
        without_declared_order(expression);
    }
    for branch in &mut query.union_all {
        coerce_union_projection(branch, index, target, nullable);
    }
    for (_, branch) in &mut query.set_ops {
        coerce_union_projection(branch, index, target, nullable);
    }
}

/// Holds a YEAR that a set operation unites with a TINYINT to the TINYINT's
/// range. `MySQL` types that column TINYINT, which no year but 0 fits, and
/// stores 127, or 255 where it is unsigned.
fn clamp_year_beside_tinyint(expression: &mut BoundExpr, target: DataType) {
    let (carrier, top) = match target {
        DataType::Int8 => (DataType::Int64, Value::Int64(i64::from(i8::MAX))),
        DataType::UInt8 => (DataType::UInt64, Value::UInt64(u64::from(u8::MAX))),
        _ => return,
    };
    wrap_in_cast(expression, carrier);
    let nullable = expression.nullable;
    let year = std::mem::replace(
        expression,
        BoundExpr {
            kind: BoundExprKind::Literal(Value::Null),
            data_type: None,
            nullable: true,
        },
    );
    *expression = BoundExpr {
        kind: BoundExprKind::Scalar {
            function: ScalarFunction::Least { decimal: false },
            args: vec![
                year,
                BoundExpr {
                    kind: BoundExprKind::Literal(top),
                    data_type: Some(carrier),
                    nullable: false,
                },
            ],
        },
        data_type: Some(carrier),
        nullable,
    };
}

/// Takes [`clamp_year_beside_tinyint`] back when a later branch widens the
/// column: `MySQL` types it from all of them, and the years then fit.
fn release_clamped_year(expression: &mut BoundExpr, target: DataType) {
    let clamped = matches!(expression.data_type, Some(DataType::Int8 | DataType::UInt8))
        && !matches!(target, DataType::Int8 | DataType::UInt8);
    if clamped
        && let BoundExprKind::Scalar {
            function: ScalarFunction::Least { decimal: false },
            args,
        } = &mut expression.kind
        && let [
            BoundExpr {
                kind:
                    BoundExprKind::Scalar {
                        function: ScalarFunction::Cast(_),
                        args: years,
                    },
                ..
            },
            _,
        ] = args.as_mut_slice()
        && years.len() == 1
        && years[0].data_type == Some(DataType::Year)
        && let Some(year) = years.pop()
    {
        *expression = year;
    }
}

/// [`release_clamped_year`] for a set operation read as one operand of the
/// next: its years are clamped inside it, and it is typed again as the wider
/// column it is part of.
fn release_wrapped_year(query: &mut BoundQuery, index: usize, target: DataType) {
    let expression = &query.projection[index].expr;
    if !matches!(expression.data_type, Some(DataType::Int8 | DataType::UInt8))
        || matches!(target, DataType::Int8 | DataType::UInt8)
    {
        return;
    }
    let [from] = query.from.as_mut_slice() else {
        return;
    };
    let Some(input) = from.base.input.as_mut() else {
        return;
    };
    if from.base.relation_name != SET_OPERAND || !holds_clamped_year(input, index) {
        return;
    }
    let input = std::sync::Arc::make_mut(input);
    let nullable = input.projection[index].expr.nullable;
    let inner = if integral(target) {
        target
    } else {
        DataType::Int64
    };
    coerce_union_projection(input, index, Some(inner), nullable);
    from.base.columns[index].data_type = inner;
    query.tables.clone_from(&vec![from.base.clone()]);
    let expression = &mut query.projection[index].expr;
    expression.data_type = Some(inner);
    if let BoundExprKind::Column(column) = &mut expression.kind {
        column.data_type = inner;
    }
}

/// Whether a branch of `query` holds a year [`clamp_year_beside_tinyint`]
/// clamped in column `index`.
fn holds_clamped_year(query: &BoundQuery, index: usize) -> bool {
    let wrapped = |query: &BoundQuery| {
        query.from.first().is_some_and(|from| {
            from.base.relation_name == SET_OPERAND
                && from
                    .base
                    .input
                    .as_ref()
                    .is_some_and(|input| holds_clamped_year(input, index))
        })
    };
    matches!(
        &query.projection[index].expr.kind,
        BoundExprKind::Scalar { function: ScalarFunction::Least { decimal: false }, args }
            if matches!(
                args.first().map(|year| &year.kind),
                Some(BoundExprKind::Scalar { function: ScalarFunction::Cast(_), args })
                    if args.first().and_then(|year| year.data_type) == Some(DataType::Year)
            )
    ) || wrapped(query)
        || query
            .union_all
            .iter()
            .chain(query.set_ops.iter().map(|(_, branch)| branch))
            .any(|branch| holds_clamped_year(branch, index))
}

/// Makes a set operation's text column plain text. `MySQL` types the column
/// of a UNION, INTERSECT, EXCEPT or recursive CTE as a string even when
/// every branch reads the same ENUM or SET, so above the operation it sorts,
/// groups and compares by the label and reads as a number the way text does.
/// Left alone, a branch's values keep their declaration position and order
/// by it, among themselves and against the other branches' text.
///
/// Only an expression that can hand a stored value through is wrapped: a
/// column (a derived table's included, which no longer says what it reads),
/// a grouping key, an aggregate, a window or a scalar subquery. A function's
/// result is text already.
fn without_declared_order(expression: &mut BoundExpr) {
    if expression.data_type != Some(DataType::Utf8) {
        return;
    }
    let carrier = matches!(
        &expression.kind,
        BoundExprKind::Column(_)
            | BoundExprKind::GroupKey(_)
            | BoundExprKind::Aggregate(_)
            | BoundExprKind::Window(_)
            | BoundExprKind::ScalarSubquery(_)
            | BoundExprKind::Scalar {
                function: ScalarFunction::Collate { .. },
                ..
            }
    );
    if carrier {
        *expression = plain_text(std::mem::replace(
            expression,
            BoundExpr {
                kind: BoundExprKind::Literal(Value::Null),
                data_type: None,
                nullable: true,
            },
        ));
    }
}

/// `expression`'s text with no declaration position (see
/// [`ScalarFunction::PlainText`]).
pub(super) fn plain_text(expression: BoundExpr) -> BoundExpr {
    BoundExpr {
        data_type: expression.data_type,
        nullable: expression.nullable,
        kind: BoundExprKind::Scalar {
            function: ScalarFunction::PlainText,
            args: vec![expression],
        },
    }
}

/// Whether `expression`, selected by `query`, is an ENUM or SET column or
/// an aggregate over one.
fn selects_enum(query: &BoundQuery, expression: &BoundExpr) -> bool {
    match &expression.kind {
        // A bound query numbers its aggregates after its grouping keys.
        BoundExprKind::Aggregate(index) => index
            .checked_sub(query.group_by.len())
            .and_then(|index| query.aggregates.get(index))
            .and_then(|aggregate| aggregate.expr.as_ref())
            .is_some_and(is_declared_column),
        _ => is_declared_column(expression),
    }
}

/// Whether `expression` is an ENUM or SET column itself: a value that
/// carries its declaration position or member mask.
pub(super) fn is_declared_column(expression: &BoundExpr) -> bool {
    matches!(&expression.kind, BoundExprKind::Column(column)
        if column.enum_labels.is_some() || column.declared_set)
}

/// Whether `expression` is an IF, CASE or NULLIF that can hand an ENUM or
/// SET column's value on.
fn chooses_declared(expression: &BoundExpr) -> bool {
    let BoundExprKind::Scalar { function, args } = &expression.kind else {
        return false;
    };
    let hands_on = |branch: &BoundExpr| is_declared_column(branch) || chooses_declared(branch);
    match function {
        ScalarFunction::If => args[1..].iter().any(hands_on),
        ScalarFunction::NullIf => hands_on(&args[0]),
        _ => false,
    }
}

/// An ENUM or SET column as its position or member mask.
pub(super) fn declared_as_number(column: &BoundExpr) -> BoundExpr {
    BoundExpr {
        data_type: Some(DataType::Float64),
        nullable: column.nullable,
        kind: BoundExprKind::Binary {
            op: BinaryOp::Add,
            left: Box::new(column.clone()),
            right: Box::new(BoundExpr {
                data_type: Some(DataType::Int64),
                nullable: false,
                kind: BoundExprKind::Literal(Value::Int64(0)),
            }),
        },
    }
}

/// The number a date, a time or the bytes of a BIT value stands for, as a
/// DOUBLE; `None` for any other branch.
fn own_number(branch: &BoundExpr) -> Option<BoundExpr> {
    if let BoundExprKind::Scalar {
        function: ScalarFunction::BitBytes(_),
        args,
    } = &branch.kind
    {
        return args
            .first()
            .map(|bits| cast_to(bits.clone(), DataType::Float64));
    }
    matches!(
        branch.data_type,
        Some(DataType::Date32 | DataType::DateTime64 { .. } | DataType::Time64 { .. })
    )
    .then(|| cast_to(temporal_as_number(branch.clone()), DataType::Float64))
}

/// Whether `expression` is an IF, CASE or NULLIF that can hand on a value
/// [`own_number`] reads.
fn chooses_own_number(expression: &BoundExpr) -> bool {
    let BoundExprKind::Scalar { function, args } = &expression.kind else {
        return false;
    };
    let hands_on = |branch: &BoundExpr| own_number(branch).is_some() || chooses_own_number(branch);
    match function {
        ScalarFunction::If => args[1..].iter().any(hands_on),
        ScalarFunction::NullIf => hands_on(&args[0]),
        _ => false,
    }
}

/// The subject of an `IN` or `BETWEEN` whose other operands are all numbers,
/// read as a number where it is a choice among ENUM or SET columns.
pub(super) fn choice_among_numbers(mut args: Vec<BoundExpr>) -> Vec<BoundExpr> {
    if chooses_declared(&args[0]) && args[1..].iter().all(compares_as_number) {
        let subject = std::mem::replace(
            &mut args[0],
            BoundExpr {
                kind: BoundExprKind::Literal(Value::Null),
                data_type: None,
                nullable: true,
            },
        );
        args[0] = choice_as_number(subject);
    }
    args
}

/// An IF, CASE or NULLIF read as a number. `MySQL` asks the branch the
/// expression chose for its number, so an ENUM column there answers its
/// position and a SET column its member mask, while the same expression
/// sorts, groups and prints as the label. The value such a function hands
/// on here is plain text, which would read as the label's leading digits;
/// each ENUM or SET branch is therefore read as a number where it stands.
/// Anything else is returned as it came.
pub(super) fn choice_as_number(expression: BoundExpr) -> BoundExpr {
    // A choice that answers text may also hand on a date, a time or the
    // bytes of a BIT value, and each of those is likewise asked for its
    // own number: HHMMSS for a TIME, not the hours its text starts with.
    let text = matches!(
        expression.data_type,
        Some(DataType::Utf8 | DataType::Binary)
    );
    if !(chooses_declared(&expression) || (text && chooses_own_number(&expression))) {
        return expression;
    }
    let BoundExprKind::Scalar { function, args } = &expression.kind else {
        return expression;
    };
    let number = |branch: &BoundExpr| {
        if is_declared_column(branch) {
            declared_as_number(branch)
        } else if text && let Some(number) = own_number(branch) {
            number
        } else {
            choice_as_number(branch.clone())
        }
    };
    let rewritten = match function {
        ScalarFunction::If => function::bind_scalar(
            ScalarFunction::If,
            vec![args[0].clone(), number(&args[1]), number(&args[2])],
        ),
        // NULL where NULLIF answers NULL, and its first argument's number
        // otherwise.
        _ => function::bind_scalar(
            ScalarFunction::If,
            vec![
                BoundExpr {
                    data_type: Some(DataType::Boolean),
                    nullable: false,
                    kind: BoundExprKind::IsNull {
                        expr: Box::new(expression.clone()),
                        negated: false,
                    },
                },
                BoundExpr {
                    data_type: None,
                    nullable: true,
                    kind: BoundExprKind::Literal(Value::Null),
                },
                number(&args[0]),
            ],
        ),
    };
    rewritten.unwrap_or(expression)
}

fn integral(data_type: DataType) -> bool {
    matches!(
        data_type,
        DataType::Boolean
            | DataType::Int8
            | DataType::Int16
            | DataType::Int32
            | DataType::Int64
            | DataType::UInt8
            | DataType::UInt16
            | DataType::UInt32
            | DataType::UInt64
    )
}

/// Wraps an expression in a CAST to its common result type
/// unless it already has it (or is a bare NULL, which any type absorbs).
fn wrap_in_cast(expr: &mut BoundExpr, unified: DataType) {
    if expr.data_type == Some(unified) || matches!(expr.kind, BoundExprKind::Literal(Value::Null)) {
        return;
    }
    let nullable = expr.nullable;
    let inner = std::mem::replace(
        expr,
        BoundExpr {
            kind: BoundExprKind::Literal(Value::Null),
            data_type: None,
            nullable: true,
        },
    );
    *expr = BoundExpr {
        kind: BoundExprKind::Scalar {
            function: ScalarFunction::Cast(unified),
            args: vec![inner],
        },
        data_type: Some(unified),
        nullable,
    };
}

/// MySQL-style result type for a UNION column pair: equal types pass
/// through; numeric families widen, with branch values coerced by the caller. Mixed
/// signed/UInt64 and integer/decimal pairs unify to a decimal wide enough
/// for both sides, exactly as `MySQL` does (`BIGINT` with `BIGINT UNSIGNED`
/// is `DECIMAL(20,0)`). Text absorbs numbers; binary text absorbs character
/// text while preserving its encoded bytes. Temporal/numeric pairs stay rejected.
// Outer None = incompatible pair; inner None = still untyped (NULL literals
// on both branches). A dedicated enum would just restate Option twice.
#[allow(clippy::option_option, clippy::too_many_lines)]
fn unify_union_types(left: Option<DataType>, right: Option<DataType>) -> Option<Option<DataType>> {
    fn unsigned_rank(data_type: DataType) -> Option<u8> {
        match data_type {
            DataType::UInt8 => Some(0),
            DataType::UInt16 | DataType::Year => Some(1),
            DataType::UInt32 => Some(2),
            DataType::UInt64 => Some(3),
            _ => None,
        }
    }
    fn signed_rank(data_type: DataType) -> Option<u8> {
        match data_type {
            DataType::Boolean | DataType::Int8 => Some(0),
            DataType::Int16 => Some(1),
            DataType::Int32 => Some(2),
            DataType::Int64 => Some(3),
            _ => None,
        }
    }
    fn is_float(data_type: DataType) -> bool {
        matches!(data_type, DataType::Float32 | DataType::Float64)
    }
    fn integer_digits(data_type: DataType) -> Option<u8> {
        match data_type {
            DataType::Boolean | DataType::Int8 | DataType::UInt8 => Some(3),
            DataType::Int16 | DataType::UInt16 => Some(5),
            DataType::Year => Some(4),
            DataType::Int32 | DataType::UInt32 => Some(10),
            DataType::Int64 => Some(19),
            DataType::UInt64 => Some(20),
            _ => None,
        }
    }
    fn is_numeric(data_type: DataType) -> bool {
        unsigned_rank(data_type).is_some()
            || signed_rank(data_type).is_some()
            || is_float(data_type)
            || matches!(data_type, DataType::Decimal { .. })
    }

    let (left, right) = match (left, right) {
        (None, other) | (other, None) => return Some(other),
        (Some(left), Some(right)) => (left, right),
    };
    if left == right {
        return Some(Some(left));
    }
    if matches!(
        (left, right),
        (DataType::Utf8, DataType::Binary) | (DataType::Binary, DataType::Utf8)
    ) {
        return Some(Some(DataType::Binary));
    }
    if (left == DataType::Utf8 && is_numeric(right))
        || (right == DataType::Utf8 && is_numeric(left))
    {
        return Some(Some(DataType::Utf8));
    }
    // A YEAR takes the type of the integer beside it, a TINYINT included.
    if let (DataType::Year, other) | (other, DataType::Year) = (left, right)
        && integral(other)
    {
        return Some(Some(if other == DataType::Boolean {
            DataType::Int8
        } else {
            other
        }));
    }
    if let (Some(l), Some(r)) = (unsigned_rank(left), unsigned_rank(right)) {
        return Some(Some(if l >= r { left } else { right }));
    }
    if let (Some(l), Some(r)) = (signed_rank(left), signed_rank(right)) {
        // A truth value ranks with TINYINT and is narrower: it holds 0 and 1.
        let left_holds = l > r || (l == r && left != DataType::Boolean);
        return Some(Some(if left_holds { left } else { right }));
    }
    // Mixed sign: safe as Int64 while the unsigned side fits an i64.
    let mixed_sign = (signed_rank(left).is_some() && unsigned_rank(right).is_some_and(|r| r < 3))
        || (unsigned_rank(left).is_some_and(|l| l < 3) && signed_rank(right).is_some());
    if mixed_sign {
        return Some(Some(DataType::Int64));
    }
    // Signed with UInt64: neither integer type holds both ranges, so MySQL
    // widens to DECIMAL(20,0); the caller casts both branch values.
    if (signed_rank(left).is_some() && right == DataType::UInt64)
        || (left == DataType::UInt64 && signed_rank(right).is_some())
    {
        return Some(Some(DataType::Decimal {
            precision: 20,
            scale: 0,
        }));
    }
    // Integer with decimal: keep the decimal scale and widen the integer
    // part to whichever side needs more digits, as MySQL does.
    let int_decimal = match (left, right) {
        (other, decimal @ DataType::Decimal { .. })
        | (decimal @ DataType::Decimal { .. }, other) => {
            integer_digits(other).map(|digits| (decimal, digits))
        }
        _ => None,
    };
    if let Some((DataType::Decimal { precision, scale }, digits)) = int_decimal {
        return Some(Some(DataType::Decimal {
            precision: (precision - scale)
                .max(digits)
                .saturating_add(scale)
                .min(MAX_DECIMAL_PRECISION),
            scale,
        }));
    }
    if let (
        DataType::Decimal {
            precision: lp,
            scale: ls,
        },
        DataType::Decimal {
            precision: rp,
            scale: rs,
        },
    ) = (left, right)
    {
        // MySQL sizes the result to hold both sides' integer AND fraction
        // digits: max integer part plus max scale.
        let scale = ls.max(rs);
        return Some(Some(DataType::Decimal {
            precision: (lp - ls)
                .max(rp - rs)
                .saturating_add(scale)
                .min(MAX_DECIMAL_PRECISION),
            scale,
        }));
    }
    if is_numeric(left) && is_numeric(right) && (is_float(left) || is_float(right)) {
        return Some(Some(if float_stays_single(&[left, right]) {
            DataType::Float32
        } else {
            DataType::Float64
        }));
    }
    // Calendar values keep the finer of the two precisions, and a DATE
    // beside a DATETIME becomes one at midnight, as MySQL types the union.
    match (left, right) {
        (DataType::DateTime64 { fsp: left }, DataType::DateTime64 { fsp: right }) => {
            Some(Some(DataType::DateTime64 {
                fsp: left.max(right),
            }))
        }
        (DataType::Date32, datetime @ DataType::DateTime64 { .. })
        | (datetime @ DataType::DateTime64 { .. }, DataType::Date32) => Some(Some(datetime)),
        (DataType::Time64 { fsp: left }, DataType::Time64 { fsp: right }) => {
            Some(Some(DataType::Time64 {
                fsp: left.max(right),
            }))
        }
        _ => None,
    }
}

fn bind_join_operator(
    operator: &JoinOperator,
) -> Result<(BoundJoinKind, &JoinConstraint), BindError> {
    match operator {
        // CROSS JOIN with a condition is an inner join in MySQL. A cross
        // join reads no condition, so keeping the kind would drop it.
        JoinOperator::CrossJoin(constraint @ JoinConstraint::None) => {
            Ok((BoundJoinKind::Cross, constraint))
        }
        JoinOperator::Join(constraint)
        | JoinOperator::Inner(constraint)
        | JoinOperator::StraightJoin(constraint)
        | JoinOperator::CrossJoin(constraint) => Ok((BoundJoinKind::Inner, constraint)),
        JoinOperator::Left(constraint) | JoinOperator::LeftOuter(constraint) => {
            Ok((BoundJoinKind::Left, constraint))
        }
        JoinOperator::Semi(constraint) | JoinOperator::LeftSemi(constraint) => {
            Ok((BoundJoinKind::Semi, constraint))
        }
        JoinOperator::Anti(constraint) | JoinOperator::LeftAnti(constraint) => {
            Ok((BoundJoinKind::Anti, constraint))
        }
        JoinOperator::Right(_)
        | JoinOperator::RightOuter(_)
        | JoinOperator::FullOuter(_)
        | JoinOperator::RightSemi(_)
        | JoinOperator::RightAnti(_)
        | JoinOperator::CrossApply
        | JoinOperator::OuterApply
        | JoinOperator::AsOf { .. }
        | JoinOperator::ArrayJoin
        | JoinOperator::LeftArrayJoin
        | JoinOperator::InnerArrayJoin => {
            Err(BindError::UnsupportedJoinOperator(format!("{operator:?}")))
        }
    }
}

/// Removes parentheses around a root left-deep join group that is exactly
/// representable by [`BoundFrom`]. INNER/CROSS/LEFT chains flatten generally:
/// the logical planner lowers the resulting vector in order, preserving the
/// parenthesized group's left-associative row-preservation boundary. A nested
/// group used as a later join's right input still rejects because that needs a
/// bushy join tree rather than [`BoundFrom`]'s linear representation.
fn flatten_parenthesized_root_joins(
    table: &TableWithJoins,
) -> Result<Option<TableWithJoins>, BindError> {
    let TableFactor::NestedJoin {
        table_with_joins: nested,
        alias,
    } = &table.relation
    else {
        return Ok(None);
    };
    if alias.is_some() {
        return Err(BindError::UnsupportedTableFactor(
            table.relation.to_string(),
        ));
    }
    let recursively_flattened = flatten_parenthesized_root_joins(nested)?;
    let mut flattened = recursively_flattened.unwrap_or_else(|| (**nested).clone());
    for join in &flattened.joins {
        if matches!(join.relation, TableFactor::NestedJoin { .. }) {
            return Err(BindError::UnsupportedTableFactor(join.relation.to_string()));
        }
        let (kind, _) = bind_join_operator(&join.join_operator)?;
        if !matches!(
            kind,
            BoundJoinKind::Inner | BoundJoinKind::Cross | BoundJoinKind::Left
        ) {
            return Err(BindError::UnsupportedTableFactor(
                table.relation.to_string(),
            ));
        }
    }
    flattened.joins.extend(table.joins.iter().cloned());
    Ok(Some(flattened))
}

/// ON joins preserve written wildcard order even when execution swaps inputs.
/// USING and NATURAL joins instead keep their coalesced-column ordering.
fn on_join_relation_order(item: &TableWithJoins) -> Option<Vec<String>> {
    fn factor_names(factor: &TableFactor, names: &mut Vec<String>) -> Option<()> {
        match factor {
            TableFactor::Table { name, alias, .. } => {
                names.push(alias.as_ref().map_or_else(
                    || {
                        object_name_parts(name)
                            .ok()?
                            .last()
                            .map(|name| (*name).to_owned())
                    },
                    |alias| Some(alias.name.value.clone()),
                )?);
            }
            TableFactor::Derived {
                alias: Some(alias), ..
            } => names.push(alias.name.value.clone()),
            TableFactor::NestedJoin {
                table_with_joins,
                alias: None,
            } => names.extend(on_join_relation_order(table_with_joins)?),
            _ => return None,
        }
        Some(())
    }
    let mut names = Vec::new();
    factor_names(&item.relation, &mut names)?;
    for join in &item.joins {
        let constraint = match &join.join_operator {
            JoinOperator::Right(constraint) | JoinOperator::RightOuter(constraint) => constraint,
            other => bind_join_operator(other).ok()?.1,
        };
        if !matches!(constraint, JoinConstraint::On(_) | JoinConstraint::None) {
            return None;
        }
        factor_names(&join.relation, &mut names)?;
    }
    Some(names)
}

/// Rewrites every RIGHT JOIN in a chain as `right LEFT JOIN (prefix)`,
/// leftmost first, so later joins keep applying to the preserved side the
/// way `MySQL`'s left-to-right grammar reads.
fn rewrite_right_joins(item: &TableWithJoins) -> Option<TableWithJoins> {
    let position = item.joins.iter().position(|join| {
        matches!(
            join.join_operator,
            JoinOperator::Right(_) | JoinOperator::RightOuter(_)
        )
    })?;
    let (JoinOperator::Right(constraint) | JoinOperator::RightOuter(constraint)) =
        &item.joins[position].join_operator
    else {
        unreachable!("position matched a RIGHT operator");
    };
    let prefix = TableWithJoins {
        relation: item.relation.clone(),
        joins: item.joins[..position].to_vec(),
    };
    let prefix_factor = if prefix.joins.is_empty() {
        prefix.relation
    } else {
        TableFactor::NestedJoin {
            table_with_joins: Box::new(prefix),
            alias: None,
        }
    };
    let rewritten = TableWithJoins {
        relation: item.joins[position].relation.clone(),
        joins: std::iter::once(sqlparser::ast::Join {
            relation: prefix_factor,
            global: false,
            join_operator: JoinOperator::LeftOuter(constraint.clone()),
        })
        .chain(item.joins[position + 1..].iter().cloned())
        .collect(),
    };
    Some(rewrite_right_joins(&rewritten).unwrap_or(rewritten))
}

fn validate_select_shape(select: &Select) -> Result<(), BindError> {
    if !crate::hints::select_hints_are_supported(select)
        // Result-size hints are advisory; reservation limits still determine
        // when an aggregate or sort spills. HIGH_PRIORITY, STRAIGHT_JOIN and
        // SQL_BUFFER_RESULT ask for a lock priority, a join order and a
        // result copy, none of which changes an answer, so they are read
        // and not acted on. Other modifiers need their own semantics.
        || select.select_modifiers.as_ref().is_some_and(|modifiers| {
            modifiers.sql_no_cache || modifiers.sql_calc_found_rows
        })
        || select.top.is_some()
        || select.exclude.is_some()
        || select.into.is_some()
        || !select.lateral_views.is_empty()
        || select.prewhere.is_some()
        || !select.connect_by.is_empty()
        || !select.cluster_by.is_empty()
        || !select.distribute_by.is_empty()
        || !select.sort_by.is_empty()
        // A WINDOW clause is resolved by substitution before binding, so it
        // is no longer an unsupported shape.
        || select.qualify.is_some()
        || select.value_table_mode.is_some()
    {
        return Err(BindError::UnsupportedQueryClause(select.to_string()));
    }
    Ok(())
}

// The projection is the one place every binding context meets, and the
// statement text is one more thing it needs.
#[allow(clippy::too_many_arguments)]
fn bind_projection(
    source: Option<&str>,
    items: &[SelectItem],
    tables: &[BoundTable],
    expression_tables: &[BoundTable],
    wildcard_order: &[BoundColumn],
    mut aggregates: Option<&mut Vec<BoundAggregate>>,
    mut windows: Option<&mut Vec<BoundWindow>>,
    resolve_subquery: &ProjectionSubqueryResolver<'_>,
    next_id: &Cell<u64>,
) -> Result<Vec<BoundProjection>, BindError> {
    let mut projection: Vec<BoundProjection> = Vec::new();
    for (position, item) in items.iter().enumerate() {
        let mut has_subquery = false;
        let flow: std::ops::ControlFlow<()> = sqlparser::ast::visit_expressions(item, |expr| {
            has_subquery |= matches!(
                expr,
                Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. }
            );
            std::ops::ControlFlow::Continue(())
        });
        debug_assert!(flow.is_continue());
        let outputs = if has_subquery {
            aggregates
                .as_deref_mut()
                .map_or_else(Vec::new, |aggregates| {
                    register_aggregate_outputs(aggregates, next_id)
                })
        } else {
            Vec::new()
        };
        let columns = outputs
            .iter()
            .filter_map(|aggregate| aggregate.output_column.as_deref().cloned())
            .collect::<Vec<_>>();
        let resolve = |query: &Query| {
            let query =
                projection_subquery_aliases(query, &items[..position], expression_tables, &outputs);
            resolve_subquery(&query, &columns)
        };
        let subqueries = Some(&resolve as &SubqueryResolver<'_>);
        match item {
            SelectItem::UnnamedExpr(expr) => {
                let bound = bind_expr_inner(
                    expr,
                    expression_tables,
                    &mut aggregates,
                    &mut windows,
                    subqueries,
                )?;
                projection.push(BoundProjection {
                    name: projection_name(expr, source, SourceClause::Projection),
                    expr: function::bit_choice_as_printed(bound),
                });
            }
            SelectItem::ExprWithAlias { expr, alias } => {
                let bound = bind_expr_inner(
                    expr,
                    expression_tables,
                    &mut aggregates,
                    &mut windows,
                    subqueries,
                )?;
                projection.push(BoundProjection {
                    name: alias.value.clone(),
                    expr: function::bit_choice_as_printed(bound),
                });
            }
            SelectItem::Wildcard(options) => {
                reject_wildcard_options(options)?;
                if tables.is_empty() {
                    return Err(BindError::WildcardWithoutTable);
                }
                // The FROM clause dictates the expansion order (USING and
                // NATURAL joins reorder it); tables joined later for
                // decorrelated subqueries never appear in it.
                projection.extend(
                    wildcard_order
                        .iter()
                        .cloned()
                        .map(|column| BoundProjection {
                            name: column.name.clone(),
                            expr: BoundExpr::column(column),
                        }),
                );
            }
            SelectItem::QualifiedWildcard(kind, options) => {
                reject_wildcard_options(options)?;
                let SelectItemQualifiedWildcardKind::ObjectName(name) = kind else {
                    return Err(BindError::UnsupportedProjection(item.to_string()));
                };
                let table = resolve_wildcard_table(name, tables)?;
                extend_wildcard(&mut projection, table);
            }
            SelectItem::ExprWithAliases { .. } => {
                return Err(BindError::UnsupportedProjection(item.to_string()));
            }
        }
    }
    Ok(projection)
}

fn register_aggregate_outputs(
    aggregates: &mut [BoundAggregate],
    next_id: &Cell<u64>,
) -> Vec<BoundAggregate> {
    let mut outputs = Vec::new();
    for aggregate in aggregates {
        if aggregate.function == AggregateFunction::AnyValue {
            continue;
        }
        if aggregate.output_column.is_none() {
            let id = next_id.get();
            next_id.set(id.saturating_sub(1));
            aggregate.output_column = Some(Box::new(outer_aggregate::output_column(aggregate, id)));
        }
        outputs.push(aggregate.clone());
    }
    outputs
}

/// A table-free child HAVING can refer to earlier items in the parent's
/// select list. Aggregate aliases read stable parent outputs; other expressions
/// resolve their columns in the parent scope before the child is bound.
fn projection_subquery_aliases(
    query: &Query,
    projection: &[SelectItem],
    tables: &[BoundTable],
    aggregate_outputs: &[BoundAggregate],
) -> Query {
    let mut query = query.clone();
    let SetExpr::Select(select) = query.body.as_mut() else {
        return query;
    };
    if !select.from.is_empty() {
        return query;
    }
    let Some(having) = &mut select.having else {
        return query;
    };
    let aliases = projection.iter().filter_map(|item| {
        let SelectItem::ExprWithAlias { expr, alias } = item else { return None; };
        if select.projection.iter().any(|item| matches!(item, SelectItem::ExprWithAlias { alias: local, .. } if local.value.eq_ignore_ascii_case(&alias.value))) {
            return None;
        }
        let mut expr = expr.clone();
        let flow: std::ops::ControlFlow<()> = sqlparser::ast::visit_expressions_mut(&mut expr, |node| {
            if matches!(node, Expr::Function(_)) {
                let mut candidates = Vec::new();
                if let Ok(BoundExpr { kind: BoundExprKind::Aggregate(index), .. }) = bind_expr_inner(node, tables, &mut Some(&mut candidates), &mut None, None)
                    && let Some(candidate) = candidates.get(index)
                    && let Some(column) = aggregate_outputs.iter().find_map(|aggregate| {
                        let mut comparison = aggregate.clone();
                        comparison.output_column = None;
                        (&comparison == candidate).then_some(aggregate.output_column.as_deref()).flatten()
                    }) {
                    *node = Expr::CompoundIdentifier(vec![Ident::with_quote('`', &column.relation_name), Ident::with_quote('`', &column.name)]);
                    return std::ops::ControlFlow::Continue(());
                }
            }

            if let Expr::Identifier(identifier) = node
                && let Ok(BoundExpr { kind: BoundExprKind::Column(column), .. }) = bind_column(std::slice::from_ref(identifier), tables) {
                *node = Expr::CompoundIdentifier(vec![Ident::with_quote('`', column.relation_name), Ident::with_quote('`', column.name)]);
            }
            std::ops::ControlFlow::Continue(())
        });
        debug_assert!(flow.is_continue());
        Some(SelectItem::ExprWithAlias { expr, alias: alias.clone() })
    }).collect::<Vec<_>>();
    *having = substitute_projection_aliases(having, &aliases, &[], &[], tables, true);
    query
}

/// The name of the marker an alias expansion is wrapped in: a name no
/// query can write, carried by a node the `MySQL` grammar never produces.
pub(super) const ALIAS_MARK: &str = "\u{1}alias";

/// The marker an element of a row compared as a whole (`<`, `<>`, ...) is
/// wrapped in when the row is rewritten into element comparisons: `MySQL`
/// stores no JSON constant into a column's type there, so
/// [`json_column_comparison`] does not apply to those pairs.
pub(super) const ROW_MARK: &str = "\u{1}row";

/// `expr` without the marker: the operand as it was written, for every
/// helper that reads the written form (a hex literal, a truth value).
fn unmarked(expr: &Expr) -> &Expr {
    match expr {
        Expr::Named { expr, name } if name.value == ROW_MARK => unmarked(expr),
        other => other,
    }
}

/// Whether `expr` (in any parentheses) is such an element.
pub(super) fn row_pair(expr: &Expr) -> bool {
    match expr {
        Expr::Named { name, .. } => name.value == ROW_MARK,
        Expr::Nested(inner) => row_pair(inner),
        _ => false,
    }
}

/// A select-list expression expanded in place of an alias (in HAVING or
/// ORDER BY). An alias names the value of its expression, not the
/// expression: to `MySQL` a truth value reached through one is an integer,
/// so beside JSON it must not read as the truth value it is written as.
/// A written truth value is therefore expanded inside a marker node, which
/// [`bind_expr_inner`] binds straight through: the bound expression is the
/// same as without it, and only [`expanded_alias`] looks at the marker.
fn alias_expansion(expr: &Expr) -> Expr {
    crate::planning::check();
    if written_truth_value(expr) || table_less_truth_subquery(expr) {
        Expr::Named {
            expr: Box::new(expr.clone()),
            name: Ident::new(ALIAS_MARK),
        }
    } else {
        expr.clone()
    }
}

/// Whether `expr`, or the expression inside its parentheses, is an alias
/// expansion (see [`alias_expansion`]).
fn expanded_alias(expr: &Expr) -> bool {
    match expr {
        Expr::Named { name, .. } => name.value == ALIAS_MARK,
        Expr::Nested(inner) => expanded_alias(inner),
        _ => false,
    }
}

/// Resolves HAVING names against grouping columns, then SELECT aliases.
///
/// A grouping column is resolved only at the expression's own level. A
/// subquery inside it binds its names in its own scope, where an outer
/// grouping column is reached by correlation; qualifying the name there
/// pointed it at a relation that scope does not hold, and
/// `HAVING (SELECT c)` over an outer `GROUP BY c` failed with an unknown
/// column.
///
/// The argument of an aggregate is read from the rows and not from the
/// output, so a name there is a source column where one has it:
/// `SELECT MAX(x) AS x .. HAVING MAX(x) > 1 ORDER BY MAX(x)`.
///
/// An expression that is one of `keys` stays as written, and so does what is
/// inside a subquery unless `subqueries` is set.
fn substitute_projection_aliases(
    expr: &Expr,
    projection: &[SelectItem],
    group_by: &[BoundExpr],
    keys: &[&BoundExpr],
    tables: &[BoundTable],
    subqueries: bool,
) -> Expr {
    struct Substitute<'a> {
        projection: &'a [SelectItem],
        group_by: &'a [BoundExpr],
        keys: &'a [&'a BoundExpr],
        /// For each node being visited, whether it is a key or inside one.
        kept: Vec<bool>,
        tables: &'a [BoundTable],
        subqueries: bool,
        /// The arguments that are keywords, of the calls being visited.
        keywords: Vec<Expr>,
        depth: usize,
        aggregates: usize,
    }
    impl sqlparser::ast::VisitorMut for Substitute<'_> {
        type Break = ();
        fn pre_visit_query(&mut self, _query: &mut Query) -> std::ops::ControlFlow<()> {
            self.depth += 1;
            std::ops::ControlFlow::Continue(())
        }
        fn post_visit_query(&mut self, _query: &mut Query) -> std::ops::ControlFlow<()> {
            self.depth -= 1;
            std::ops::ControlFlow::Continue(())
        }
        fn pre_visit_expr(&mut self, node: &mut Expr) -> std::ops::ControlFlow<()> {
            self.aggregates += usize::from(rollup::is_aggregate(node));
            let kept = self.kept.last() == Some(&true)
                || !self.keys.is_empty()
                    && self.depth == 0
                    && !matches!(node, Expr::Identifier(_) | Expr::Value(_))
                    && bind_expr(node, self.tables, None)
                        .is_ok_and(|expr| self.keys.contains(&&expr));
            self.kept.push(kept);
            if let Some(keyword) = settled_names::keyword(node) {
                let nothing = Expr::value(sqlparser::ast::Value::Null);
                self.keywords.push(std::mem::replace(keyword, nothing));
            }
            std::ops::ControlFlow::Continue(())
        }
        // After the node's children, as `visit_expressions_mut` rewrites: a
        // replacement is never visited again, so an alias whose expression
        // names itself (`ADDTIME(duration, ...) AS duration`) cannot expand
        // without end.
        fn post_visit_expr(&mut self, node: &mut Expr) -> std::ops::ControlFlow<()> {
            self.aggregates -= usize::from(rollup::is_aggregate(node));
            if let Some(place) = settled_names::keyword(node)
                && let Some(keyword) = self.keywords.pop()
            {
                *place = keyword;
            }
            if self.kept.pop() == Some(true) || self.depth > 0 && !self.subqueries {
                return std::ops::ControlFlow::Continue(());
            }
            let (projection, group_by) = (
                self.projection,
                if self.depth == 0 { self.group_by } else { &[] },
            );
            if let Expr::Identifier(identifier) = node
                && let Some(column) = group_by.iter().find_map(|group| match &group.kind {
                    BoundExprKind::Column(column)
                        if column.name.eq_ignore_ascii_case(&identifier.value) =>
                    {
                        Some(column)
                    }
                    _ => None,
                })
            {
                *node = Expr::CompoundIdentifier(vec![
                    Ident::with_quote('`', &column.relation_name),
                    Ident::with_quote('`', &column.name),
                ]);
                return std::ops::ControlFlow::Continue(());
            }
            if let Expr::Identifier(identifier) = node
                && (self.aggregates == 0
                    || bind_column(std::slice::from_ref(identifier), self.tables).is_err())
                && let Some(aliased) = projection.iter().find_map(|item| match item {
                    SelectItem::ExprWithAlias { expr, alias }
                        if alias.value.eq_ignore_ascii_case(&identifier.value) =>
                    {
                        Some(expr)
                    }
                    _ => None,
                })
            {
                *node = alias_expansion(aliased);
            }
            std::ops::ControlFlow::Continue(())
        }
    }
    let mut rewritten = expr.clone();
    let flow = sqlparser::ast::VisitMut::visit(
        &mut rewritten,
        &mut Substitute {
            projection,
            group_by,
            keys,
            kept: Vec::new(),
            tables,
            subqueries,
            keywords: Vec::new(),
            depth: 0,
            aggregates: 0,
        },
    );
    debug_assert!(flow.is_continue());
    rewritten
}

fn bind_group_by(
    group_by: &GroupByExpr,
    projection: &[SelectItem],
    tables: &[BoundTable],
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<Vec<BoundExpr>, BindError> {
    let GroupByExpr::Expressions(expressions, modifiers) = group_by else {
        return Err(BindError::UnsupportedQueryClause(group_by.to_string()));
    };
    if !modifiers.is_empty() {
        return Err(BindError::UnsupportedQueryClause(group_by.to_string()));
    }
    let groups = expressions
        .iter()
        .map(|expr| {
            // `GROUP BY 2` is the second SELECT item, not the number two.
            // MySQL reads a bare unsigned integer here positionally, the same
            // way ORDER BY does, and a query that groups by a CASE expression
            // has no other way to name it.
            if let Expr::Value(value) = expr
                && let SqlValue::Number(digits, _) = &value.value
                && !digits.contains(['.', 'e', 'E'])
            {
                let ordinal = digits
                    .parse::<usize>()
                    .ok()
                    .and_then(|ordinal| ordinal.checked_sub(1))
                    .filter(|index| *index < projection.len())
                    .ok_or_else(|| BindError::UnsupportedQueryClause(expr.to_string()))?;
                return match &projection[ordinal] {
                    SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
                        bind_expr(expr, tables, subqueries)
                    }
                    // A wildcard has no single expression to group by, and
                    // MySQL rejects the position too.
                    item => Err(BindError::UnsupportedQueryClause(item.to_string())),
                };
            }
            let Expr::Identifier(identifier) = expr else {
                return bind_expr(expr, tables, subqueries);
            };
            // GROUP BY resolves a source column before a SELECT alias. A name
            // the sources hold more than once is not a column at all there, and
            // MySQL takes the one alias of that name instead of refusing.
            //
            // The sources are this query's own. A column of an outer query is
            // further away than this query's alias: in
            // `o.k IN (SELECT i.id AS k FROM i GROUP BY k)` the subquery
            // groups by its own `i.id`. Taking the outer `o.k` grouped every
            // row of the subquery into one group per outer row, and the
            // membership was tested against one arbitrary row of it.
            let mut outer = None;
            let ambiguous = match bind_expr(expr, tables, subqueries) {
                Ok(column)
                    if matches!(&column.kind, BoundExprKind::Column(column) if column.outer) =>
                {
                    outer = Some(column);
                    None
                }
                Ok(column) => return Ok(column),
                Err(BindError::UnknownColumn(_)) => None,
                Err(error @ BindError::AmbiguousColumn(_)) => Some(error),
                Err(error) => return Err(error),
            };
            let aliases = projection
                .iter()
                .filter_map(|item| match item {
                    SelectItem::ExprWithAlias { expr, alias }
                        if alias.value.eq_ignore_ascii_case(&identifier.value) =>
                    {
                        Some(expr)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            match aliases.as_slice() {
                [alias_expression] => bind_expr(alias_expression, tables, subqueries),
                [] => match (outer, ambiguous) {
                    (Some(column), _) => Ok(column),
                    (None, Some(error)) => Err(error),
                    (None, None) => bind_expr(expr, tables, subqueries),
                },
                _ => Err(BindError::InvalidGrouping(format!(
                    "GROUP BY alias {} is ambiguous",
                    identifier.value
                ))),
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    for expression in &groups {
        ensure_supported_text_collation(&[expression])?;
    }
    Ok(groups)
}

fn reject_wildcard_options(options: &WildcardAdditionalOptions) -> Result<(), BindError> {
    if options.to_string().is_empty() {
        Ok(())
    } else {
        Err(BindError::UnsupportedProjection(options.to_string()))
    }
}

fn extend_wildcard(projection: &mut Vec<BoundProjection>, table: &BoundTable) {
    projection.extend(table.columns.iter().cloned().map(|column| BoundProjection {
        name: column.name.clone(),
        expr: BoundExpr::column(column),
    }));
}

fn resolve_wildcard_table<'a>(
    name: &ObjectName,
    tables: &'a [BoundTable],
) -> Result<&'a BoundTable, BindError> {
    let parts = object_name_parts(name)?;
    let matches = tables
        .iter()
        .filter(|table| match parts.as_slice() {
            [relation] => table.relation_name.eq_ignore_ascii_case(relation),
            [database, table_name] => {
                table.database_name.eq_ignore_ascii_case(database)
                    && pintail_types::same_in_any_case(&table.table_name, table_name)
            }
            _ => false,
        })
        .collect::<Vec<_>>();

    match matches.as_slice() {
        [table] => Ok(*table),
        [] => Err(BindError::UnknownRelation(name.to_string())),
        _ => Err(BindError::AmbiguousRelation(name.to_string())),
    }
}

fn bind_expr(
    expr: &Expr,
    tables: &[BoundTable],
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<BoundExpr, BindError> {
    let mut aggregates = None;
    let mut windows = None;
    bind_expr_inner(expr, tables, &mut aggregates, &mut windows, subqueries)
}

fn bind_aggregate_expr(
    expr: &Expr,
    tables: &[BoundTable],
    aggregates: &mut Vec<BoundAggregate>,
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<BoundExpr, BindError> {
    let mut aggregate_context = Some(aggregates);
    bind_expr_inner(expr, tables, &mut aggregate_context, &mut None, subqueries)
}

/// Goes one level down a tree being bound, where it is not too deep.
/// Refuses a plan of more `levels` than the stack holds.
fn within_levels(levels: usize) -> Result<(), BindError> {
    if levels > crate::depth::MAX_PLAN_DEPTH {
        return Err(BindError::TooDeep(crate::depth::MAX_PLAN_DEPTH));
    }
    Ok(())
}

fn descend() -> Result<crate::depth::Descent, BindError> {
    crate::depth::Descent::enter(1).ok_or(BindError::TooDeep(crate::depth::MAX_TREE_DEPTH))
}

#[allow(clippy::too_many_lines)]
fn bind_expr_inner(
    expr: &Expr,
    tables: &[BoundTable],
    aggregates: &mut Option<&mut Vec<BoundAggregate>>,
    windows: &mut Option<&mut Vec<BoundWindow>>,
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<BoundExpr, BindError> {
    crate::planning::check();
    let _descent = descend()?;
    if let Some(value) = crate::system_variables::literal(expr) {
        return bind_literal(&value);
    }
    match expr {
        Expr::Named { expr, name } if name.value == ALIAS_MARK || name.value == ROW_MARK => {
            bind_expr_inner(expr, tables, aggregates, windows, subqueries)
        }
        Expr::Identifier(identifier)
            if identifier.quote_style.is_none()
                && let Some(value) = crate::user_variables::user_variable(&identifier.value) =>
        {
            let value = bind_literal(&value)?;
            let name = bind_literal_raw(&SqlValue::SingleQuotedString(
                identifier.value[1..].to_ascii_lowercase(),
            ))?;
            function::bind_scalar(ScalarFunction::UserVariableRead, vec![name, value])
        }
        Expr::Identifier(identifier) => bind_column(std::slice::from_ref(identifier), tables),
        Expr::CompoundIdentifier(identifiers) => bind_column(identifiers, tables),
        Expr::Value(value) => bind_literal(&value.value),
        Expr::Nested(expr) => bind_expr_inner(expr, tables, aggregates, windows, subqueries),
        Expr::MemberOf(member) => {
            let mut value =
                bind_expr_inner(&member.value, tables, aggregates, windows, subqueries)?;
            // A string value is the JSON string "x", not a document; the
            // JSON_QUOTE wrap encodes that, as in the modification family.
            // An exact decimal is a JSON number, which its text already
            // spells; quoted it would be a string and match nothing.
            if !matches!(value.data_type, Some(DataType::Decimal { .. })) {
                function::wrap_json_scalar(&mut value);
            }
            let array = bind_expr_inner(&member.array, tables, aggregates, windows, subqueries)?;
            function::bind_scalar(ScalarFunction::JsonMemberOf, vec![value, array])
        }
        Expr::Collate {
            expr: inner,
            collation,
        } => {
            let parts = object_name_parts(collation)?;
            let [name] = parts.as_slice() else {
                return Err(BindError::UnsupportedExpression(expr.to_string()));
            };
            let Some(named) = crate::bound::NamedCollation::from_name(name) else {
                return Err(BindError::UnsupportedExpression(format!(
                    "COLLATE {name} is unsupported; supported: {}",
                    crate::bound::SUPPORTED_TEXT_COLLATIONS.join(", ")
                )));
            };
            let bound = bind_expr_inner(inner, tables, aggregates, windows, subqueries)?;
            if bound.data_type != Some(DataType::Utf8) {
                return Err(BindError::UnsupportedExpression(expr.to_string()));
            }
            // COLLATE is MySQL's explicit-coercibility rung: the named
            // collation overrides whatever flows in, carried by an identity
            // scalar the collation walks stop at.
            bind_scalar(ScalarFunction::Collate { collation: named }, vec![bound])
        }
        // sqlparser gives CEIL/FLOOR dedicated nodes (for the `TO field`
        // form); only the plain numeric spelling is supported.
        Expr::Extract {
            field, expr: inner, ..
        } => {
            let part = match field {
                DateTimeField::Year => DatePart::Year,
                DateTimeField::Month => DatePart::Month,
                DateTimeField::Day => DatePart::Day,
                DateTimeField::Hour => DatePart::Hour,
                DateTimeField::Minute => DatePart::Minute,
                DateTimeField::Second => DatePart::Second,
                DateTimeField::Quarter => DatePart::Quarter,
                DateTimeField::Week(None) => DatePart::ExtractWeek(0),
                // Composite units are concatenated decimal in MySQL:
                // YEAR_MONTH is year*100+month, DAY_SECOND is DDHHMMSS.
                // They desugar to arithmetic over the single units, so NULL
                // and zero-date behavior ride the parts' own rules.
                DateTimeField::Custom(ident) => {
                    // Lowercase deliberately: the function-surface script
                    // counts uppercase quoted names in binder match arms as
                    // callable functions, and these are units, not names.
                    let parts: &[DatePart] = match ident.value.to_ascii_lowercase().as_str() {
                        "year_month" => &[DatePart::Year, DatePart::Month],
                        "day_hour" => &[DatePart::Day, DatePart::Hour],
                        "day_minute" => &[DatePart::Day, DatePart::Hour, DatePart::Minute],
                        // The _microsecond units share their seconds-and-up
                        // parts; the fraction is appended below.
                        "day_second" | "day_microsecond" => &[
                            DatePart::Day,
                            DatePart::Hour,
                            DatePart::Minute,
                            DatePart::Second,
                        ],
                        "hour_minute" => &[DatePart::Hour, DatePart::Minute],
                        "hour_second" | "hour_microsecond" => {
                            &[DatePart::Hour, DatePart::Minute, DatePart::Second]
                        }
                        "minute_second" | "minute_microsecond" => {
                            &[DatePart::Minute, DatePart::Second]
                        }
                        "second_microsecond" => &[DatePart::Second],
                        _ => return Err(BindError::UnsupportedExpression(expr.to_string())),
                    };
                    let micros = ident.value.to_ascii_lowercase().ends_with("_microsecond");
                    let operand = bind_expr_inner(inner, tables, aggregates, windows, subqueries)?;
                    let folded = if parts[0] == DatePart::Year {
                        let mut folded: Option<BoundExpr> = None;
                        for part in parts {
                            let extracted = bind_scalar(
                                ScalarFunction::DatePart(*part),
                                vec![operand.clone()],
                            )?;
                            folded = Some(match folded {
                                None => extracted,
                                Some(accumulated) => {
                                    let nullable = accumulated.nullable || extracted.nullable;
                                    let scaled = BoundExpr {
                                        kind: BoundExprKind::Binary {
                                            op: BinaryOp::Multiply,
                                            left: Box::new(accumulated),
                                            right: Box::new(BoundExpr {
                                                kind: BoundExprKind::Literal(Value::Int64(100)),
                                                data_type: Some(DataType::Int64),
                                                nullable: false,
                                            }),
                                        },
                                        data_type: Some(DataType::Int64),
                                        nullable,
                                    };
                                    BoundExpr {
                                        kind: BoundExprKind::Binary {
                                            op: BinaryOp::Add,
                                            left: Box::new(scaled),
                                            right: Box::new(extracted),
                                        },
                                        data_type: Some(DataType::Int64),
                                        nullable,
                                    }
                                }
                            });
                        }
                        folded.expect("composite fields list at least two parts")
                    } else if micros {
                        bind_scalar(
                            ScalarFunction::ExtractMicros {
                                leading: Some(parts[0]),
                                signed: true,
                            },
                            vec![operand],
                        )?
                    } else {
                        bind_scalar(
                            ScalarFunction::ExtractTime {
                                leading: parts[0],
                                trailing: *parts.last().expect("nonempty fields"),
                            },
                            vec![operand],
                        )?
                    };
                    let width = u8::try_from(
                        parts.len() * 2
                            + 1
                            + usize::from(parts[0] == DatePart::Year) * 2
                            + if micros { 6 } else { 0 },
                    )
                    .unwrap_or(9);
                    return Ok(BoundExpr {
                        data_type: folded.data_type,
                        nullable: folded.nullable,
                        kind: BoundExprKind::Scalar {
                            function: ScalarFunction::PackedDateParts { width },
                            args: vec![folded],
                        },
                    });
                }
                DateTimeField::Microsecond => {
                    return bind_scalar(
                        ScalarFunction::ExtractMicros {
                            leading: None,
                            signed: true,
                        },
                        vec![bind_expr_inner(
                            inner, tables, aggregates, windows, subqueries,
                        )?],
                    );
                }
                _ => return Err(BindError::UnsupportedExpression(expr.to_string())),
            };
            // The number YEAR() gives, but signed: MySQL 8.4 types YEAR()
            // without a sign, and refuses a difference of two below zero
            // which it answers of two EXTRACT(YEAR FROM ...).
            if part == DatePart::Year {
                let operand = bind_expr_inner(inner, tables, aggregates, windows, subqueries)?;
                let year = bind_scalar(ScalarFunction::DatePart(part), vec![operand])?;
                return bind_scalar(ScalarFunction::PackedDateParts { width: 5 }, vec![year]);
            }
            bind_scalar(
                if matches!(part, DatePart::Hour | DatePart::Minute | DatePart::Second) {
                    ScalarFunction::ExtractTime {
                        leading: part,
                        trailing: part,
                    }
                } else {
                    ScalarFunction::DatePart(part)
                },
                vec![bind_expr_inner(
                    inner, tables, aggregates, windows, subqueries,
                )?],
            )
        }
        Expr::Ceil { expr: inner, field } | Expr::Floor { expr: inner, field } => {
            if !matches!(
                field,
                CeilFloorKind::DateTimeField(DateTimeField::NoDateTime)
            ) {
                return Err(BindError::UnsupportedExpression(expr.to_string()));
            }
            let function = if matches!(expr, Expr::Ceil { .. }) {
                ScalarFunction::Ceil { decimal: false }
            } else {
                ScalarFunction::Floor { decimal: false }
            };
            let operand = bind_expr_inner(inner, tables, aggregates, windows, subqueries)?;
            let operand = if unintroduced_bit_literal(inner) {
                bit_literal_double(operand)
            } else {
                operand
            };
            bind_scalar(function, vec![operand])
        }
        Expr::UnaryOp { op, expr } => {
            bind_unary(*op, expr, tables, aggregates, windows, subqueries)
        }
        Expr::BinaryOp {
            left,
            op: BinaryOperator::Assignment,
            right,
        } => {
            let Expr::Identifier(identifier) = left.as_ref() else {
                return Err(BindError::UnsupportedExpression(expr.to_string()));
            };
            let Some(name) = identifier
                .value
                .strip_prefix('@')
                .filter(|name| !name.starts_with('@') && !name.is_empty())
            else {
                return Err(BindError::UnsupportedExpression(expr.to_string()));
            };
            let value = bind_expr_inner(right, tables, aggregates, windows, subqueries)?;
            function::bind_scalar(
                ScalarFunction::UserVariableAssign,
                vec![
                    bind_literal_raw(&SqlValue::SingleQuotedString(name.to_ascii_lowercase()))?,
                    value,
                ],
            )
        }
        Expr::BinaryOp { left, op, right } => match row::comparison(left, op, right)? {
            Some(columns) => bind_expr_inner(&columns, tables, aggregates, windows, subqueries),
            None => bind_binary(left, op, right, tables, aggregates, windows, subqueries),
        },
        Expr::IsNull(expr) | Expr::IsUnknown(expr) => {
            bind_is_null(expr, false, tables, aggregates, windows, subqueries)
        }
        Expr::IsNotNull(expr) | Expr::IsNotUnknown(expr) => {
            bind_is_null(expr, true, tables, aggregates, windows, subqueries)
        }
        Expr::AnyOp {
            left,
            compare_op,
            right,
            ..
        } => bind_quantified(
            left, compare_op, right, false, tables, aggregates, windows, subqueries,
        ),
        Expr::AllOp {
            left,
            compare_op,
            right,
        } => bind_quantified(
            left, compare_op, right, true, tables, aggregates, windows, subqueries,
        ),
        Expr::IsTrue(expr) => {
            bind_truth_test(expr, false, false, tables, aggregates, windows, subqueries)
        }
        Expr::IsNotTrue(expr) => {
            bind_truth_test(expr, false, true, tables, aggregates, windows, subqueries)
        }
        Expr::IsFalse(expr) => {
            bind_truth_test(expr, true, false, tables, aggregates, windows, subqueries)
        }
        Expr::IsNotFalse(expr) => {
            bind_truth_test(expr, true, true, tables, aggregates, windows, subqueries)
        }
        // A window call may appear anywhere inside a projection expression
        // (share-of-total arithmetic, CASE arms); scopes without a window
        // list (WHERE, HAVING, aggregate arguments) still reject it.
        Expr::Function(function) if function.over.is_some() => {
            if windows.is_some() {
                if let Some(ratio) = function::distribution_window(function) {
                    return bind_expr_inner(&ratio, tables, aggregates, windows, subqueries);
                }
                bind_window_function(function, tables, aggregates, windows, subqueries)
            } else {
                Err(BindError::UnsupportedExpression(expr.to_string()))
            }
        }
        Expr::Function(function)
            if aggregates.is_some() && aggregate_function_name(function).is_some() =>
        {
            bind_aggregate(function, tables, aggregates, windows, subqueries)
        }
        // An aggregate in a scope with no aggregate list (WHERE, JOIN ON,
        // another aggregate's arguments) is MySQL's 1111 "Invalid use of
        // group function", not a parse error.
        Expr::Function(function)
            if aggregates.is_none() && aggregate_function_name(function).is_some() =>
        {
            Err(BindError::GroupFunctionMisplaced(expr.to_string()))
        }
        Expr::Function(function) => {
            bind_scalar_function(function, tables, aggregates, windows, subqueries)
        }
        Expr::InList {
            expr: operand,
            list,
            negated,
        } => match row::in_list(operand, list, *negated)? {
            Some(rows) => bind_expr_inner(&rows, tables, aggregates, windows, subqueries),
            None => bind_in_list(
                operand, list, *negated, tables, aggregates, windows, subqueries,
            ),
        },
        Expr::Between {
            expr,
            negated,
            low,
            high,
        } => {
            // Without parentheses, another BETWEEN belongs to the upper
            // bound. Nested expressions retain the grouping the user wrote.
            if let Expr::Between {
                expr: inner,
                negated: inner_negated,
                low: inner_low,
                high: inner_high,
            } = expr.as_ref()
            {
                let reassociated = Expr::Between {
                    expr: inner.clone(),
                    negated: *inner_negated,
                    low: inner_low.clone(),
                    high: Box::new(Expr::Between {
                        expr: inner_high.clone(),
                        negated: *negated,
                        low: low.clone(),
                        high: high.clone(),
                    }),
                };
                return bind_expr_inner(&reassociated, tables, aggregates, windows, subqueries);
            }
            bind_between(
                expr, low, high, *negated, tables, aggregates, windows, subqueries,
            )
        }
        Expr::Like {
            negated,
            any: false,
            expr,
            pattern,
            escape_char,
        } => bind_like(
            expr,
            pattern,
            *negated,
            escape_char.as_ref(),
            tables,
            aggregates,
            windows,
            subqueries,
        ),
        Expr::Case {
            operand,
            conditions,
            else_result,
            ..
        } => bind_case(
            operand.as_deref(),
            conditions,
            else_result.as_deref(),
            tables,
            aggregates,
            windows,
            subqueries,
        ),
        Expr::Cast {
            kind: CastKind::Cast,
            expr,
            data_type,
            array: false,
            format: None,
        } => bind_cast(expr, data_type, tables, aggregates, windows, subqueries)
            .map(refuse_cast_timestamp_zero),
        // DATE '...', TIME '...', TIMESTAMP '...': the literal cast to its type.
        Expr::TypedString(typed) => {
            if let (
                sqlparser::ast::DataType::Time(..),
                SqlValue::SingleQuotedString(text) | SqlValue::DoubleQuotedString(text),
            ) = (&typed.data_type, &typed.value.value)
                && !is_time_literal(text)
            {
                return Err(BindError::IncorrectValue {
                    kind: "TIME",
                    text: text.clone(),
                });
            }
            let inner = Expr::Value(typed.value.clone());
            // A TIME or TIMESTAMP literal keeps the fraction digits it is
            // written with: TIME '01:02:03.25' has two.
            let written = match (&typed.data_type, &typed.value.value) {
                (
                    sqlparser::ast::DataType::Timestamp(None, zone)
                    | sqlparser::ast::DataType::Time(None, zone),
                    SqlValue::SingleQuotedString(text),
                ) => function::typed_temporal_precision(
                    text,
                    matches!(typed.data_type, sqlparser::ast::DataType::Time(..)),
                )
                .map(|digits| match typed.data_type {
                    sqlparser::ast::DataType::Timestamp(..) => {
                        sqlparser::ast::DataType::Timestamp(Some(digits), *zone)
                    }
                    _ => sqlparser::ast::DataType::Time(Some(digits), *zone),
                }),
                _ => None,
            };
            bind_cast(
                &inner,
                written.as_ref().unwrap_or(&typed.data_type),
                tables,
                aggregates,
                windows,
                subqueries,
            )
        }
        Expr::Prefixed { prefix, value } => bind_introducer(
            &prefix.value,
            match value.as_ref() {
                Expr::Value(value) => bind_literal_raw(&value.value)?,
                _ => bind_expr_inner(value, tables, aggregates, windows, subqueries)?,
            },
        ),
        Expr::Convert { .. } => bind_convert(expr, tables, aggregates, windows, subqueries),
        Expr::Substring {
            expr,
            substring_from: Some(from),
            substring_for,
            ..
        } => {
            let mut args = vec![
                bind_expr_inner(expr, tables, aggregates, windows, subqueries)?,
                bind_expr_inner(from, tables, aggregates, windows, subqueries)?,
            ];
            if let Some(length) = substring_for {
                args.push(bind_expr_inner(
                    length, tables, aggregates, windows, subqueries,
                )?);
            }
            bind_scalar(ScalarFunction::Substring, args)
        }
        Expr::Position { expr: needle, r#in } => bind_scalar(
            ScalarFunction::Locate,
            vec![
                bind_expr_inner(needle, tables, aggregates, windows, subqueries)?,
                bind_expr_inner(r#in, tables, aggregates, windows, subqueries)?,
            ],
        ),
        Expr::Trim {
            trim_where,
            trim_what: Some(what),
            expr: subject,
            trim_characters: None,
        } => {
            let (leading, trailing) = match trim_where {
                None | Some(sqlparser::ast::TrimWhereField::Both) => (true, true),
                Some(sqlparser::ast::TrimWhereField::Leading) => (true, false),
                Some(sqlparser::ast::TrimWhereField::Trailing) => (false, true),
            };
            bind_scalar(
                ScalarFunction::TrimPattern { leading, trailing },
                vec![
                    bind_expr_inner(subject, tables, aggregates, windows, subqueries)?,
                    bind_expr_inner(what, tables, aggregates, windows, subqueries)?,
                ],
            )
        }
        Expr::Trim {
            trim_where: None,
            trim_what: None,
            expr,
            trim_characters: None,
        } => bind_scalar(
            ScalarFunction::Trim,
            vec![bind_expr_inner(
                expr, tables, aggregates, windows, subqueries,
            )?],
        ),
        Expr::RLike {
            negated,
            expr: inner,
            pattern,
            ..
        } => bind_scalar(
            ScalarFunction::RegexpLike { negated: *negated },
            vec![
                bind_expr_inner(inner, tables, aggregates, windows, subqueries)?,
                bind_expr_inner(pattern, tables, aggregates, windows, subqueries)?,
            ],
        ),
        Expr::Subquery(query) => match single_row_expression(query) {
            Some(inner) => bind_expr_inner(inner, tables, aggregates, windows, subqueries),
            None => match aggregates
                .is_some()
                .then(|| outer_aggregate_expression(query))
                .flatten()
            {
                Some(inner) => bind_expr_inner(inner, tables, aggregates, windows, subqueries),
                None => bind_scalar_subquery(query, subqueries),
            },
        },
        Expr::Exists { subquery, negated } => {
            let resolver =
                subqueries.ok_or_else(|| BindError::UnsupportedSubquery(subquery.to_string()))?;
            if let Some(held) = outer_having_as_value(subquery, *negated, resolver)
                && let Ok(bound) = bind_expr_inner(&held, tables, aggregates, windows, subqueries)
            {
                return Ok(bound);
            }
            let mut query = resolver(subquery)?;
            // An ungrouped aggregate is one row whatever it reads, so its
            // existence is known without running it. Under HAVING the row
            // exists exactly where the HAVING condition is true, which is a
            // scalar subquery's question.
            if one_row_aggregate(subquery, &query) {
                if query.having.is_none() {
                    return Ok(BoundExpr {
                        kind: BoundExprKind::Literal(Value::Boolean(!*negated)),
                        data_type: Some(DataType::Boolean),
                        nullable: false,
                    });
                }
                if let Some(held) = having_as_value(subquery, &query, *negated, resolver)
                    && let Ok(bound) =
                        bind_expr_inner(&held, tables, aggregates, windows, subqueries)
                {
                    return Ok(bound);
                }
            }
            // Row presence is all that matters; one row decides EXISTS.
            if query.limit.is_none() {
                query.limit = Some(BoundLimit {
                    offset: 0,
                    count: 1,
                });
            }
            Ok(BoundExpr {
                kind: BoundExprKind::ExistsSubquery {
                    query: Box::new(query),
                    negated: *negated,
                },
                data_type: Some(DataType::Boolean),
                nullable: false,
            })
        }
        Expr::InSubquery {
            expr,
            subquery,
            negated,
        } => match row::in_subquery(expr, subquery, *negated, false)? {
            Some(membership) => {
                bind_expr_inner(&membership, tables, aggregates, windows, subqueries)
            }
            None => bind_in_subquery(
                expr, subquery, *negated, tables, aggregates, windows, subqueries,
            ),
        },
        _ => Err(BindError::UnsupportedExpression(expr.to_string())),
    }
}

/// Whether `bound`, the binding of `query`, is an aggregate over the whole
/// of its input that no LIMIT can empty: exactly one row before HAVING.
fn one_row_aggregate(query: &Query, bound: &BoundQuery) -> bool {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return false;
    };
    let ungrouped = matches!(
        &select.group_by,
        GroupByExpr::Expressions(keys, modifiers) if keys.is_empty() && modifiers.is_empty()
    );
    ungrouped
        && select.distinct.is_none()
        && query.with.is_none()
        && bound.group_by.is_empty()
        && !bound.aggregates.is_empty()
        && bound.windows.is_empty()
        && bound.union_all.is_empty()
        && bound.set_ops.is_empty()
        && bound.recursive.is_none()
        && bound
            .limit
            .is_none_or(|limit| limit.offset == 0 && limit.count >= 1)
        && !outer_aggregate::lifts_any(bound)
}

/// `EXISTS (SELECT .. HAVING h)` over an ungrouped aggregate, as the truth
/// of `(SELECT h ..)`; `None` when the subquery orders or limits its row,
/// when `h` names a select alias that cannot be written out in its place,
/// or when `(SELECT h ..)` is no longer one aggregate row.
///
/// The aggregate row exists whatever the subquery reads, so the scalar form
/// is sound only while `h` itself aggregates: `HAVING 1` or a HAVING over
/// outer columns alone would leave `(SELECT h ..)` one row per input row,
/// none for an empty input. A select alias is the select item's value; with
/// the select list replaced the name would reach a column instead, so each
/// alias `h` names is replaced by the item it names. That is only the same
/// question while the name means the item and nothing else: an alias two
/// items share, one a column of the subquery's own tables also answers to,
/// or one named beside a nested subquery with a scope of its own is left
/// to the row-by-row reading. `bound` is the binding of `query`.
fn having_as_value(
    query: &Query,
    bound: &BoundQuery,
    negated: bool,
    resolver: &SubqueryResolver<'_>,
) -> Option<Expr> {
    if query.order_by.is_some() || query.limit_clause.is_some() {
        return None;
    }
    let mut value = query.clone();
    let SetExpr::Select(select) = value.body.as_mut() else {
        return None;
    };
    let mut having = select.having.take()?;
    let aliases = select
        .projection
        .iter()
        .filter_map(|item| match item {
            SelectItem::ExprWithAlias { alias, expr } => Some((alias.value.as_str(), expr)),
            _ => None,
        })
        .collect::<Vec<_>>();
    let item_named = |name: &str| {
        let mut items = aliases
            .iter()
            .filter(|(alias, _)| alias.eq_ignore_ascii_case(name));
        match (items.next(), items.next()) {
            (Some((_, item)), None) => Some(Ok(*item)),
            (Some(_), Some(_)) => Some(Err(())),
            (None, _) => None,
        }
    };
    let mut names_alias = false;
    let mut unreadable = false;
    let mut nests = false;
    let _ = sqlparser::ast::visit_expressions(&having, |candidate| {
        match candidate {
            Expr::Identifier(ident) => match item_named(&ident.value) {
                Some(Ok(_)) => names_alias = true,
                Some(Err(())) => unreadable = true,
                None => {}
            },
            Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } => nests = true,
            _ => {}
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
    if names_alias {
        let own_column = bound.from.iter().any(|source| {
            std::iter::once(&source.base)
                .chain(source.joins.iter().map(|join| &join.table))
                .any(|table| {
                    table
                        .columns
                        .iter()
                        .any(|column| item_named(&column.name).is_some())
                })
        });
        if unreadable || nests || own_column {
            return None;
        }
        // Children are visited before their parent, so an item written in
        // is not itself searched for the name it replaced.
        let _ = sqlparser::ast::visit_expressions_mut(&mut having, |candidate| {
            if let Expr::Identifier(ident) = candidate
                && let Some(Ok(item)) = item_named(&ident.value)
            {
                *candidate = Expr::Nested(Box::new(alias_expansion(item)));
            }
            std::ops::ControlFlow::<()>::Continue(())
        });
    } else if unreadable {
        return None;
    }
    select.projection = vec![SelectItem::UnnamedExpr(having)];
    let bound = resolver(&value).ok()?;
    if !one_row_aggregate(&value, &bound) {
        return None;
    }
    let held = Box::new(Expr::Subquery(Box::new(value)));
    Some(if negated {
        Expr::IsNotTrue(held)
    } else {
        Expr::IsTrue(held)
    })
}

/// `EXISTS (SELECT .. HAVING h)` over an ungrouped aggregate whose HAVING
/// reads only the enclosing query's columns, as the truth of `h` itself:
/// the aggregate row exists whatever the subquery reads, and `h` is one
/// value for that row. `None` unless every column `h` names is qualified by
/// a name none of the subquery's own relations answers to, `h` holds no
/// function call or subquery, and the subquery without its HAVING is one
/// aggregate row.
fn outer_having_as_value(
    query: &Query,
    negated: bool,
    resolver: &SubqueryResolver<'_>,
) -> Option<Expr> {
    if query.order_by.is_some() || query.limit_clause.is_some() || query.with.is_some() {
        return None;
    }
    let SetExpr::Select(select) = query.body.as_ref() else {
        return None;
    };
    let having = select.having.as_ref()?;
    let mut own = Vec::new();
    for table in &select.from {
        for factor in
            std::iter::once(&table.relation).chain(table.joins.iter().map(|join| &join.relation))
        {
            match factor {
                TableFactor::Table {
                    alias: Some(alias), ..
                }
                | TableFactor::Derived {
                    alias: Some(alias), ..
                } => own.push(alias.name.value.clone()),
                TableFactor::Table {
                    name, alias: None, ..
                } => own.push(name.0.last()?.as_ident()?.value.clone()),
                _ => return None,
            }
        }
    }
    let mut outer_only = true;
    let _ = sqlparser::ast::visit_expressions(having, |candidate| {
        let inner = match candidate {
            Expr::Identifier(_)
            | Expr::Function(_)
            | Expr::Subquery(_)
            | Expr::Exists { .. }
            | Expr::InSubquery { .. } => true,
            Expr::CompoundIdentifier(parts) => match parts.as_slice() {
                [.., qualifier, _] => own
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&qualifier.value)),
                _ => true,
            },
            _ => false,
        };
        if inner {
            outer_only = false;
            return std::ops::ControlFlow::Break(());
        }
        std::ops::ControlFlow::Continue(())
    });
    if !outer_only {
        return None;
    }
    let mut ungated = query.clone();
    let SetExpr::Select(ungated_select) = ungated.body.as_mut() else {
        return None;
    };
    ungated_select.having = None;
    let bound = resolver(&ungated).ok()?;
    if !one_row_aggregate(&ungated, &bound) {
        return None;
    }
    let held = Box::new(Expr::Nested(Box::new(having.clone())));
    Some(if negated {
        Expr::IsNotTrue(held)
    } else {
        Expr::IsTrue(held)
    })
}

fn bind_scalar_subquery(
    query: &Query,
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<BoundExpr, BindError> {
    let values = match bind_constant_subquery(query) {
        Ok(values) => values,
        Err(BindError::UnsupportedSubquery(_)) => {
            let resolver =
                subqueries.ok_or_else(|| BindError::UnsupportedSubquery(query.to_string()))?;
            let query = resolver(query)?;
            if query
                .projection
                .len()
                .saturating_sub(query.hidden_sort_columns)
                != 1
            {
                return Err(BindError::UnsupportedSubquery(
                    "scalar subquery must produce exactly one column".to_owned(),
                ));
            }
            let projection = &query.projection[0];
            let data_type = projection.expr.data_type;
            // A subquery's ENUM is a string to the statement around it:
            // `MySQL` orders it by its label and reads it as a number the
            // way it reads text.
            let label = selects_enum(&query, &projection.expr);
            let subquery = BoundExpr {
                kind: BoundExprKind::ScalarSubquery(Box::new(query)),
                data_type,
                nullable: true,
            };
            return Ok(if label {
                plain_text(subquery)
            } else {
                subquery
            });
        }
        Err(error) => return Err(error),
    };
    match values.as_slice() {
        [] => Ok(BoundExpr {
            kind: BoundExprKind::Literal(Value::Null),
            data_type: None,
            nullable: true,
        }),
        [value] => Ok(value.clone()),
        _ => Err(BindError::InvalidScalarSubqueryRows(values.len())),
    }
}

fn bind_in_subquery(
    expr: &Expr,
    query: &Query,
    negated: bool,
    tables: &[BoundTable],
    aggregates: &mut Option<&mut Vec<BoundAggregate>>,
    windows: &mut Option<&mut Vec<BoundWindow>>,
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<BoundExpr, BindError> {
    let expr = bind_expr_inner(expr, tables, aggregates, windows, subqueries)?;
    let values = match bind_constant_subquery(query) {
        Ok(values) => values,
        Err(BindError::UnsupportedSubquery(_)) => {
            let resolver =
                subqueries.ok_or_else(|| BindError::UnsupportedSubquery(query.to_string()))?;
            let query = resolver(query)?;
            if query
                .projection
                .len()
                .saturating_sub(query.hidden_sort_columns)
                != 1
            {
                return Err(BindError::UnsupportedSubquery(
                    "IN subquery must produce exactly one column".to_owned(),
                ));
            }
            let mut query = query;
            let projection = &query.projection[0];
            if !comparable(expr.data_type, projection.expr.data_type) {
                return Err(BindError::InvalidScalarFunction("IN subquery".to_owned()));
            }
            // A DATE member meets a DATETIME value as the instant at its
            // midnight: both sides are read as DATETIME(6), the subquery's
            // column where it is produced.
            let (expr, value) = unify_temporal_operands(expr, query.projection[0].expr.clone());
            let (expr, value) = membership_operands(expr, value);
            // The set-at-a-time form projects the member as written.
            if query.projection[0].expr != value {
                query.outer_set = None;
                query.outer_set_refusal =
                    Some("its member is read as another temporal type than written");
            }
            query.projection[0].expr = value;
            return Ok(BoundExpr {
                kind: BoundExprKind::InSubquery {
                    expr: Box::new(expr),
                    query: Box::new(query),
                    negated,
                },
                data_type: Some(DataType::Boolean),
                nullable: true,
            });
        }
        Err(error) => return Err(error),
    };
    let mut args = vec![expr];
    args.extend(values);
    if args[1..]
        .iter()
        .any(|value| !comparable(args[0].data_type, value.data_type))
    {
        return Err(BindError::InvalidScalarFunction("IN subquery".to_owned()));
    }
    function::in_list_of(args, negated, tables)
}

/// The two sides of `x IN (SELECT y ...)` as the values `x = y` compares.
/// A set is searched by value, so both sides have to be in one domain
/// before it is built: text beside a DECIMAL or a DOUBLE is the DOUBLE it
/// reads as and the DECIMAL with it, a TIME beside a number or text is
/// compared as a time, and a date beside a number as the number it spells.
/// Left as written, `'1' IN (SELECT 1.00)` looked for the text `1` among
/// `1.00` and `time_col IN (SELECT 1)` for a time among integers.
fn membership_operands(left: BoundExpr, right: BoundExpr) -> (BoundExpr, BoundExpr) {
    let (left, right) = unify_time_operands(left, right);
    let (left, right) = text_as_number(left, right);
    let double =
        |expr: &BoundExpr| matches!(expr.data_type, Some(DataType::Float32 | DataType::Float64));
    let decimal = |expr: &BoundExpr| matches!(expr.data_type, Some(DataType::Decimal { .. }));
    let mixed = (double(&left) && (decimal(&right) || is_plain_text(&right)))
        || (double(&right) && (decimal(&left) || is_plain_text(&left)));
    if mixed {
        (
            cast_to(left, DataType::Float64),
            cast_to(right, DataType::Float64),
        )
    } else {
        (left, right)
    }
}

fn bind_constant_subquery(query: &Query) -> Result<Vec<BoundExpr>, BindError> {
    if query.with.is_some()
        || query.order_by.is_some()
        || query.fetch.is_some()
        || !query.locks.is_empty()
        || query.for_clause.is_some()
        || query.settings.is_some()
        || query.format_clause.is_some()
        || !query.pipe_operators.is_empty()
    {
        return Err(BindError::UnsupportedSubquery(query.to_string()));
    }
    let mut values = bind_constant_set_expr(&query.body)?;
    if let Some(limit) = &query.limit_clause {
        let limit = bind_limit(limit)?;
        let start = usize::try_from(limit.offset)
            .unwrap_or(usize::MAX)
            .min(values.len());
        let end = start
            .saturating_add(usize::try_from(limit.count).unwrap_or(usize::MAX))
            .min(values.len());
        values = values[start..end].to_vec();
    }
    Ok(values)
}

fn bind_constant_set_expr(expression: &SetExpr) -> Result<Vec<BoundExpr>, BindError> {
    match expression {
        SetExpr::Select(select)
            if select.from.is_empty()
                && select.selection.is_none()
                && select.having.is_none()
                && matches!(&select.group_by, GroupByExpr::Expressions(expressions, modifiers) if expressions.is_empty() && modifiers.is_empty()) =>
        {
            validate_select_shape(select)?;
            if select.distinct.is_some() {
                return Err(BindError::UnsupportedSubquery(select.to_string()));
            }
            let [item] = select.projection.as_slice() else {
                return Err(BindError::UnsupportedSubquery(select.to_string()));
            };
            let (SelectItem::UnnamedExpr(expression)
            | SelectItem::ExprWithAlias {
                expr: expression, ..
            }) = item
            else {
                return Err(BindError::UnsupportedSubquery(select.to_string()));
            };
            let mut aggregates = None;
            match bind_expr_inner(expression, &[], &mut aggregates, &mut None, None) {
                Ok(value) => Ok(vec![value]),
                // A window function is no constant: it is computed over the
                // one row this SELECT produces, by the query it is.
                Err(BindError::UnsupportedExpression(_)) if has_window_function(expression) => {
                    Err(BindError::UnsupportedSubquery(select.to_string()))
                }
                // Nor is an aggregate: it is computed over that one row, so
                // `(SELECT COUNT(*))` is 1. One that names a column stays
                // refused, since a column from the query outside may make
                // the aggregate that query's own.
                Err(BindError::GroupFunctionMisplaced(_)) if !names_a_column(expression) => {
                    Err(BindError::UnsupportedSubquery(select.to_string()))
                }
                Err(error) => Err(error),
            }
        }
        SetExpr::SetOperation {
            left,
            op: SetOperator::Union,
            set_quantifier: SetQuantifier::All,
            right,
        } => {
            let mut values = bind_constant_set_expr(left)?;
            values.extend(bind_constant_set_expr(right)?);
            Ok(values)
        }
        SetExpr::Query(query) => bind_constant_subquery(query),
        _ => Err(BindError::UnsupportedSubquery(expression.to_string())),
    }
}

/// Whether `expression` names a column anywhere.
fn names_a_column(expression: &Expr) -> bool {
    sqlparser::ast::visit_expressions(expression, |node| {
        if matches!(node, Expr::Identifier(_) | Expr::CompoundIdentifier(_)) {
            std::ops::ControlFlow::Break(())
        } else {
            std::ops::ControlFlow::Continue(())
        }
    })
    .is_break()
}

/// Whether `expression` calls a window function anywhere.
fn has_window_function(expression: &Expr) -> bool {
    let found: std::ops::ControlFlow<()> = sqlparser::ast::visit_expressions(expression, |node| {
        if matches!(node, Expr::Function(function) if function.over.is_some()) {
            std::ops::ControlFlow::Break(())
        } else {
            std::ops::ControlFlow::Continue(())
        }
    });
    found.is_break()
}

fn bind_column(identifiers: &[Ident], tables: &[BoundTable]) -> Result<BoundExpr, BindError> {
    let mut matches = tables
        .iter()
        .flat_map(|table| &table.columns)
        .filter(|column| match identifiers {
            // USING/NATURAL right-side columns resolve only through a
            // qualified reference; unqualified names see the left side.
            [column_name] => {
                !column.using_shadowed && column.name.eq_ignore_ascii_case(&column_name.value)
            }
            [relation, column_name] => {
                column.relation_name.eq_ignore_ascii_case(&relation.value)
                    && column.name.eq_ignore_ascii_case(&column_name.value)
            }
            [database, table_name, column_name] => {
                let table = tables.iter().find(|table| {
                    table.database_id == column.database_id && table.table_id == column.table_id
                });
                table.is_some_and(|table| {
                    // The table goes by its alias here too, and by its own
                    // name where no relation of the query has that one.
                    let named = |relation: &str| relation.eq_ignore_ascii_case(&table_name.value);
                    table.database_name.eq_ignore_ascii_case(&database.value)
                        && column.name.eq_ignore_ascii_case(&column_name.value)
                        && if tables
                            .iter()
                            .flat_map(|table| &table.columns)
                            .any(|column| named(&column.relation_name))
                        {
                            named(&column.relation_name)
                        } else {
                            pintail_types::same_in_any_case(&table.table_name, &table_name.value)
                        }
                })
            }
            _ => false,
        })
        .collect::<Vec<_>>();

    // SQL name resolution searches the innermost query scope first. An
    // unqualified local column therefore shadows an identically named outer
    // column instead of becoming ambiguous merely because correlation is
    // available.
    if matches.iter().any(|column| !column.outer) {
        matches.retain(|column| !column.outer);
    }
    // The same holds between enclosing scopes: a name two of them declare
    // means the nearer one, and is ambiguous only within one scope.
    if let Some(nearest) = matches.iter().map(|column| column.scope_depth).min() {
        matches.retain(|column| column.scope_depth == nearest);
    }

    let column = match matches.as_slice() {
        [column] => (*column).clone(),
        [] => {
            return Err(BindError::UnknownColumn(
                identifiers
                    .iter()
                    .map(|identifier| identifier.value.as_str())
                    .collect::<Vec<_>>()
                    .join("."),
            ));
        }
        _ => {
            return Err(BindError::AmbiguousColumn(
                identifiers
                    .last()
                    .map_or_else(String::new, |identifier| identifier.value.clone()),
            ));
        }
    };

    Ok(BoundExpr::column(column))
}

fn bind_literal(value: &SqlValue) -> Result<BoundExpr, BindError> {
    if crate::session_binary_literals()
        && let SqlValue::SingleQuotedString(text) | SqlValue::DoubleQuotedString(text) = value
    {
        return Ok(BoundExpr {
            kind: BoundExprKind::Literal(Value::Binary(
                crate::session_client_character_set().encode(text),
            )),
            data_type: Some(DataType::Binary),
            nullable: false,
        });
    }
    Ok(crate::text_charset::annotate(
        bind_literal_raw(value)?,
        crate::session_character_set(),
    ))
}

fn bind_literal_raw(value: &SqlValue) -> Result<BoundExpr, BindError> {
    let (value, declared) = match value {
        SqlValue::Null => (Value::Null, None),
        SqlValue::Boolean(value) => (Value::Boolean(*value), None),
        // MySQL quotes strings either way, and N'...' is a string too.
        SqlValue::SingleQuotedString(value)
        | SqlValue::DoubleQuotedString(value)
        | SqlValue::NationalStringLiteral(value) => (Value::Utf8(value.clone()), None),
        SqlValue::Number(value, _) => parse_number(value)?,
        // X'414243' and 0x414243 are binary strings of those bytes.
        SqlValue::HexStringLiteral(digits) => (Value::Binary(hex_bytes(digits)?), None),
        // b'101' is a binary string holding the bits, most significant first.
        SqlValue::SingleQuotedByteStringLiteral(bits) => (Value::Binary(bit_bytes(bits)?), None),
        _ => return Err(BindError::UnsupportedLiteral(value.to_string())),
    };
    Ok(BoundExpr {
        data_type: declared.or_else(|| value.data_type()),
        nullable: matches!(value, Value::Null),
        kind: BoundExprKind::Literal(value),
    })
}

/// Types a numeric literal the way `MySQL` does.
///
/// An exponent makes the literal approximate (`DOUBLE`); a bare decimal point
/// keeps it exact (`DECIMAL`). Typing every dotted literal as `Float64` meant
/// exact-value rounding never applied to one, so `ROUND(1.005, 2)` answered 1
/// where `MySQL` answers 1.01 — the f64 nearest to 1.005 is below it, and no
/// amount of care in the rounding kernel recovers a digit the carrier lost.
///
/// The declared type rides alongside the value because a decimal travels on
/// the canonical-text carrier, whose own `data_type()` is `Utf8`.
/// The bytes a hex literal spells; an odd digit count is left-padded, as
/// `MySQL` pads it.
fn hex_bytes(digits: &str) -> Result<Vec<u8>, BindError> {
    let padded = if digits.len() % 2 == 1 {
        format!("0{digits}")
    } else {
        digits.to_owned()
    };
    (0..padded.len())
        .step_by(2)
        .map(|index| {
            u8::from_str_radix(&padded[index..index + 2], 16)
                .map_err(|_| BindError::UnsupportedLiteral(format!("X'{digits}'")))
        })
        .collect()
}

/// The bytes a bit literal spells, most significant bit first, padded to
/// whole bytes on the left.
fn bit_bytes(bits: &str) -> Result<Vec<u8>, BindError> {
    if bits.is_empty() || !bits.bytes().all(|bit| bit == b'0' || bit == b'1') {
        return Err(BindError::UnsupportedLiteral(format!("b'{bits}'")));
    }
    let padded = format!("{}{bits}", "0".repeat((8 - bits.len() % 8) % 8));
    (0..padded.len())
        .step_by(8)
        .map(|index| {
            u8::from_str_radix(&padded[index..index + 8], 2)
                .map_err(|_| BindError::UnsupportedLiteral(format!("b'{bits}'")))
        })
        .collect()
}

fn parse_number(value: &str) -> Result<(Value, Option<DataType>), BindError> {
    if value.contains(['e', 'E']) {
        return value
            .parse::<f64>()
            .map(|number| (Value::float64(number), Some(DataType::Float64)))
            .map_err(|_| BindError::InvalidNumericLiteral(value.to_owned()));
    }
    if let Some((integer, fraction)) = value.split_once('.') {
        // Reject anything that is not digits with an optional sign, rather
        // than silently accepting a shape the decimal carrier cannot hold.
        let digits = integer.trim_start_matches(['-', '+']);
        if !fraction.chars().all(|character| character.is_ascii_digit())
            || !digits.chars().all(|character| character.is_ascii_digit())
        {
            return Err(BindError::InvalidNumericLiteral(value.to_owned()));
        }
        let sign = &integer[..integer.len() - digits.len()];
        let (digits, fraction) = decimal_literal_digits(digits, fraction);
        let scale = u8::try_from(fraction.len())
            .map_err(|_| BindError::InvalidNumericLiteral(value.to_owned()))?
            .min(MAX_DECIMAL_SCALE);
        let precision = u8::try_from(digits.len().saturating_add(fraction.len()))
            .unwrap_or(MAX_DECIMAL_PRECISION)
            .clamp(scale.max(1), MAX_DECIMAL_PRECISION);
        return Ok((
            Value::Utf8(if fraction.is_empty() {
                format!("{sign}{digits}")
            } else {
                format!("{sign}{digits}.{fraction}")
            }),
            Some(DataType::Decimal { precision, scale }),
        ));
    }
    if let Ok(parsed) = value.parse::<i64>() {
        return Ok((Value::Int64(parsed), Some(DataType::Int64)));
    }
    if let Ok(parsed) = value.parse::<u64>() {
        return Ok((Value::UInt64(parsed), Some(DataType::UInt64)));
    }
    // Past BIGINT UNSIGNED, MySQL reads an integer literal as a DECIMAL.
    let digits = value.trim_start_matches(['-', '+']);
    if digits.is_empty() || !digits.chars().all(|character| character.is_ascii_digit()) {
        return Err(BindError::InvalidNumericLiteral(value.to_owned()));
    }
    let sign = &value[..value.len() - digits.len()];
    let (digits, _) = decimal_literal_digits(digits, "");
    let precision = u8::try_from(digits.len())
        .unwrap_or(MAX_DECIMAL_PRECISION)
        .clamp(1, MAX_DECIMAL_PRECISION);
    Ok((
        Value::Utf8(format!("{sign}{digits}")),
        Some(DataType::Decimal {
            precision,
            scale: 0,
        }),
    ))
}

/// The digits a decimal literal keeps. `MySQL` reads one into nine groups
/// of nine digits, the whole part and the fraction each rounded up to whole
/// groups. A whole part that needs more than nine groups (past 81 digits)
/// is the largest DECIMAL, sixty-five nines; otherwise the fraction is cut,
/// not rounded, to the groups the whole part leaves.
fn decimal_literal_digits<'a>(
    digits: &'a str,
    fraction: &'a str,
) -> (std::borrow::Cow<'a, str>, &'a str) {
    const GROUPS: usize = 9;
    const GROUP_DIGITS: usize = 9;
    let whole_groups = digits.len().div_ceil(GROUP_DIGITS);
    if whole_groups > GROUPS {
        return (
            std::borrow::Cow::Owned("9".repeat(usize::from(MAX_DECIMAL_PRECISION))),
            "",
        );
    }
    let kept = ((GROUPS - whole_groups) * GROUP_DIGITS).min(fraction.len());
    (std::borrow::Cow::Borrowed(digits), &fraction[..kept])
}

#[allow(clippy::too_many_lines)]
fn bind_unary(
    operator: UnaryOperator,
    expr: &Expr,
    tables: &[BoundTable],
    aggregates: &mut Option<&mut Vec<BoundAggregate>>,
    windows: &mut Option<&mut Vec<BoundWindow>>,
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<BoundExpr, BindError> {
    let written = expr;
    let expr = bind_expr_inner(expr, tables, aggregates, windows, subqueries)?;
    if operator == UnaryOperator::BitwiseNot {
        let expr = if expr.data_type == Some(DataType::Binary) && !unintroduced_bit_literal(written)
        {
            expr
        } else {
            numeric_bit_input(expr, written)?
        };
        return bind_scalar(ScalarFunction::BitNot, vec![expr]);
    }
    // A negated unsigned literal is how -9223372036854775808 reaches the
    // binder: the magnitude alone does not fit BIGINT, so it arrives
    // unsigned. MySQL reads the negation as BIGINT when it fits and as a
    // DECIMAL past that; folding the literal here gives it the same types.
    if operator == UnaryOperator::Minus
        && let BoundExprKind::Literal(Value::UInt64(magnitude)) = &expr.kind
    {
        let magnitude = *magnitude;
        let (value, data_type) = if let Ok(signed) = i64::try_from(magnitude) {
            (Value::Int64(-signed), DataType::Int64)
        } else if magnitude == 1 << 63 {
            (Value::Int64(i64::MIN), DataType::Int64)
        } else {
            let text = format!("-{magnitude}");
            let precision = u8::try_from(text.len() - 1).unwrap_or(MAX_DECIMAL_PRECISION);
            (
                Value::Utf8(text),
                DataType::Decimal {
                    precision,
                    scale: 0,
                },
            )
        };
        return Ok(BoundExpr {
            nullable: false,
            data_type: Some(data_type),
            kind: BoundExprKind::Literal(value),
        });
    }
    // BIGINT's lowest value has no BIGINT negation, and a constant's is
    // exact: --9223372036854775808 is 9223372036854775808.
    if operator == UnaryOperator::Minus
        && matches!(expr.kind, BoundExprKind::Literal(Value::Int64(i64::MIN)))
    {
        return Ok(BoundExpr {
            nullable: false,
            data_type: Some(DataType::Decimal {
                precision: 19,
                scale: 0,
            }),
            kind: BoundExprKind::Literal(Value::Utf8(i64::MIN.unsigned_abs().to_string())),
        });
    }
    // Negation is arithmetic, so its operand is read as a number: a truth
    // value and an unsigned integer negate as BIGINT; text, and an unintroduced hex
    // literal read as the integer its bytes spell, negate as a double.
    let expr = if matches!(operator, UnaryOperator::Minus | UnaryOperator::Not) {
        choice_as_number(expr)
    } else {
        expr
    };
    // A date or a time negates as the number it reads as, and that number
    // is a double: -DATE '2024-03-05' is -20240305, and a DATETIME(6) keeps
    // the microseconds a double holds. The double shows the digits of the
    // fraction it was read with (see `BoundExpr::numeric_decimals`).
    let temporal = operator == UnaryOperator::Minus
        && matches!(
            expr.data_type,
            Some(DataType::Date32 | DataType::DateTime64 { .. } | DataType::Time64 { .. })
        );
    let expr = match operator {
        UnaryOperator::Minus if temporal => cast_to(temporal_as_number(expr), DataType::Float64),
        UnaryOperator::Minus => json_as_number(temporal_as_number(expr)),
        UnaryOperator::Not => json_truth(expr),
        _ => expr,
    };
    let (expr, negated_type) = match expr.data_type {
        _ if operator != UnaryOperator::Minus => (expr, None),
        // An unsigned constant negates exactly, past the signed range: -~1
        // is -18446744073709551614, a DECIMAL. One that fits a BIGINT
        // negates as a BIGINT, as a column's negation always does (out of
        // range where it does not fit). A constant whose value cannot be
        // read here keeps the DECIMAL, which holds any of them.
        Some(DataType::UInt64) if is_constant_number(&expr) => {
            let negated = match constant_unsigned(&expr) {
                Some(value) if i64::try_from(value).is_ok() => DataType::Int64,
                _ => DataType::Decimal {
                    // A written number has twenty digits at most; MySQL
                    // allows a computed one a digit more.
                    precision: if matches!(expr.kind, BoundExprKind::Literal(_)) {
                        20
                    } else {
                        21
                    },
                    scale: 0,
                },
            };
            (expr, Some(negated))
        }
        Some(DataType::Binary) if unintroduced_bit_literal(written) => {
            (numeric_bit_input(expr, written)?, Some(DataType::Float64))
        }
        Some(DataType::Utf8 | DataType::Binary) => (expr, Some(DataType::Float64)),
        // A truth value, a year and every unsigned integer negate as BIGINT.
        Some(
            DataType::Boolean
            | DataType::Year
            | DataType::UInt8
            | DataType::UInt16
            | DataType::UInt32
            | DataType::UInt64,
        ) => (expr, Some(DataType::Int64)),
        data_type => (expr, data_type),
    };
    // `+x` is `x` in `MySQL`, whatever its type: text stays the text it was,
    // and a truth value the truth value (a BOOLEAN has no numeric identity
    // to evaluate, so binding one failed at execution).
    if operator == UnaryOperator::Plus
        && matches!(
            expr.data_type,
            Some(DataType::Utf8 | DataType::Binary | DataType::Boolean)
        )
    {
        return Ok(expr);
    }
    let (op, data_type) = match operator {
        UnaryOperator::Plus if is_numeric(expr.data_type) => (UnaryOp::Plus, expr.data_type),
        UnaryOperator::Minus if is_numeric(expr.data_type) => (UnaryOp::Minus, negated_type),
        UnaryOperator::Not if is_truth_value(expr.data_type) => {
            (UnaryOp::Not, Some(DataType::Boolean))
        }
        _ => {
            return Err(BindError::InvalidUnaryType {
                operation: operator.to_string(),
                actual: expr.data_type,
            });
        }
    };
    Ok(BoundExpr {
        nullable: expr.nullable,
        data_type,
        kind: BoundExprKind::Unary {
            op,
            expr: Box::new(expr),
        },
    })
}

/// Whether a `TIME '...'` literal spells a TIME. Unlike a cast, which reads
/// what it can and stops at the end of the range, the literal is wrong
/// when anything in it is: text that is not a duration or is followed by
/// more, and a duration that - rounded to microseconds - is past
/// 838:59:59 either way.
fn is_time_literal(text: &str) -> bool {
    let body = text.trim_start();
    let body = body.strip_prefix(['-', '+']).unwrap_or(body);
    let Some(read) = pintail_types::read_duration_text(body) else {
        return false;
    };
    if !body[read.read..].trim_end().is_empty() {
        return false;
    }
    let seconds = read
        .hours
        .saturating_mul(3_600)
        .saturating_add(read.minutes * 60 + read.seconds);
    let top = 838 * 3_600 + 59 * 60 + 59;
    let fraction = read.fraction.as_bytes();
    // Past the top by any microsecond, or by a rounding digit.
    let over = fraction.iter().take(6).any(|digit| *digit != b'0')
        || fraction.iter().skip(6).take(3).any(|digit| *digit >= b'5');
    seconds < top || (seconds == top && !over)
}

/// The value of an unsigned constant built from whole-number literals,
/// casts between integers and the bit and arithmetic operators, where it
/// can be read without running anything; `None` for every other shape and
/// for arithmetic that leaves the unsigned range.
#[must_use]
pub fn constant_unsigned(expr: &BoundExpr) -> Option<u64> {
    let whole = |data_type: Option<DataType>| {
        matches!(
            data_type.map(DataType::storage_type),
            Some(DataType::Int64 | DataType::UInt64 | DataType::Boolean)
        )
    };
    match &expr.kind {
        BoundExprKind::Literal(Value::UInt64(value)) => Some(*value),
        BoundExprKind::Literal(Value::Int64(value)) => u64::try_from(*value).ok(),
        BoundExprKind::Literal(Value::Boolean(value)) => Some(u64::from(*value)),
        BoundExprKind::Unary {
            op: UnaryOp::Plus,
            expr,
        } => constant_unsigned(expr),
        BoundExprKind::Binary { op, left, right }
            if whole(left.data_type) && whole(right.data_type) =>
        {
            let (left, right) = (constant_unsigned(left)?, constant_unsigned(right)?);
            match op {
                BinaryOp::Add => left.checked_add(right),
                BinaryOp::Subtract => left.checked_sub(right),
                BinaryOp::Multiply => left.checked_mul(right),
                BinaryOp::BitAnd => Some(left & right),
                BinaryOp::BitOr => Some(left | right),
                BinaryOp::BitXor => Some(left ^ right),
                // A shift of sixty-four bits or more leaves nothing.
                BinaryOp::ShiftLeft => {
                    Some(u32::try_from(right).map_or(0, |by| left.checked_shl(by).unwrap_or(0)))
                }
                BinaryOp::ShiftRight => {
                    Some(u32::try_from(right).map_or(0, |by| left.checked_shr(by).unwrap_or(0)))
                }
                _ => None,
            }
        }
        BoundExprKind::Scalar { function, args } if args.len() == 1 && whole(args[0].data_type) => {
            let value = constant_unsigned(&args[0])?;
            match function {
                ScalarFunction::BitNot => Some(!value),
                ScalarFunction::BitCount => Some(u64::from(value.count_ones())),
                ScalarFunction::Cast(target) | ScalarFunction::DeclaredCast { target, .. }
                    if whole(Some(*target)) =>
                {
                    Some(value)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Whether `expr` is built from literals alone by operators and casts, so
/// that `MySQL` knows its value when it types what is computed from it.
fn is_constant_number(expr: &BoundExpr) -> bool {
    match &expr.kind {
        BoundExprKind::Literal(_) => true,
        BoundExprKind::Unary { expr, .. } => is_constant_number(expr),
        BoundExprKind::Binary { left, right, .. } => {
            is_constant_number(left) && is_constant_number(right)
        }
        BoundExprKind::Scalar { function, args } => {
            matches!(
                function,
                ScalarFunction::BitNot
                    | ScalarFunction::BitCount
                    | ScalarFunction::Cast(_)
                    | ScalarFunction::DeclaredCast { .. }
            ) && args.iter().all(is_constant_number)
        }
        _ => false,
    }
}

#[allow(clippy::too_many_lines)]
fn bind_binary(
    left: &Expr,
    operator: &BinaryOperator,
    right: &Expr,
    tables: &[BoundTable],
    aggregates: &mut Option<&mut Vec<BoundAggregate>>,
    windows: &mut Option<&mut Vec<BoundWindow>>,
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<BoundExpr, BindError> {
    // An element of a row compared as a whole stores no JSON constant; past
    // that, it is the operand as written.
    let whole_row = row_pair(left) || row_pair(right);
    let (left, right) = (unmarked(left), unmarked(right));
    // MySQL's inline interval arithmetic (`expr ± INTERVAL n unit`,
    // `INTERVAL n unit + expr`) is DATE_ADD/DATE_SUB spelled as an operator.
    if matches!(operator, BinaryOperator::Plus | BinaryOperator::Minus) {
        if let Expr::Interval(interval) = right {
            return bind_interval_arithmetic(
                left,
                interval,
                matches!(operator, BinaryOperator::Minus),
                tables,
                aggregates,
                windows,
                subqueries,
            );
        }
        if let (BinaryOperator::Plus, Expr::Interval(interval)) = (operator, left) {
            return bind_interval_arithmetic(
                right, interval, false, tables, aggregates, windows, subqueries,
            );
        }
    }
    // sqlparser gives -> and ->> LOWER precedence than comparison and IS
    // [NOT] NULL, while MySQL binds them tightest - so `meta->>'$.k' = 'x'`
    // arrives as `meta ->> ('$.k' = 'x')` and the extractor received the
    // comparison's boolean as its path (found by the oracle's JSON family:
    // the filter died on a path of "0"). Reassociate at the AST before
    // binding: the arrow takes the comparison's LEFT operand as its path,
    // and the comparison applies to the extraction.
    if matches!(operator, BinaryOperator::Arrow | BinaryOperator::LongArrow) {
        match right {
            Expr::BinaryOp {
                left: path,
                op,
                right: operand,
            } => {
                let extracted = Expr::BinaryOp {
                    left: Box::new(left.clone()),
                    op: operator.clone(),
                    right: path.clone(),
                };
                return bind_binary(
                    &extracted, op, operand, tables, aggregates, windows, subqueries,
                );
            }
            Expr::IsNull(path) => {
                let extracted = Expr::BinaryOp {
                    left: Box::new(left.clone()),
                    op: operator.clone(),
                    right: path.clone(),
                };
                return bind_expr_inner(
                    &Expr::IsNull(Box::new(extracted)),
                    tables,
                    aggregates,
                    windows,
                    subqueries,
                );
            }
            Expr::IsNotNull(path) => {
                let extracted = Expr::BinaryOp {
                    left: Box::new(left.clone()),
                    op: operator.clone(),
                    right: path.clone(),
                };
                return bind_expr_inner(
                    &Expr::IsNotNull(Box::new(extracted)),
                    tables,
                    aggregates,
                    windows,
                    subqueries,
                );
            }
            _ => {}
        }
    }
    if let (Expr::Tuple(lefts), Expr::Tuple(rights)) = (left, right)
        && matches!(
            operator,
            BinaryOperator::Eq
                | BinaryOperator::NotEq
                | BinaryOperator::Lt
                | BinaryOperator::LtEq
                | BinaryOperator::Gt
                | BinaryOperator::GtEq
        )
    {
        return bind_expr_inner(
            &row_comparison(lefts, operator, rights)?,
            tables,
            aggregates,
            windows,
            subqueries,
        );
    }
    let (written_left, written_right) = (left, right);
    let left = bind_expr_inner(left, tables, aggregates, windows, subqueries)?;
    let right = bind_expr_inner(right, tables, aggregates, windows, subqueries)?;
    // Beside a JSON value, an operand written as a truth value is the JSON
    // boolean; only the written form tells it from an integer.
    let (left, right) = if matches!(
        operator,
        BinaryOperator::Eq
            | BinaryOperator::NotEq
            | BinaryOperator::Lt
            | BinaryOperator::LtEq
            | BinaryOperator::Gt
            | BinaryOperator::GtEq
            | BinaryOperator::Spaceship
    ) {
        let json = |expr: &BoundExpr| expr.data_type == Some(DataType::Json);
        let right = if json(&left) {
            json_truth_operand(right, written_right)
        } else {
            right
        };
        let left = if json(&right) {
            json_truth_operand(left, written_left)
        } else {
            left
        };
        (left, right)
    } else {
        (left, right)
    };
    // A truth value is a number, and so is either side of `<=>` beside one.
    let (left, right) = match operator {
        BinaryOperator::And | BinaryOperator::Or | BinaryOperator::Xor => (
            json_truth(choice_as_number(left)),
            json_truth(choice_as_number(right)),
        ),
        BinaryOperator::Spaceship if compares_as_number(&right) => (choice_as_number(left), right),
        BinaryOperator::Spaceship if compares_as_number(&left) => (left, choice_as_number(right)),
        _ => (left, right),
    };
    if matches!(
        operator,
        BinaryOperator::BitwiseAnd
            | BinaryOperator::BitwiseOr
            | BinaryOperator::BitwiseXor
            | BinaryOperator::PGBitwiseShiftLeft
            | BinaryOperator::PGBitwiseShiftRight
    ) {
        return bind_bit_operator(left, right, operator, written_left, written_right);
    }
    if *operator == BinaryOperator::StringConcat {
        return bind_scalar(ScalarFunction::Concat, vec![left, right]);
    }
    ensure_binary_collation(operator, &left, &right)?;
    let comparison = match operator {
        BinaryOperator::Eq => Some(BinaryOp::Equal),
        BinaryOperator::NotEq => Some(BinaryOp::NotEqual),
        BinaryOperator::Lt => Some(BinaryOp::Less),
        BinaryOperator::LtEq => Some(BinaryOp::LessOrEqual),
        BinaryOperator::Gt => Some(BinaryOp::Greater),
        BinaryOperator::GtEq => Some(BinaryOp::GreaterOrEqual),
        _ => None,
    };
    if let Some(op) = comparison
        && !whole_row
        && let Some(compared) = json_column_comparison(op, &left, &right, tables)
    {
        return Ok(compared);
    }
    // MySQL's null-safe equality: 1 when both are NULL, 0 when exactly one
    // is, the plain comparison otherwise - and never NULL itself. Desugared
    // to COALESCE((l IS NULL AND r IS NULL) OR l = r, FALSE) so every
    // executor path treats it as ordinary boolean algebra.
    if matches!(operator, BinaryOperator::Spaceship) {
        let right = year_constant_operand(&left, right);
        let left = year_constant_operand(&right, left);
        let both_null = BoundExpr {
            data_type: Some(DataType::Boolean),
            nullable: false,
            kind: BoundExprKind::Binary {
                op: BinaryOp::And,
                left: Box::new(BoundExpr {
                    data_type: Some(DataType::Boolean),
                    nullable: false,
                    kind: BoundExprKind::IsNull {
                        expr: Box::new(left.clone()),
                        negated: false,
                    },
                }),
                right: Box::new(BoundExpr {
                    data_type: Some(DataType::Boolean),
                    nullable: false,
                    kind: BoundExprKind::IsNull {
                        expr: Box::new(right.clone()),
                        negated: false,
                    },
                }),
            },
        };
        let equal = if let Some(decimals) = fixed_float_comparison_decimals(
            &left,
            &right,
            aggregates.as_deref().map_or(&[], Vec::as_slice),
        ) {
            fixed_float_comparison(BinaryOp::Equal, left, right, decimals)
        } else {
            function::equality_expr_converting(left, right, Some(tables))?
        };
        let either = BoundExpr {
            data_type: Some(DataType::Boolean),
            nullable: equal.nullable,
            kind: BoundExprKind::Binary {
                op: BinaryOp::Or,
                left: Box::new(both_null),
                right: Box::new(equal),
            },
        };
        return bind_scalar(
            ScalarFunction::Coalesce,
            vec![
                either,
                BoundExpr {
                    data_type: Some(DataType::Boolean),
                    nullable: false,
                    kind: BoundExprKind::Literal(Value::Boolean(false)),
                },
            ],
        );
    }
    if matches!(operator, BinaryOperator::Arrow | BinaryOperator::LongArrow) {
        return bind_scalar(
            ScalarFunction::JsonExtract {
                unquote: matches!(operator, BinaryOperator::LongArrow),
            },
            vec![left, right],
        );
    }
    let (left, right) = if matches!(
        operator,
        BinaryOperator::Eq
            | BinaryOperator::NotEq
            | BinaryOperator::Lt
            | BinaryOperator::LtEq
            | BinaryOperator::Gt
            | BinaryOperator::GtEq
    ) {
        let numeric = |ty| {
            exact_numeric_type(ty) || matches!(ty, Some(DataType::Float32 | DataType::Float64))
        };
        // A hex or bit literal compared with a number is that number:
        // `bigint_col = 0x8000000000000000` compares 9223372036854775808, not
        // eight bytes against an integer.
        let left = if numeric(right.data_type) && unintroduced_bit_literal(written_left) {
            numeric_bit_input(left, written_left)?
        } else {
            left
        };
        let right = if numeric(left.data_type) && unintroduced_bit_literal(written_right) {
            numeric_bit_input(right, written_right)?
        } else {
            right
        };
        let left = if numeric(right.data_type) {
            choice_as_number(temporal_extremum_as_number(left))
        } else {
            left
        };
        let right = if numeric(left.data_type) {
            choice_as_number(temporal_extremum_as_number(right))
        } else {
            right
        };
        let (left, right) = unify_temporal_operands(left, right);
        let (left, right) = unify_time_operands(left, right);
        let right = year_constant_operand(&left, right);
        let left = year_constant_operand(&right, left);
        let right = canonical_literal_operand(&left, right)?;
        let left = canonical_literal_operand(&right, left)?;
        let (left, right) = text_as_number(left, right);
        let (left, right) = crate::text_charset::binary_pair(left, right);
        rewrite_json_comparison(left, right)
    } else {
        (left, right)
    };
    let (left, right) = if matches!(
        operator,
        BinaryOperator::Plus
            | BinaryOperator::Minus
            | BinaryOperator::Multiply
            | BinaryOperator::Divide
            | BinaryOperator::Modulo
            | BinaryOperator::MyIntegerDivide
    ) {
        // Beside a whole number a bit literal is a signed BIGINT: `b'1' - 2`
        // is -1 and sixty-four ones are -1, where a hex literal of the same
        // bytes is unsigned. Division by `/` and arithmetic with a DECIMAL,
        // a DOUBLE or text read it unsigned.
        let whole = |expr: &BoundExpr, written: &Expr| {
            unintroduced_bit_literal(written)
                || matches!(
                    expr.data_type.map(DataType::storage_type),
                    Some(DataType::Int64 | DataType::UInt64 | DataType::Boolean)
                )
        };
        let signed = !matches!(operator, BinaryOperator::Divide);
        let (left_signed, right_signed) = (
            signed && bit_literal(written_left) && whole(&right, written_right),
            signed && bit_literal(written_right) && whole(&left, written_left),
        );
        let truncating = matches!(operator, BinaryOperator::MyIntegerDivide);
        let left = if unintroduced_bit_literal(written_left) {
            let number = numeric_bit_input(left, written_left)?;
            if left_signed {
                signed_bit_literal(number, truncating)
            } else {
                number
            }
        } else {
            left
        };
        let right = if unintroduced_bit_literal(written_right) {
            let number = numeric_bit_input(right, written_right)?;
            if right_signed {
                signed_bit_literal(number, truncating)
            } else {
                number
            }
        } else {
            right
        };
        (
            json_as_number(choice_as_number(temporal_as_number(left))),
            json_as_number(choice_as_number(temporal_as_number(right))),
        )
    } else {
        (left, right)
    };
    let (op, data_type) = match operator {
        BinaryOperator::Plus
        | BinaryOperator::Minus
        | BinaryOperator::Multiply
        | BinaryOperator::Divide
        | BinaryOperator::Modulo
        | BinaryOperator::MyIntegerDivide
            if is_numeric(left.data_type) && is_numeric(right.data_type) =>
        {
            let op = match operator {
                BinaryOperator::Plus => BinaryOp::Add,
                BinaryOperator::Minus => BinaryOp::Subtract,
                BinaryOperator::Multiply => BinaryOp::Multiply,
                BinaryOperator::Divide => BinaryOp::Divide,
                BinaryOperator::Modulo => BinaryOp::Modulo,
                BinaryOperator::MyIntegerDivide => BinaryOp::IntegerDivide,
                _ => unreachable!("matched arithmetic operators"),
            };
            let result = arithmetic_type(op, left.data_type, right.data_type);
            // NO_UNSIGNED_SUBTRACTION makes a subtraction signed whatever its
            // operands: CAST(0 AS UNSIGNED) - 1 is -1, and an unsigned operand
            // past the signed range is out of range rather than wrapped.
            let result = if op == BinaryOp::Subtract
                && result == Some(DataType::UInt64)
                && crate::session_parse_mode().no_unsigned_subtraction
            {
                Some(DataType::Int64)
            } else {
                result
            };
            (op, result)
        }
        BinaryOperator::Eq
        | BinaryOperator::NotEq
        | BinaryOperator::Lt
        | BinaryOperator::LtEq
        | BinaryOperator::Gt
        | BinaryOperator::GtEq
            if comparable(left.data_type, right.data_type) =>
        {
            let op = match operator {
                BinaryOperator::Eq => BinaryOp::Equal,
                BinaryOperator::NotEq => BinaryOp::NotEqual,
                BinaryOperator::Lt => BinaryOp::Less,
                BinaryOperator::LtEq => BinaryOp::LessOrEqual,
                BinaryOperator::Gt => BinaryOp::Greater,
                BinaryOperator::GtEq => BinaryOp::GreaterOrEqual,
                _ => unreachable!("matched comparison operators"),
            };
            (op, Some(DataType::Boolean))
        }
        BinaryOperator::And | BinaryOperator::Or | BinaryOperator::Xor
            if is_truth_value(left.data_type) && is_truth_value(right.data_type) =>
        {
            let op = match operator {
                BinaryOperator::And => BinaryOp::And,
                BinaryOperator::Or => BinaryOp::Or,
                BinaryOperator::Xor => BinaryOp::Xor,
                _ => unreachable!("matched logic operators"),
            };
            (op, Some(DataType::Boolean))
        }
        _ => {
            return Err(BindError::InvalidBinaryTypes {
                operation: operator.to_string(),
                left: left.data_type,
                right: right.data_type,
            });
        }
    };
    if matches!(
        op,
        BinaryOp::Equal
            | BinaryOp::NotEqual
            | BinaryOp::Less
            | BinaryOp::LessOrEqual
            | BinaryOp::Greater
            | BinaryOp::GreaterOrEqual
    ) && let Some(decimals) = fixed_float_comparison_decimals(
        &left,
        &right,
        aggregates.as_deref().map_or(&[], Vec::as_slice),
    ) {
        return Ok(fixed_float_comparison(op, left, right, decimals));
    }
    if is_exact_decimal_comparison(op, &left, &right) {
        return Ok(bind_exact_decimal_comparison(op, left, right));
    }
    Ok(BoundExpr {
        nullable: left.nullable || right.nullable || op.answers_null(),
        data_type,
        kind: BoundExprKind::Binary {
            op,
            left: Box::new(left),
            right: Box::new(right),
        },
    })
}

fn fixed_float_comparison_decimals(
    left: &BoundExpr,
    right: &BoundExpr,
    aggregates: &[BoundAggregate],
) -> Option<u8> {
    if ![left, right]
        .iter()
        .any(|expr| matches!(expr.data_type, Some(DataType::Float32 | DataType::Float64)))
    {
        return None;
    }
    Some(
        left.numeric_decimals(aggregates)?
            .max(right.numeric_decimals(aggregates)?),
    )
}

fn fixed_float_comparison(
    op: BinaryOp,
    left: BoundExpr,
    right: BoundExpr,
    decimals: u8,
) -> BoundExpr {
    BoundExpr {
        nullable: left.nullable || right.nullable,
        data_type: Some(DataType::Boolean),
        kind: BoundExprKind::Scalar {
            function: ScalarFunction::FixedFloatComparison { op, decimals },
            args: vec![left, right],
        },
    }
}

fn is_collation_sensitive_binary(operator: &BinaryOperator) -> bool {
    matches!(
        operator,
        BinaryOperator::Eq
            | BinaryOperator::NotEq
            | BinaryOperator::Lt
            | BinaryOperator::LtEq
            | BinaryOperator::Gt
            | BinaryOperator::GtEq
    )
}

fn ensure_binary_collation(
    operator: &BinaryOperator,
    left: &BoundExpr,
    right: &BoundExpr,
) -> Result<(), BindError> {
    if is_collation_sensitive_binary(operator) {
        ensure_comparison_collation(&operator.to_string(), left, right)?;
    }
    Ok(())
}

/// Whether two columns' collations leave no winner: one character set, two
/// collations, neither of them the binary one that would take precedence.
fn collations_tie(left: &str, right: &str) -> bool {
    let charset = |collation: &str| {
        let lower = collation.to_ascii_lowercase();
        let charset = lower.split('_').next().unwrap_or_default();
        if charset == "utf8" {
            "utf8mb3"
        } else {
            charset
        }
        .to_owned()
    };
    let binary = |collation: &str| collation.to_ascii_lowercase().ends_with("_bin");
    !left.eq_ignore_ascii_case(right)
        && charset(left) == charset(right)
        && !binary(left)
        && !binary(right)
}

/// A comparison of two texts needs one collation for both. Two operands
/// whose collations tie - neither is binary, neither is written with
/// `COLLATE` over the other - are `MySQL`'s "illegal mix of collations",
/// reported as it reports it.
pub(super) fn ensure_comparison_collation(
    operation: &str,
    left: &BoundExpr,
    right: &BoundExpr,
) -> Result<(), BindError> {
    let Err(error) = ensure_supported_text_collation(&[left, right]) else {
        return Ok(());
    };
    // One operand's collation and how firmly it holds it.
    let side = |expression: &BoundExpr| {
        let mut explicit = Vec::new();
        expression.collect_explicit_collations(&mut explicit);
        explicit.sort_unstable();
        explicit.dedup();
        match explicit.as_slice() {
            [only] => return Some((only.clone(), "EXPLICIT")),
            [] => {}
            _ => return None,
        }
        let mut sources = Vec::new();
        expression.collect_source_collations(&mut sources);
        sources.sort_unstable();
        sources.dedup();
        match sources.as_slice() {
            [only] => Some((only.clone(), "IMPLICIT")),
            _ => None,
        }
    };
    match (side(left), side(right)) {
        // Two written collations always tie; two columns' tie when
        // neither names a winner. A collation this engine does not
        // compare under is a different refusal, and keeps its own text.
        (Some((left, left_level)), Some((right, right_level)))
            if left_level == right_level
                && (left_level == "EXPLICIT" && !left.eq_ignore_ascii_case(&right)
                    || collations_tie(&left, &right)) =>
        {
            Err(BindError::IllegalCollationMix {
                message: format!(
                    "Illegal mix of collations ({left},{left_level}) and \
                     ({right},{right_level}) for operation '{operation}'"
                ),
                pair: true,
            })
        }
        _ => Err(error),
    }
}

fn is_exact_decimal_comparison(op: BinaryOp, left: &BoundExpr, right: &BoundExpr) -> bool {
    matches!(
        op,
        BinaryOp::Equal
            | BinaryOp::NotEqual
            | BinaryOp::Less
            | BinaryOp::LessOrEqual
            | BinaryOp::Greater
            | BinaryOp::GreaterOrEqual
    ) && (matches!(left.data_type, Some(DataType::Decimal { .. }))
        || matches!(right.data_type, Some(DataType::Decimal { .. })))
        && left.data_type.and_then(exact_numeric_digits).is_some()
        && right.data_type.and_then(exact_numeric_digits).is_some()
}

fn bind_exact_decimal_comparison(
    op: BinaryOp,
    mut left: BoundExpr,
    mut right: BoundExpr,
) -> BoundExpr {
    let (left_scale, left_integer) =
        exact_numeric_digits(left.data_type.expect("typed")).expect("exact numeric comparison");
    let (right_scale, right_integer) =
        exact_numeric_digits(right.data_type.expect("typed")).expect("exact numeric comparison");
    let scale = left_scale.max(right_scale);
    let precision = left_integer.max(right_integer).saturating_add(scale);
    // Past the widest DECIMAL no common type holds both sides - DECIMAL(38,0)
    // against DECIMAL(20,3) needs 41 digits - so such a pair compares by value
    // below instead of through a cast that overflows.
    if matches!(op, BinaryOp::Equal | BinaryOp::NotEqual) && precision <= MAX_DECIMAL_PRECISION {
        // Keep equality as a binary predicate so the physical planner can
        // still extract equi-join keys. Casting both sides to one scale also
        // gives the text-backed DECIMAL carrier one canonical hash key.
        let unified = DataType::Decimal { precision, scale };
        wrap_in_cast(&mut left, unified);
        wrap_in_cast(&mut right, unified);
        return BoundExpr {
            nullable: left.nullable || right.nullable,
            data_type: Some(DataType::Boolean),
            kind: BoundExprKind::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            },
        };
    }
    BoundExpr {
        nullable: left.nullable || right.nullable,
        data_type: Some(DataType::Boolean),
        kind: BoundExprKind::Scalar {
            function: ScalarFunction::DecimalComparison { op },
            args: vec![left, right],
        },
    }
}

/// Moves correlated `IN`/`EXISTS` conjuncts out of INNER join ON conditions
/// and into the WHERE clause, returning `None` when there is nothing to move.
///
/// Only subquery conjuncts move, and only from an INNER join: the rewrite is
/// there to reach the decorrelation rules, not to reorganise predicates in
/// general. A conjunct is left alone when it is the ON condition's only one,
/// because an ON that says nothing needs a literal this rewrite would have to
/// invent, and a join whose whole condition is a membership test carries no
/// join key to preserve anyway.
///
/// A FROM item holding a RIGHT join moves nothing: [`rewrite_right_joins`]
/// turns the joins before it into the right input of a LEFT join, so a
/// predicate hoisted out of one of them would filter rows that join left-
/// extended to NULL - dropping a right row that has no match at all, and
/// dropping rather than null-extending one whose match fails the subquery.
fn hoist_inner_join_subqueries(select: &Select) -> Option<Select> {
    let movable = |expr: &Expr| matches!(expr, Expr::Exists { .. } | Expr::InSubquery { .. });
    let mut moved: Vec<Expr> = Vec::new();
    let mut from = select.from.clone();
    for item in &mut from {
        if item.joins.iter().any(|join| {
            matches!(
                join.join_operator,
                JoinOperator::Right(_) | JoinOperator::RightOuter(_)
            )
        }) {
            continue;
        }
        for join in &mut item.joins {
            let Ok((BoundJoinKind::Inner, JoinConstraint::On(condition))) =
                bind_join_operator(&join.join_operator)
            else {
                continue;
            };
            let conjuncts = split_and_conjuncts(condition);
            if conjuncts.len() < 2 || !conjuncts.iter().any(|conjunct| movable(conjunct)) {
                continue;
            }
            let (move_out, keep): (Vec<&Expr>, Vec<&Expr>) = conjuncts
                .into_iter()
                .partition(|conjunct| movable(conjunct));
            let Some(kept) = and_all(&keep) else {
                continue;
            };
            moved.extend(move_out.into_iter().cloned());
            let constraint = JoinConstraint::On(kept);
            join.join_operator = match &join.join_operator {
                JoinOperator::Join(_) => JoinOperator::Join(constraint),
                JoinOperator::Inner(_) => JoinOperator::Inner(constraint),
                JoinOperator::StraightJoin(_) => JoinOperator::StraightJoin(constraint),
                JoinOperator::CrossJoin(_) => JoinOperator::CrossJoin(constraint),
                // bind_join_operator returned Inner, so no other spelling reaches here.
                other => other.clone(),
            };
        }
    }
    if moved.is_empty() {
        return None;
    }
    let mut rewritten = select.clone();
    rewritten.from = from;
    rewritten.selection = crate::join_all(rewritten.selection.into_iter().chain(moved), &and_ast);
    Some(rewritten)
}

/// The refusal for a subquery in an outer join's ON that needs the join's
/// left side and is not a shape the right input can be widened to answer.
fn outer_join_refusal(subquery: &Query) -> BindError {
    BindError::UnsupportedSubquery(format!(
        "a subquery in an outer join's ON condition correlated to the join's left side: {subquery}"
    ))
}

/// Whether grouping by `inner` makes the sets of rows that a comparison
/// with `outer` holds equal: two values it keeps apart are never both equal
/// to one value of `outer`, and two it puts together are never told apart.
///
/// The pairs named here compare in the domain the inner column is grouped
/// in. Any other compares after a conversion - text with a number, a
/// number of many digits as a double,
/// bytes with a number - which can hold equal what grouping keeps apart.
fn distinct_when_compared(inner: &BoundExpr, outer: &BoundExpr) -> bool {
    let (Some(inner_type), Some(outer_type)) = (inner.data_type, outer.data_type) else {
        return false;
    };
    let exact = |data_type: DataType| {
        matches!(
            data_type,
            DataType::Boolean
                | DataType::Int8
                | DataType::Int16
                | DataType::Int32
                | DataType::Int64
                | DataType::UInt8
                | DataType::UInt16
                | DataType::UInt32
                | DataType::UInt64
                | DataType::Decimal { .. }
        )
    };
    let moment =
        |data_type: DataType| matches!(data_type, DataType::Date32 | DataType::DateTime64 { .. });
    match (inner_type, outer_type) {
        (DataType::Time64 { .. }, DataType::Time64 { .. })
        | (DataType::Utf8, DataType::Utf8)
        | (DataType::Year, DataType::Year)
        | (DataType::Float32, DataType::Float32)
        | (DataType::Float64, DataType::Float64)
        | (DataType::Binary, DataType::Binary) => true,
        (inner, outer) => (exact(inner) && exact(outer)) || (moment(inner) && moment(outer)),
    }
}

/// The most tables one FROM may join, as in `MySQL`.
const MAX_JOINED_TABLES: usize = 61;

/// The tables `from` joins, those of joins in parentheses included.
fn tables_joined(from: &[TableWithJoins]) -> usize {
    let mut count = 0;
    let mut rest = from.iter().collect::<Vec<_>>();
    while let Some(joined) = rest.pop() {
        for factor in
            std::iter::once(&joined.relation).chain(joined.joins.iter().map(|join| &join.relation))
        {
            if let TableFactor::NestedJoin {
                table_with_joins, ..
            } = factor
            {
                rest.push(table_with_joins);
            } else {
                count += 1;
            }
        }
    }
    count
}

/// `left AND right`.
fn and_ast(left: Expr, right: Expr) -> Expr {
    Expr::BinaryOp {
        left: Box::new(left),
        op: BinaryOperator::And,
        right: Box::new(right),
    }
}

/// ANDs a non-empty conjunct list back into one expression.
fn and_all(conjuncts: &[&Expr]) -> Option<Expr> {
    crate::join_all(
        conjuncts.iter().map(|conjunct| (*conjunct).clone()),
        &and_ast,
    )
}

/// Top-level AND conjuncts of a predicate expression.
fn split_and_conjuncts(expr: &Expr) -> Vec<&Expr> {
    match expr {
        Expr::BinaryOp {
            left,
            op: BinaryOperator::And,
            right,
        } => {
            let mut conjuncts = split_and_conjuncts(left);
            conjuncts.extend(split_and_conjuncts(right));
            conjuncts
        }
        Expr::Nested(inner) => split_and_conjuncts(inner),
        other => vec![other],
    }
}

/// Distinct (database, table) pairs referenced by a bound expression.
/// Whether a bound conjunct is an equality spanning exactly the inner
/// relation and the outer scope (a decorrelation join key).
fn is_correlation_equality(expr: &BoundExpr, inner_key: &RelationKey) -> bool {
    // Any comparison spanning the two scopes decorrelates: an equality
    // becomes a hash-join key, anything else rides the join's residual or
    // the nested loop. NULL comparisons filter the pair in the join exactly
    // as they filter the inner row in MySQL's subquery, for semi and anti
    // alike. A null-safe equality spans the scopes the same way.
    let (left, right) = match &expr.kind {
        BoundExprKind::Binary {
            op:
                BinaryOp::Equal
                | BinaryOp::NotEqual
                | BinaryOp::Less
                | BinaryOp::LessOrEqual
                | BinaryOp::Greater
                | BinaryOp::GreaterOrEqual,
            left,
            right,
        } => (left.as_ref(), right.as_ref()),
        _ => match null_safe_operands(expr) {
            Some(operands) => operands,
            None => return false,
        },
    };
    let inner = |side: &BoundExpr| expr_tables(side).iter().all(|key| key == inner_key);
    let outer = |side: &BoundExpr| expr_tables(side).iter().all(|key| key != inner_key);
    ((inner(left) && outer(right)) || (inner(right) && outer(left)))
        && !expr_tables(left).is_empty()
        && !expr_tables(right).is_empty()
}

/// The operands of `l <=> r`, which binds as
/// `COALESCE((l IS NULL AND r IS NULL) OR l = r, FALSE)`.
fn null_safe_operands(expr: &BoundExpr) -> Option<(&BoundExpr, &BoundExpr)> {
    let BoundExprKind::Scalar {
        function: ScalarFunction::Coalesce,
        args,
    } = &expr.kind
    else {
        return None;
    };
    let [either, fallback] = args.as_slice() else {
        return None;
    };
    if !matches!(fallback.kind, BoundExprKind::Literal(Value::Boolean(false))) {
        return None;
    }
    let BoundExprKind::Binary {
        op: BinaryOp::Or,
        left: both_null,
        ..
    } = &either.kind
    else {
        return None;
    };
    let BoundExprKind::Binary {
        op: BinaryOp::And,
        left,
        right,
    } = &both_null.kind
    else {
        return None;
    };
    match (&left.kind, &right.kind) {
        (
            BoundExprKind::IsNull {
                expr: left,
                negated: false,
            },
            BoundExprKind::IsNull {
                expr: right,
                negated: false,
            },
        ) => Some((left, right)),
        _ => None,
    }
}

/// One relation instance: its table and the alias it is visible under, so
/// the two sides of a self-join are different relations.
type RelationKey = (
    pintail_catalog::DatabaseId,
    pintail_catalog::TableId,
    String,
);

fn relation_key(table: &BoundTable) -> RelationKey {
    (
        table.database_id,
        table.table_id,
        table.relation_name.to_ascii_lowercase(),
    )
}

/// The join chain a decorrelated subquery joins onto: the last FROM item,
/// unless its condition also reads an earlier comma-separated item. A join
/// sees only its own chain, so those items first become one chain, each
/// later one cross joined onto the first - the same rows a comma join
/// produces - and the subquery joins after all of them.
fn join_chain<'a>(
    from: &'a mut Vec<BoundFrom>,
    condition: Option<&BoundExpr>,
) -> Option<&'a mut BoundFrom> {
    let chain_keys = |source: &BoundFrom| {
        std::iter::once(&source.base)
            .chain(source.joins.iter().map(|join| &join.table))
            .map(relation_key)
            .collect::<Vec<_>>()
    };
    if let Some(condition) = condition
        && let [earlier @ .., _] = from.as_slice()
        && !earlier.is_empty()
    {
        let earlier = earlier.iter().flat_map(chain_keys).collect::<Vec<_>>();
        if expr_tables(condition)
            .iter()
            .any(|key| earlier.contains(key))
        {
            let mut items = std::mem::take(from).into_iter();
            let mut merged = items.next()?;
            for item in items {
                merged.joins.push(BoundJoin {
                    scalar_aggregate: false,
                    kind: BoundJoinKind::Cross,
                    table: item.base,
                    condition: None,
                });
                merged.joins.extend(item.joins);
            }
            from.push(merged);
        }
    }
    from.last_mut()
}

/// Boolean conjunction of two bound predicates.
fn and_bound(left: BoundExpr, right: BoundExpr) -> BoundExpr {
    BoundExpr {
        data_type: Some(DataType::Boolean),
        nullable: left.nullable || right.nullable,
        kind: BoundExprKind::Binary {
            op: BinaryOp::And,
            left: Box::new(left),
            right: Box::new(right),
        },
    }
}

fn expr_tables(expr: &BoundExpr) -> Vec<RelationKey> {
    fn walk(expr: &BoundExpr, out: &mut Vec<RelationKey>) {
        match &expr.kind {
            BoundExprKind::Column(column) => {
                let key = (
                    column.database_id,
                    column.table_id,
                    column.relation_name.to_ascii_lowercase(),
                );
                if !out.contains(&key) {
                    out.push(key);
                }
            }
            BoundExprKind::PreparedIn { expr, .. }
            | BoundExprKind::Unary { expr, .. }
            | BoundExprKind::IsNull { expr, .. } => {
                walk(expr, out);
            }
            BoundExprKind::Binary { left, right, .. } => {
                walk(left, out);
                walk(right, out);
            }
            BoundExprKind::Scalar { args, .. } => {
                for argument in args {
                    walk(argument, out);
                }
            }
            BoundExprKind::InSubquery { expr, .. } => walk(expr, out),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(expr, &mut out);
    out
}

/// `MOD(a, b)` is the `%` operator spelled as a function.
fn bind_modulo(mut args: Vec<BoundExpr>) -> BoundExpr {
    let right = args.pop().expect("two arguments");
    let left = args.pop().expect("two arguments");
    let data_type = arithmetic_type(BinaryOp::Modulo, left.data_type, right.data_type);
    BoundExpr {
        nullable: true,
        data_type,
        kind: BoundExprKind::Binary {
            op: BinaryOp::Modulo,
            left: Box::new(left),
            right: Box::new(right),
        },
    }
}

fn bind_is_null(
    expr: &Expr,
    negated: bool,
    tables: &[BoundTable],
    aggregates: &mut Option<&mut Vec<BoundAggregate>>,
    windows: &mut Option<&mut Vec<BoundWindow>>,
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<BoundExpr, BindError> {
    let expr = bind_expr_inner(expr, tables, aggregates, windows, subqueries)?;
    if row::non_null_equality(&expr) {
        return Ok(BoundExpr {
            kind: BoundExprKind::Literal(Value::Boolean(negated)),
            data_type: Some(DataType::Boolean),
            nullable: false,
        });
    }
    Ok(BoundExpr {
        kind: BoundExprKind::IsNull {
            expr: Box::new(expr),
            negated,
        },
        data_type: Some(DataType::Boolean),
        nullable: false,
    })
}

/// Hides a semi or anti join's inner table from the outer query's
/// unqualified names once its join condition is bound. The table was joined
/// only to decide which outer rows survive; in SQL its columns are not in the
/// outer query's scope, and leaving them visible made an outer column the
/// inner table shares - `id` - ambiguous.
/// Moves every reference to one relation - `relation` over the table
/// `identity` - onto the name `renamed`. False where the walk cannot see
/// every column, as inside a nested subquery, so the caller keeps the
/// dependent path rather than leave a reference behind.
fn rename_relation(
    expr: &mut BoundExpr,
    identity: (pintail_catalog::DatabaseId, pintail_catalog::TableId),
    relation: &str,
    renamed: &str,
) -> bool {
    match &mut expr.kind {
        BoundExprKind::Column(column) => {
            if column.relation_name.eq_ignore_ascii_case(relation)
                && (column.database_id, column.table_id) == identity
            {
                renamed.clone_into(&mut column.relation_name);
            }
            true
        }
        BoundExprKind::Unary { expr, .. } | BoundExprKind::IsNull { expr, .. } => {
            rename_relation(expr, identity, relation, renamed)
        }
        BoundExprKind::Binary { left, right, .. } => {
            rename_relation(left, identity, relation, renamed)
                && rename_relation(right, identity, relation, renamed)
        }
        BoundExprKind::Scalar { args, .. } => args
            .iter_mut()
            .all(|argument| rename_relation(argument, identity, relation, renamed)),
        BoundExprKind::Literal(_)
        | BoundExprKind::GroupKey(_)
        | BoundExprKind::Aggregate(_)
        | BoundExprKind::Window(_) => true,
        _ => false,
    }
}

fn shadow_joined_table(tables: &mut [BoundTable]) {
    if let Some(table) = tables.last_mut() {
        for column in &mut table.columns {
            column.using_shadowed = true;
        }
    }
}

/// A comparison of two row constructors as `MySQL` defines it: equality is
/// every pair equal, inequality any pair unequal, and an ordering is decided
/// by the first pair that differs. Written as the equivalent AND/OR tree, so
/// three-valued NULL logic comes out exactly as it does pair by pair.
fn row_comparison(
    lefts: &[Expr],
    operator: &BinaryOperator,
    rights: &[Expr],
) -> Result<Expr, BindError> {
    if lefts.is_empty() || lefts.len() != rights.len() {
        return Err(BindError::UnsupportedExpression(format!(
            "operand should contain {} column(s)",
            lefts.len()
        )));
    }
    let pair = |index: usize, op: BinaryOperator| {
        Expr::Nested(Box::new(Expr::BinaryOp {
            left: Box::new(lefts[index].clone()),
            op,
            right: Box::new(rights[index].clone()),
        }))
    };
    let join = |left: Expr, op: BinaryOperator, right: Expr| {
        Expr::Nested(Box::new(Expr::BinaryOp {
            left: Box::new(left),
            op,
            right: Box::new(right),
        }))
    };
    let last = lefts.len() - 1;
    Ok(match operator {
        BinaryOperator::Eq | BinaryOperator::NotEq => {
            let connective = if *operator == BinaryOperator::Eq {
                BinaryOperator::And
            } else {
                BinaryOperator::Or
            };
            crate::join_all(
                (0..lefts.len()).map(|index| pair(index, operator.clone())),
                &|left, right| join(left, connective.clone(), right),
            )
            .expect("a row has columns")
        }
        _ => {
            let strict = if matches!(operator, BinaryOperator::Lt | BinaryOperator::LtEq) {
                BinaryOperator::Lt
            } else {
                BinaryOperator::Gt
            };
            row::decided_in_order(
                (0..last)
                    .map(|index| (pair(index, strict.clone()), pair(index, BinaryOperator::Eq)))
                    .collect(),
                pair(last, operator.clone()),
            )
        }
    })
}

/// Derived-table alias and column name of a quantified comparison's
/// subquery once it is read for its count and extremes.
const QUANTIFIED_TABLE: &str = "__quantified";
const QUANTIFIED_VALUE: &str = "__value";
const QUANTIFIED_OPERAND: &str = "__operand";

/// Puts the operand and the subquery of a quantified comparison into the
/// template [`bind_quantified`] writes for it.
struct QuantifiedParts<'a> {
    operand: &'a Expr,
    values: &'a Query,
}

impl sqlparser::ast::VisitorMut for QuantifiedParts<'_> {
    type Break = ();

    // After its children, so nothing put in is looked at again.
    fn post_visit_expr(&mut self, expr: &mut Expr) -> std::ops::ControlFlow<()> {
        if matches!(expr, Expr::Identifier(name) if name.value == QUANTIFIED_OPERAND) {
            *expr = Expr::Nested(Box::new(self.operand.clone()));
        }
        std::ops::ControlFlow::Continue(())
    }

    fn post_visit_table_factor(&mut self, factor: &mut TableFactor) -> std::ops::ControlFlow<()> {
        if let TableFactor::Derived {
            subquery,
            alias: Some(alias),
            ..
        } = factor
            && alias.name.value == QUANTIFIED_TABLE
        {
            **subquery = self.values.clone();
        }
        std::ops::ControlFlow::Continue(())
    }
}

/// `x op ANY (subquery)` and `x op ALL (subquery)`.
///
/// `= ANY` is `IN` and `<> ALL` is `NOT IN`, which bind as themselves. The
/// rest are answered from four facts about the subquery - its row count,
/// how many values are not NULL, and its lowest and highest value - which
/// is exactly what the quantified comparison needs under three-valued
/// logic: `x > ALL` holds when x exceeds the highest value, fails when it
/// does not, and is unknown when it exceeds every value but some are NULL;
/// `x > ANY` holds when x exceeds the lowest value and is unknown rather
/// than false when NULLs remain. An empty subquery makes ALL true and ANY
/// false whatever x is.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)] // one rewrite table, clearer unsplit
fn bind_quantified(
    left: &Expr,
    operator: &BinaryOperator,
    right: &Expr,
    all: bool,
    tables: &[BoundTable],
    aggregates: &mut Option<&mut Vec<BoundAggregate>>,
    windows: &mut Option<&mut Vec<BoundWindow>>,
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<BoundExpr, BindError> {
    let unsupported = || {
        BindError::UnsupportedExpression(format!(
            "{left} {operator} {}{right}",
            if all { "ALL" } else { "ANY" }
        ))
    };
    let Expr::Subquery(query) = right else {
        return Err(unsupported());
    };
    if matches!(
        (operator, all),
        (BinaryOperator::Eq, false) | (BinaryOperator::NotEq, true)
    ) {
        let membership = Expr::InSubquery {
            expr: Box::new(left.clone()),
            subquery: query.clone(),
            negated: all,
        };
        return bind_expr_inner(&membership, tables, aggregates, windows, subqueries);
    }
    // The extremes are taken in the comparison's domain: against a number,
    // text values compare as numbers, and the lexical MAX of '2' and '10' is
    // not the numeric one. Adding zero reads text as a number and leaves an
    // exact number exact.
    let numeric_left =
        bind_expr_inner(left, tables, &mut None, &mut None, subqueries).is_ok_and(|bound| {
            matches!(
                bound.data_type,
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
        });
    let symbol = match operator {
        BinaryOperator::Lt => "<",
        BinaryOperator::LtEq => "<=",
        BinaryOperator::Gt => ">",
        BinaryOperator::GtEq => ">=",
        BinaryOperator::Eq => "=",
        BinaryOperator::NotEq => "<>",
        _ => return Err(unsupported()),
    };
    let mut values = (**query).clone();
    if !name_quantified_value(values.body.as_mut(), numeric_left) {
        return Err(unsupported());
    }
    // The operand and the subquery go in as syntax trees below. Written out
    // and read again they would lose a literal's backslashes, the precedence
    // of `!`, and the order `DIV` was read in.
    let source = format!("FROM (SELECT 1) AS {QUANTIFIED_TABLE}");
    let value = format!("{QUANTIFIED_TABLE}.{QUANTIFIED_VALUE}");
    let x = QUANTIFIED_OPERAND;
    let count = format!("(SELECT COUNT(*) {source})");
    let present = format!("(SELECT COUNT({value}) {source})");
    let lowest = format!("(SELECT MIN({value}) {source})");
    let highest = format!("(SELECT MAX({value}) {source})");
    let sql = match (all, operator) {
        (true, BinaryOperator::Lt | BinaryOperator::LtEq) => format!(
            "CASE WHEN {count} = 0 THEN TRUE WHEN {x} IS NULL THEN NULL \
             WHEN NOT ({x} {symbol} {lowest}) THEN FALSE \
             WHEN {present} < {count} THEN NULL ELSE TRUE END"
        ),
        (true, BinaryOperator::Gt | BinaryOperator::GtEq) => format!(
            "CASE WHEN {count} = 0 THEN TRUE WHEN {x} IS NULL THEN NULL \
             WHEN NOT ({x} {symbol} {highest}) THEN FALSE \
             WHEN {present} < {count} THEN NULL ELSE TRUE END"
        ),
        (true, BinaryOperator::Eq) => format!(
            "CASE WHEN {count} = 0 THEN TRUE WHEN {x} IS NULL THEN NULL \
             WHEN {x} <> {lowest} OR {x} <> {highest} THEN FALSE \
             WHEN {present} < {count} THEN NULL ELSE TRUE END"
        ),
        (false, BinaryOperator::Lt | BinaryOperator::LtEq) => format!(
            "CASE WHEN {count} = 0 THEN FALSE WHEN {x} {symbol} {highest} THEN TRUE \
             WHEN {x} IS NULL OR {present} < {count} THEN NULL ELSE FALSE END"
        ),
        (false, BinaryOperator::Gt | BinaryOperator::GtEq) => format!(
            "CASE WHEN {count} = 0 THEN FALSE WHEN {x} {symbol} {lowest} THEN TRUE \
             WHEN {x} IS NULL OR {present} < {count} THEN NULL ELSE FALSE END"
        ),
        (false, BinaryOperator::NotEq) => format!(
            "CASE WHEN {count} = 0 THEN FALSE \
             WHEN {x} <> {lowest} OR {x} <> {highest} THEN TRUE \
             WHEN {x} IS NULL OR {present} < {count} THEN NULL ELSE FALSE END"
        ),
        _ => return Err(unsupported()),
    };
    let mut rewritten = crate::parse_expression(&sql).map_err(|_| unsupported())?;
    let _ = sqlparser::ast::VisitMut::visit(
        &mut rewritten,
        &mut QuantifiedParts {
            operand: left,
            values: &values,
        },
    );
    // A subquery correlated to the outer row cannot be read as a derived
    // table; that shape stays unsupported rather than reporting a column
    // the user never wrote.
    bind_expr_inner(&rewritten, tables, aggregates, windows, subqueries).map_err(|_| unsupported())
}

/// Names the one column of a quantified subquery [`QUANTIFIED_VALUE`], read as
/// a number when the comparison is numeric. Every branch of a set operation
/// is named alike, so `x > ALL (SELECT .. UNION ALL SELECT ..)` reads the
/// combined rows. False for a shape that is not one projected column.
fn name_quantified_value(body: &mut SetExpr, numeric: bool) -> bool {
    match body {
        SetExpr::Select(select) => {
            let [
                SelectItem::UnnamedExpr(projected)
                | SelectItem::ExprWithAlias {
                    expr: projected, ..
                },
            ] = select.projection.as_slice()
            else {
                return false;
            };
            let value_expr = if numeric {
                Expr::BinaryOp {
                    left: Box::new(Expr::Nested(Box::new(projected.clone()))),
                    op: BinaryOperator::Plus,
                    right: Box::new(Expr::Value(SqlValue::Number("0".to_owned(), false).into())),
                }
            } else {
                projected.clone()
            };
            select.projection = vec![SelectItem::ExprWithAlias {
                expr: value_expr,
                alias: Ident::new(QUANTIFIED_VALUE),
            }];
            true
        }
        SetExpr::SetOperation { left, right, .. } => {
            name_quantified_value(left, numeric) && name_quantified_value(right, numeric)
        }
        SetExpr::Query(query) => name_quantified_value(query.body.as_mut(), numeric),
        _ => false,
    }
}

/// `x IS [NOT] TRUE` and `x IS [NOT] FALSE`: the `MySQL` truth tests, which are
/// never NULL - a NULL operand is neither true nor false. `x IS TRUE` answers
/// as `IF(x, TRUE, FALSE)`; `x IS FALSE` asks the same of `NOT x`, so zero is
/// false and NULL is not; the negated forms swap the branches.
fn bind_truth_test(
    expr: &Expr,
    tests_false: bool,
    negated: bool,
    tables: &[BoundTable],
    aggregates: &mut Option<&mut Vec<BoundAggregate>>,
    windows: &mut Option<&mut Vec<BoundWindow>>,
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<BoundExpr, BindError> {
    let operand = json_truth(choice_as_number(bind_expr_inner(
        expr, tables, aggregates, windows, subqueries,
    )?));
    if !is_truth_value(operand.data_type) {
        return Err(BindError::InvalidUnaryType {
            operation: if tests_false { "IS FALSE" } else { "IS TRUE" }.to_owned(),
            actual: operand.data_type,
        });
    }
    let condition = if tests_false {
        BoundExpr {
            nullable: operand.nullable,
            data_type: Some(DataType::Boolean),
            kind: BoundExprKind::Unary {
                op: UnaryOp::Not,
                expr: Box::new(operand),
            },
        }
    } else {
        operand
    };
    let literal = |value: bool| BoundExpr {
        nullable: false,
        data_type: Some(DataType::Boolean),
        kind: BoundExprKind::Literal(Value::Boolean(value)),
    };
    function::bind_scalar(
        ScalarFunction::If,
        vec![condition, literal(!negated), literal(negated)],
    )
}

#[allow(clippy::too_many_lines)] // one aggregate-shape table, clearer unsplit
fn bind_aggregate(
    function: &Function,
    tables: &[BoundTable],
    aggregates: &mut Option<&mut Vec<BoundAggregate>>,
    // Aggregate arguments never see a window scope (MySQL rejects
    // SUM(ROW_NUMBER() OVER ...)); the parameter exists for call-site
    // uniformity.
    _windows: &mut Option<&mut Vec<BoundWindow>>,
    subqueries: Option<&SubqueryResolver<'_>>,
) -> Result<BoundExpr, BindError> {
    if function.uses_odbc_syntax
        || !matches!(function.parameters, FunctionArguments::None)
        || function.filter.is_some()
        || function.null_treatment.is_some()
        || function.over.is_some()
        || !function.within_group.is_empty()
    {
        return Err(BindError::UnsupportedAggregate(function.to_string()));
    }
    let name = object_name_parts(&function.name)?;
    let [_] = name.as_slice() else {
        return Err(BindError::UnsupportedAggregate(function.to_string()));
    };
    let aggregate_function = aggregate_function_name(function)
        .ok_or_else(|| BindError::UnsupportedExpression(function.to_string()))?;
    let FunctionArguments::List(arguments) = &function.args else {
        return Err(BindError::UnsupportedAggregate(function.to_string()));
    };
    // JSON_OBJECTAGG is the one aggregate taking a pair. Rather than widen
    // BoundAggregate to carry two expressions — which would ripple through
    // spill, the two-pass lanes and merging — the pair becomes a single
    // JSON_OBJECT(k, v) per row, reusing its key coercion and escaping. The
    // aggregate then merges those one-member objects.
    let valid_arity = match aggregate_function {
        AggregateFunction::JsonObjectAgg => arguments.args.len() == 2,
        AggregateFunction::GroupConcat => !arguments.args.is_empty(),
        AggregateFunction::Count
            if arguments.duplicate_treatment == Some(DuplicateTreatment::Distinct) =>
        {
            !arguments.args.is_empty()
        }
        _ => arguments.args.len() == 1,
    };
    if !valid_arity {
        return Err(BindError::UnsupportedAggregate(function.to_string()));
    }
    // GROUP_CONCAT owns SEPARATOR and an aggregate-local ORDER BY; every
    // other aggregate rejects clauses.
    let mut separator = None;
    let mut order_within = Vec::new();
    for clause in &arguments.clauses {
        if aggregate_function != AggregateFunction::GroupConcat {
            return Err(BindError::UnsupportedAggregate(function.to_string()));
        }
        match clause {
            sqlparser::ast::FunctionArgumentClause::Separator(value) => {
                let sqlparser::ast::ValueWithSpan {
                    value: SqlValue::SingleQuotedString(text),
                    ..
                } = value
                else {
                    return Err(BindError::UnsupportedAggregate(function.to_string()));
                };
                separator = Some(text.clone());
            }
            sqlparser::ast::FunctionArgumentClause::OrderBy(keys) => {
                for key in keys {
                    let expression = if let Expr::Value(value) = &key.expr
                        && let SqlValue::Number(number, _) = &value.value
                        && !number.contains(['.', 'e', 'E'])
                    {
                        let index = number
                            .parse::<usize>()
                            .ok()
                            .and_then(|position| position.checked_sub(1))
                            .ok_or_else(|| BindError::InvalidOrderBy(key.expr.to_string()))?;
                        let Some(FunctionArg::Unnamed(FunctionArgExpr::Expr(expression))) =
                            arguments.args.get(index)
                        else {
                            return Err(BindError::InvalidOrderBy(key.expr.to_string()));
                        };
                        expression
                    } else {
                        &key.expr
                    };
                    let bound = bind_expr(expression, tables, subqueries)?;
                    // MySQL sorts JSON here by a key of its own that is not
                    // the comparison ladder (integers before any other
                    // number, whatever their values); refusing beats
                    // answering in a different order.
                    if bound.data_type == Some(DataType::Json) {
                        return Err(BindError::UnsupportedAggregate(format!(
                            "{function}: ORDER BY over JSON is not supported"
                        )));
                    }
                    ensure_supported_text_collation(&[&bound])?;
                    order_within.push((bound, key.options.asc.unwrap_or(true)));
                }
            }
            _ => return Err(BindError::UnsupportedAggregate(function.to_string())),
        }
    }
    let distinct = match arguments.duplicate_treatment {
        Some(DuplicateTreatment::Distinct) => true,
        None | Some(DuplicateTreatment::All) => false,
    };
    // DISTINCT emits values in argument order when no explicit ordering
    // overrides it. Keep the original types as keys, so numbers sort as
    // numbers even though the aggregate renders them as text.
    if aggregate_function == AggregateFunction::GroupConcat && distinct && order_within.is_empty() {
        for argument in &arguments.args {
            let FunctionArg::Unnamed(FunctionArgExpr::Expr(expression)) = argument else {
                return Err(BindError::UnsupportedAggregate(function.to_string()));
            };
            let bound = bind_expr(expression, tables, subqueries)?;
            ensure_supported_text_collation(&[&bound])?;
            order_within.push((bound, true));
        }
    }
    // MySQL's grammar has no JSON_ARRAYAGG(DISTINCT ...).
    if distinct && aggregate_function == AggregateFunction::JsonArrayAgg {
        return Err(BindError::UnsupportedAggregate(function.to_string()));
    }
    let expr = if aggregate_function == AggregateFunction::JsonObjectAgg {
        let mut pair = Vec::with_capacity(2);
        for argument in &arguments.args {
            let FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)) = argument else {
                return Err(BindError::UnsupportedAggregate(function.to_string()));
            };
            pair.push(bind_expr(expr, tables, subqueries)?);
        }
        if let Some(value) = pair.pop() {
            pair.push(function::json_member_value(value)?);
        }
        Some(bind_scalar(ScalarFunction::JsonObject, pair)?)
    } else if aggregate_function == AggregateFunction::Count && distinct && arguments.args.len() > 1
    {
        let mut values = Vec::with_capacity(arguments.args.len());
        for argument in &arguments.args {
            let FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)) = argument else {
                return Err(BindError::UnsupportedAggregate(function.to_string()));
            };
            // Each TIMESTAMP component counts by its instant, as a single
            // one does, unless the mode copies it by its wall clock.
            let value = bind_expr(expr, tables, subqueries)?;
            let value = if crate::session_parse_mode().copies_temporals_by_reading() {
                value
            } else {
                value.instant_key()
            };
            values.push(calendar_copy::copied(value, tables, false));
        }
        // COUNT(DISTINCT a,b,...) ignores a row when ANY component is NULL.
        // A canonical JSON array is an unambiguous composite key; the normal
        // DISTINCT set still applies MySQL text collation to its carrier.
        let mut null_condition = Vec::with_capacity(values.len());
        for value in &values {
            let is_null = BoundExpr {
                kind: BoundExprKind::IsNull {
                    expr: Box::new(value.clone()),
                    negated: false,
                },
                data_type: Some(DataType::Boolean),
                nullable: false,
            };
            null_condition.push(is_null);
        }
        let null_condition = crate::join_all(null_condition, &|left, right| BoundExpr {
            kind: BoundExprKind::Binary {
                op: BinaryOp::Or,
                left: Box::new(left),
                right: Box::new(right),
            },
            data_type: Some(DataType::Boolean),
            nullable: false,
        });
        let tuple = bind_scalar(ScalarFunction::JsonArray, values)?;
        let tuple_or_null = bind_scalar(
            ScalarFunction::If,
            vec![
                null_condition.expect("multi-expression DISTINCT is nonempty"),
                BoundExpr {
                    kind: BoundExprKind::Literal(Value::Null),
                    data_type: None,
                    nullable: true,
                },
                tuple,
            ],
        )?;
        // The JSON rendering is only an internal collision-free tuple
        // encoding, not a user-visible JSON value requiring JSON equality.
        Some(bind_scalar(
            ScalarFunction::Cast(DataType::Utf8),
            vec![tuple_or_null],
        )?)
    } else if aggregate_function == AggregateFunction::GroupConcat && arguments.args.len() > 1 {
        let mut values = Vec::with_capacity(arguments.args.len());
        for argument in &arguments.args {
            let FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)) = argument else {
                return Err(BindError::UnsupportedAggregate(function.to_string()));
            };
            values.push(bind_expr(expr, tables, subqueries)?);
        }
        Some(bind_scalar(ScalarFunction::Concat, values)?)
    } else {
        match &arguments.args[0] {
            FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)) => {
                Some(bind_expr(expr, tables, subqueries)?)
            }
            FunctionArg::Unnamed(FunctionArgExpr::Wildcard)
                if aggregate_function == AggregateFunction::Count && !distinct =>
            {
                None
            }
            _ => return Err(BindError::UnsupportedAggregate(function.to_string())),
        }
    };
    if (distinct
        || matches!(
            aggregate_function,
            AggregateFunction::Minimum | AggregateFunction::Maximum
        ))
        && let Some(expression) = &expr
    {
        ensure_supported_text_collation(&[expression])?;
    }
    let expr = if aggregate_function == AggregateFunction::GroupConcat {
        expr.map(function::float_string_argument)
    } else if distinct
        && matches!(
            aggregate_function,
            AggregateFunction::Sum | AggregateFunction::Average
        )
        && expr.as_ref().is_some_and(chooses_as_text)
    {
        // Duplicates are removed from the values the choice ANSWERS, and
        // it answers text: an ENUM or SET branch is its label there and a
        // TIME its `hh:mm:ss`, each then read as the number that text
        // starts with. Without DISTINCT the branch itself is asked for
        // its number, which is what `numeric_aggregate_input` arranges.
        expr.map(|value| match value.data_type {
            Some(DataType::Utf8) => cast_to(plain_text(value), DataType::Float64),
            // Bytes are read as the number they spell.
            Some(DataType::Binary) => cast_to(value, DataType::Float64),
            // A date or a time: the whole number its text starts with.
            _ => cast_to(
                cast_to(cast_to(value, DataType::Utf8), DataType::Float64),
                DataType::Int64,
            ),
        })
    } else {
        numeric_aggregate_input(aggregate_function, expr)
    };
    // SUM(DISTINCT) and AVG(DISTINCT) over text add each distinct NUMBER
    // once: `'1'`, `'1.0'` and `'01'` are one value to them, where
    // COUNT(DISTINCT) counts three strings. The text is read as the DOUBLE
    // it sums as before the duplicates are removed.
    let expr = if distinct
        && matches!(
            aggregate_function,
            AggregateFunction::Sum | AggregateFunction::Average
        ) {
        expr.map(|value| {
            if value.data_type == Some(DataType::Utf8) {
                cast_to(value, DataType::Float64)
            } else {
                value
            }
        })
    } else {
        expr
    };
    let expr = bit_aggregate_input(aggregate_function, expr, arguments.args.first());
    let (data_type, nullable) = aggregate_result_type(aggregate_function, expr.as_ref())?;
    let charset = expr
        .as_ref()
        .filter(|expr| expr.data_type == Some(DataType::Utf8))
        .map_or_else(
            crate::session_character_set,
            crate::text_charset::character_set,
        );
    let aggregate = BoundAggregate {
        output_column: None,
        declared: true,
        function: aggregate_function,
        expr,
        distinct,
        data_type,
        nullable,
        separator,
        order_within,
    };
    let aggregate_list = aggregates
        .as_deref_mut()
        .ok_or_else(|| BindError::UnsupportedExpression(function.to_string()))?;
    let index = aggregate_list
        .iter()
        .position(|existing| {
            let mut candidate = existing.clone();
            candidate.output_column = None;
            candidate == aggregate
        })
        .unwrap_or_else(|| {
            let index = aggregate_list.len();
            aggregate_list.push(aggregate);
            index
        });
    let result = BoundExpr {
        kind: BoundExprKind::Aggregate(index),
        data_type,
        nullable,
    };
    // A written ANY_VALUE over an ENUM is a string in `MySQL`; the column
    // a grouped query reads without one keeps its declaration.
    let label = aggregate_list[index].function == AggregateFunction::AnyValue
        && aggregate_list[index]
            .expr
            .as_ref()
            .is_some_and(is_declared_column);
    Ok(crate::text_charset::annotate(
        if label { plain_text(result) } else { result },
        charset,
    ))
}

fn aggregate_function_name(function: &Function) -> Option<AggregateFunction> {
    let parts = object_name_parts(&function.name).ok()?;
    let [name] = parts.as_slice() else {
        return None;
    };
    match name.to_ascii_uppercase().as_str() {
        "COUNT" => Some(AggregateFunction::Count),
        "SUM" => Some(AggregateFunction::Sum),
        "AVG" => Some(AggregateFunction::Average),
        "MIN" => Some(AggregateFunction::Minimum),
        "MAX" => Some(AggregateFunction::Maximum),
        "GROUP_CONCAT" => Some(AggregateFunction::GroupConcat),
        "JSON_ARRAYAGG" => Some(AggregateFunction::JsonArrayAgg),
        "JSON_OBJECTAGG" => Some(AggregateFunction::JsonObjectAgg),
        "ANY_VALUE" => Some(AggregateFunction::AnyValue),
        // MySQL spells the population forms three ways and the sample form
        // one; VARIANCE and VAR_POP are likewise the same function.
        "STDDEV" | "STD" | "STDDEV_POP" => Some(AggregateFunction::StdDev { sample: false }),
        "STDDEV_SAMP" => Some(AggregateFunction::StdDev { sample: true }),
        "VARIANCE" | "VAR_POP" => Some(AggregateFunction::Variance { sample: false }),
        "VAR_SAMP" => Some(AggregateFunction::Variance { sample: true }),
        "BIT_AND" => Some(AggregateFunction::BitAnd),
        "BIT_OR" => Some(AggregateFunction::BitOr),
        "BIT_XOR" => Some(AggregateFunction::BitXor),
        _ => None,
    }
}

fn unintroduced_bit_literal(mut written: &Expr) -> bool {
    while let Expr::Nested(inner) = written {
        written = inner;
    }
    matches!(written, Expr::Value(value) if matches!(value.value, SqlValue::HexStringLiteral(_) | SqlValue::SingleQuotedByteStringLiteral(_)))
}

/// Whether `written` is a bit literal (`b'101'`, `0b101`), as opposed to a
/// hex literal.
fn bit_literal(mut written: &Expr) -> bool {
    while let Expr::Nested(inner) = written {
        written = inner;
    }
    matches!(written, Expr::Value(value) if matches!(value.value, SqlValue::SingleQuotedByteStringLiteral(_)))
}

/// A bit literal's number as the signed BIGINT its sixty-four bits spell.
/// `DIV` reads the bits unsigned and answers a signed BIGINT, so there a
/// literal with its first bit set stays the unsigned number it was.
fn signed_bit_literal(number: BoundExpr, truncating: bool) -> BoundExpr {
    match number.kind {
        BoundExprKind::Literal(Value::UInt64(bits))
            if !truncating || i64::try_from(bits).is_ok() =>
        {
            BoundExpr {
                kind: BoundExprKind::Literal(Value::Int64(bits.cast_signed())),
                data_type: Some(DataType::Int64),
                nullable: false,
            }
        }
        _ => number,
    }
}

/// A hex or bit literal as the DOUBLE its bytes spell; anything else as it
/// came.
pub(super) fn bit_literal_double(expr: BoundExpr) -> BoundExpr {
    let BoundExprKind::Literal(Value::Binary(bytes)) = &expr.kind else {
        return expr;
    };
    #[allow(clippy::cast_precision_loss)] // a DOUBLE is what `MySQL` reads here
    let number = bit_literal_number(bytes) as f64;
    BoundExpr {
        kind: BoundExprKind::Literal(Value::float64(number)),
        data_type: Some(DataType::Float64),
        nullable: false,
    }
}

fn bit_literal_number(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .try_fold(0_u64, |number, byte| {
            number.checked_mul(256)?.checked_add(u64::from(*byte))
        })
        .unwrap_or(0)
}

fn numeric_bit_input(expr: BoundExpr, written: &Expr) -> Result<BoundExpr, BindError> {
    if unintroduced_bit_literal(written)
        && let BoundExprKind::Literal(Value::Binary(bytes)) = &expr.kind
    {
        let number = bit_literal_number(bytes);
        return Ok(BoundExpr {
            kind: BoundExprKind::Literal(Value::UInt64(number)),
            data_type: Some(DataType::UInt64),
            nullable: false,
        });
    }
    let expr = choice_as_number(expr);
    // A fractional operand reaches a bit operation through the signed
    // integer it rounds to, so one past the signed range is the largest
    // signed value and never the unsigned number it spells.
    let expr = if matches!(
        expr.data_type,
        Some(DataType::Decimal { .. } | DataType::Float32 | DataType::Float64)
    ) {
        bind_scalar(ScalarFunction::Cast(DataType::Int64), vec![expr])?
    } else {
        expr
    };
    bind_scalar(ScalarFunction::Cast(DataType::UInt64), vec![expr])
}

fn bind_bit_operator(
    left: BoundExpr,
    right: BoundExpr,
    operator: &BinaryOperator,
    written_left: &Expr,
    written_right: &Expr,
) -> Result<BoundExpr, BindError> {
    let op = match operator {
        BinaryOperator::BitwiseAnd => BinaryOp::BitAnd,
        BinaryOperator::BitwiseOr => BinaryOp::BitOr,
        BinaryOperator::BitwiseXor => BinaryOp::BitXor,
        BinaryOperator::PGBitwiseShiftLeft => BinaryOp::ShiftLeft,
        BinaryOperator::PGBitwiseShiftRight => BinaryOp::ShiftRight,
        _ => unreachable!("bit operator dispatch"),
    };
    let shift = matches!(op, BinaryOp::ShiftLeft | BinaryOp::ShiftRight);
    let binary = left.data_type == Some(DataType::Binary)
        && if shift {
            !unintroduced_bit_literal(written_left)
        } else {
            right.data_type == Some(DataType::Binary)
                && !(unintroduced_bit_literal(written_left)
                    && unintroduced_bit_literal(written_right))
        };
    let left = if binary {
        left
    } else {
        numeric_bit_input(left, written_left)?
    };
    let right = if binary && !shift {
        right
    } else {
        numeric_bit_input(right, written_right)?
    };
    Ok(BoundExpr {
        nullable: left.nullable || right.nullable,
        data_type: Some(if binary {
            DataType::Binary
        } else {
            DataType::UInt64
        }),
        kind: BoundExprKind::Binary {
            op,
            left: Box::new(left),
            right: Box::new(right),
        },
    })
}

fn bit_aggregate_input(
    function: AggregateFunction,
    expr: Option<BoundExpr>,
    written: Option<&FunctionArg>,
) -> Option<BoundExpr> {
    // JSON_ARRAYAGG collects a truth value as `true` or `false`.
    if function == AggregateFunction::JsonArrayAgg {
        return expr.map(|value| function::json_member_value(value.clone()).unwrap_or(value));
    }
    // The bit aggregates and the sums read an unintroduced literal as the
    // number its bytes spell.
    if !matches!(
        function,
        AggregateFunction::BitAnd
            | AggregateFunction::BitOr
            | AggregateFunction::BitXor
            | AggregateFunction::Sum
            | AggregateFunction::Average
            | AggregateFunction::StdDev { .. }
            | AggregateFunction::Variance { .. }
    ) {
        return expr;
    }
    let Some(FunctionArg::Unnamed(FunctionArgExpr::Expr(written))) = written else {
        return expr;
    };
    if unintroduced_bit_literal(written)
        && let Some(BoundExpr {
            kind: BoundExprKind::Literal(Value::Binary(bytes)),
            ..
        }) = &expr
    {
        // Unintroduced hex/bit literals take the numeric aggregate domain,
        // returning zero on overflow. Explicit binary strings keep bytes.
        let number = bit_literal_number(bytes);
        return Some(BoundExpr {
            kind: BoundExprKind::Literal(Value::UInt64(number)),
            data_type: Some(DataType::UInt64),
            nullable: false,
        });
    }
    expr.map(choice_as_number)
}

/// Whether `expression` is an IF, CASE or NULLIF answering text, bytes, a
/// date or a time, some branch of which reads as another number than its
/// text does: an ENUM or SET column, a date, a time or a BIT value.
fn chooses_as_text(expression: &BoundExpr) -> bool {
    matches!(
        expression.data_type,
        Some(
            DataType::Utf8
                | DataType::Binary
                | DataType::Date32
                | DataType::DateTime64 { .. }
                | DataType::Time64 { .. }
        )
    ) && (chooses_declared(expression) || chooses_own_number(expression))
}

fn numeric_aggregate_input(
    function: AggregateFunction,
    expr: Option<BoundExpr>,
) -> Option<BoundExpr> {
    if matches!(
        function,
        AggregateFunction::Sum
            | AggregateFunction::Average
            | AggregateFunction::StdDev { .. }
            | AggregateFunction::Variance { .. }
    ) {
        expr.map(|value| {
            let value = choice_as_number(value);
            let value = implicit_day_number(&value).unwrap_or(value);
            // A TIME, DATE or DATETIME sums as the number it reads as -
            // HHMMSS, YYYYMMDD, YYYYMMDDHHMMSS and any fraction - and a JSON
            // value as the float its scalar converts to.
            let value = match value.data_type {
                Some(DataType::Date32 | DataType::DateTime64 { .. } | DataType::Time64 { .. }) => {
                    temporal_as_number(value)
                }
                Some(DataType::Json) => cast_to(value, DataType::Float64),
                _ => value,
            };
            if matches!(
                function,
                AggregateFunction::StdDev { .. } | AggregateFunction::Variance { .. }
            ) && matches!(value.data_type, Some(DataType::Decimal { .. }))
            {
                // Statistical moments consume a decimal expression in the
                // approximate domain before its display scale rounds it.
                cast_to(value, DataType::Float64)
            } else {
                value
            }
        })
    } else {
        expr
    }
}

/// Decimal digits of an integer type as a SUM argument, or `None` for a
/// type that does not sum as an integer.
fn summed_integer_digits(data_type: DataType) -> Option<u8> {
    match data_type {
        DataType::Boolean => Some(1),
        DataType::Int8 | DataType::UInt8 => Some(3),
        DataType::Int16 | DataType::UInt16 => Some(5),
        DataType::Int32 | DataType::UInt32 => Some(10),
        DataType::Int64 => Some(19),
        DataType::UInt64 => Some(20),
        DataType::Year => Some(4),
        _ => None,
    }
}

fn aggregate_result_type(
    function: AggregateFunction,
    expr: Option<&BoundExpr>,
) -> Result<(Option<DataType>, bool), BindError> {
    let input_type = expr.and_then(|expr| expr.data_type);
    match function {
        // Signed, as MySQL types it: `COUNT(*) - 10` may be negative.
        AggregateFunction::Count => Ok((Some(DataType::Int64), false)),
        AggregateFunction::Average if is_numeric(input_type) => {
            // MySQL AVG over exact numerics stays exact: DECIMAL widened by
            // div_precision_increment fraction digits. Floats and text keep
            // the double path.
            let exact = input_type.and_then(exact_numeric_digits);
            if let Some((scale, integer_digits)) = exact {
                let result_scale = scale
                    .saturating_add(crate::bound::session_div_precision_increment())
                    .min(MAX_DECIMAL_SCALE);
                Ok((
                    Some(DataType::Decimal {
                        precision: integer_digits
                            .saturating_add(result_scale)
                            .min(MAX_DECIMAL_PRECISION),
                        scale: result_scale,
                    }),
                    true,
                ))
            } else {
                Ok((Some(DataType::Float64), true))
            }
        }
        AggregateFunction::Sum if is_numeric(input_type) => {
            // MySQL SUM over DECIMAL stays DECIMAL at the input's scale with
            // widened precision; emitting Float64 here let display rounding
            // diverge one ulp from MySQL in downstream divisions.
            if let Some(DataType::Decimal { precision, scale }) = input_type {
                return Ok((
                    Some(DataType::Decimal {
                        precision: precision.saturating_add(10).min(MAX_DECIMAL_PRECISION),
                        scale,
                    }),
                    true,
                ));
            }
            // MySQL sums integers into a DECIMAL too: the argument's digits
            // plus 22, scale 0. No total overflows it, and what the sum is
            // then divided or multiplied by follows decimal arithmetic.
            if let Some(digits) = input_type.and_then(summed_integer_digits) {
                return Ok((
                    Some(DataType::Decimal {
                        precision: digits.saturating_add(22).min(MAX_DECIMAL_PRECISION),
                        scale: 0,
                    }),
                    true,
                ));
            }
            let carrier = input_type.map(DataType::storage_type);
            let result = if carrier == Some(DataType::UInt64) {
                DataType::UInt64
            } else if carrier == Some(DataType::Float64)
                || matches!(carrier, Some(DataType::Utf8 | DataType::Binary))
            {
                DataType::Float64
            } else {
                DataType::Int64
            };
            Ok((Some(result), true))
        }
        // JSON compares by the JSON ladder, which the executor applies to
        // a JSON-typed extreme.
        AggregateFunction::Minimum | AggregateFunction::Maximum if is_mysql_scalar(input_type) => {
            Ok((input_type, true))
        }
        AggregateFunction::GroupConcat if is_mysql_scalar(input_type) => {
            Ok((Some(DataType::Utf8), true))
        }
        AggregateFunction::JsonArrayAgg | AggregateFunction::JsonObjectAgg
            if is_mysql_scalar(input_type) =>
        {
            Ok((Some(DataType::Json), true))
        }
        // ANY_VALUE is a passthrough: it returns one of the input's own
        // values, so it keeps the input's type.
        AggregateFunction::AnyValue if is_mysql_scalar(input_type) => Ok((input_type, true)),
        // MySQL returns DOUBLE for both families regardless of input type.
        AggregateFunction::StdDev { .. } | AggregateFunction::Variance { .. }
            if is_numeric(input_type) =>
        {
            Ok((Some(DataType::Float64), true))
        }
        // The bit folds coerce their argument to BIGINT UNSIGNED and return
        // it, including for an empty group where the answer is the fold's
        // identity rather than NULL.
        AggregateFunction::BitAnd | AggregateFunction::BitOr | AggregateFunction::BitXor
            if is_numeric(input_type) =>
        {
            Ok((
                Some(if input_type == Some(DataType::Binary) {
                    DataType::Binary
                } else {
                    DataType::UInt64
                }),
                false,
            ))
        }
        _ => Err(BindError::InvalidAggregateType {
            function,
            actual: input_type,
        }),
    }
}

/// Reads a MIN or MAX over an ENUM or SET column as plain text wherever it
/// stands inside a larger expression; `root` is the expression's own top,
/// which is left as it is.
fn extremes_as_text(expr: &mut BoundExpr, aggregates: &[BoundAggregate], root: bool) {
    match &mut expr.kind {
        BoundExprKind::Aggregate(index) if !root => {
            let extreme = aggregates.get(*index).is_some_and(|aggregate| {
                matches!(
                    aggregate.function,
                    AggregateFunction::Minimum | AggregateFunction::Maximum
                ) && aggregate.expr.as_ref().is_some_and(is_declared_column)
            });
            if extreme {
                *expr = plain_text(expr.clone());
            }
        }
        BoundExprKind::PreparedIn { expr, .. }
        | BoundExprKind::Unary { expr, .. }
        | BoundExprKind::IsNull { expr, .. }
        | BoundExprKind::InSubquery { expr, .. } => extremes_as_text(expr, aggregates, false),
        BoundExprKind::Binary { left, right, .. } => {
            extremes_as_text(left, aggregates, false);
            extremes_as_text(right, aggregates, false);
        }
        BoundExprKind::Scalar { function, args } if *function != ScalarFunction::PlainText => {
            for argument in args {
                extremes_as_text(argument, aggregates, false);
            }
        }
        _ => {}
    }
}

/// Replaces `ANY_VALUE` aggregate references with the argument itself, for
/// the ungrouped case where `MySQL` does not aggregate at all.
fn inline_any_value(expr: &mut BoundExpr, inlined: &[Option<BoundExpr>]) -> Result<(), BindError> {
    if let BoundExprKind::Aggregate(index) = &expr.kind {
        let argument = inlined
            .get(*index)
            .cloned()
            .flatten()
            .ok_or_else(|| BindError::UnsupportedExpression("ANY_VALUE()".to_owned()))?;
        *expr = argument;
        return Ok(());
    }
    match &mut expr.kind {
        BoundExprKind::PreparedIn { expr, .. }
        | BoundExprKind::Unary { expr, .. }
        | BoundExprKind::IsNull { expr, .. }
        | BoundExprKind::InSubquery { expr, .. } => inline_any_value(expr, inlined),
        BoundExprKind::Binary { left, right, .. } => {
            inline_any_value(left, inlined)?;
            inline_any_value(right, inlined)
        }
        BoundExprKind::Scalar { args, .. } => {
            for argument in args {
                inline_any_value(argument, inlined)?;
            }
            Ok(())
        }
        BoundExprKind::Aggregate(_)
        | BoundExprKind::Column(_)
        | BoundExprKind::Window(_)
        | BoundExprKind::ScalarSubquery(_)
        | BoundExprKind::ExistsSubquery { .. }
        | BoundExprKind::Literal(_)
        | BoundExprKind::GroupKey(_) => Ok(()),
    }
}

/// Replaces `OVER w` with the spec `w` names, before binding.
///
/// `MySQL` also allows `OVER (w ORDER BY …)`, which inherits from `w` and
/// extends it. The merge below accepts only legal additive forms: a derived
/// spec cannot replace PARTITION BY, ORDER BY, or a frame already supplied by
/// the base window.
fn merge_named_window(
    mut base: sqlparser::ast::WindowSpec,
    mut extension: sqlparser::ast::WindowSpec,
    name: &Ident,
) -> Result<sqlparser::ast::WindowSpec, BindError> {
    if !extension.partition_by.is_empty()
        || (!base.order_by.is_empty() && !extension.order_by.is_empty())
        // A frame may be used by `OVER w` directly, but MySQL forbids
        // inheriting it into another specification.
        || base.window_frame.is_some()
    {
        return Err(BindError::UnsupportedQueryClause(format!(
            "window {name} is illegally redefined"
        )));
    }
    if base.order_by.is_empty() {
        base.order_by = std::mem::take(&mut extension.order_by);
    }
    base.window_frame = extension.window_frame.take();
    base.window_name = None;
    Ok(base)
}

fn resolve_named_window(
    name: &Ident,
    definitions: &[sqlparser::ast::NamedWindowDefinition],
    before: Option<usize>,
    stack: &mut Vec<String>,
) -> Result<sqlparser::ast::WindowSpec, BindError> {
    use sqlparser::ast::NamedWindowExpr;
    let index = definitions
        .iter()
        .position(|definition| definition.0.value.eq_ignore_ascii_case(&name.value))
        .ok_or_else(|| BindError::UnsupportedQueryClause(format!("unknown window {name}")))?;
    if before.is_some_and(|before| index >= before) {
        return Err(BindError::UnsupportedQueryClause(format!(
            "window {name} is a forward or cyclic reference"
        )));
    }
    let folded = name.value.to_ascii_lowercase();
    if stack.contains(&folded) {
        return Err(BindError::UnsupportedQueryClause(format!(
            "cyclic window definition at {name}"
        )));
    }
    stack.push(folded);
    crate::planning::check();
    let resolved = match &definitions[index].1 {
        NamedWindowExpr::NamedWindow(parent) => {
            resolve_named_window(parent, definitions, Some(index), stack)
        }
        NamedWindowExpr::WindowSpec(spec) => {
            if let Some(parent) = &spec.window_name {
                let base = resolve_named_window(parent, definitions, Some(index), stack)?;
                merge_named_window(base, spec.clone(), parent)
            } else {
                Ok(spec.clone())
            }
        }
    };
    stack.pop();
    resolved
}

fn substitute_named_windows(
    expr: &mut Expr,
    definitions: &[sqlparser::ast::NamedWindowDefinition],
) -> Result<(), BindError> {
    use sqlparser::ast::WindowType;
    match expr {
        Expr::Function(function) => {
            // `OVER w` is its own AST variant, not a spec carrying a name.
            // The spec-with-a-name form is `OVER (w ORDER BY …)`, which
            // inherits and extends; that rejects below.
            let named = match &function.over {
                Some(WindowType::NamedWindow(name)) => Some(name.clone()),
                Some(WindowType::WindowSpec(spec)) => spec.window_name.clone(),
                None => None,
            };
            if let Some(name) = named {
                let extension = match &function.over {
                    Some(WindowType::WindowSpec(spec)) => Some(spec.clone()),
                    _ => None,
                };
                let resolved = resolve_named_window(&name, definitions, None, &mut Vec::new())?;
                let merged = match extension {
                    Some(extension) => merge_named_window(resolved, extension, &name)?,
                    None => resolved,
                };
                function.over = Some(WindowType::WindowSpec(merged));
            }
            // The walk must continue into the arguments: the binder recurses
            // into them, so an OVER w nested inside COALESCE(...) would
            // otherwise reach binding unresolved.
            if let FunctionArguments::List(arguments) = &mut function.args {
                for argument in &mut arguments.args {
                    if let FunctionArg::Unnamed(FunctionArgExpr::Expr(inner))
                    | FunctionArg::Named {
                        arg: FunctionArgExpr::Expr(inner),
                        ..
                    } = argument
                    {
                        substitute_named_windows(inner, definitions)?;
                    }
                }
            }
            Ok(())
        }
        Expr::UnaryOp { expr, .. } | Expr::Nested(expr) | Expr::Cast { expr, .. } => {
            substitute_named_windows(expr, definitions)
        }
        Expr::Case {
            operand,
            conditions,
            else_result,
            ..
        } => {
            if let Some(operand) = operand {
                substitute_named_windows(operand, definitions)?;
            }
            for arm in conditions {
                substitute_named_windows(&mut arm.condition, definitions)?;
                substitute_named_windows(&mut arm.result, definitions)?;
            }
            if let Some(otherwise) = else_result {
                substitute_named_windows(otherwise, definitions)?;
            }
            Ok(())
        }
        Expr::BinaryOp { left, right, .. } => {
            substitute_named_windows(left, definitions)?;
            substitute_named_windows(right, definitions)
        }
        _ => Ok(()),
    }
}

fn window_frame_offset_expr(edge: &sqlparser::ast::WindowFrameBound) -> Option<&Expr> {
    use sqlparser::ast::WindowFrameBound as Edge;
    match edge {
        Edge::Preceding(Some(expr)) | Edge::Following(Some(expr)) => Some(expr.as_ref()),
        _ => None,
    }
}

#[allow(clippy::too_many_lines)]
fn bind_window_frame(
    spec: &sqlparser::ast::WindowSpec,
    function: &Function,
    order_by: &[BoundWindowOrderKey],
) -> Result<Option<BoundWindowFrame>, BindError> {
    let Some(frame) = &spec.window_frame else {
        return Ok(None);
    };
    let unsupported = || BindError::UnsupportedQueryClause(format!("window frame on {function}"));
    // MySQL supports ROWS and RANGE but rejects GROUPS. A bounded RANGE must
    // have exactly one numeric ORDER BY expression; its offsets are applied
    // to that key's values during execution rather than treated as row counts.
    let range = match frame.units {
        sqlparser::ast::WindowFrameUnits::Rows => false,
        sqlparser::ast::WindowFrameUnits::Range => true,
        sqlparser::ast::WindowFrameUnits::Groups => return Err(unsupported()),
    };
    let offsets = [
        window_frame_offset_expr(&frame.start_bound),
        frame.end_bound.as_ref().and_then(window_frame_offset_expr),
    ];
    if range && offsets.iter().any(Option::is_some) {
        let [order] = order_by else {
            return Err(unsupported());
        };
        let valid = |expr: &Expr| match expr {
            // A TIME key takes the clock units alone.
            Expr::Interval(interval) => match order.expr.data_type {
                Some(DataType::Date32 | DataType::DateTime64 { .. }) => true,
                Some(DataType::Time64 { .. }) => matches!(
                    interval.leading_field,
                    Some(DateTimeField::Hour | DateTimeField::Minute | DateTimeField::Second)
                ),
                _ => false,
            },
            Expr::Value(_) => matches!(
                order.expr.data_type,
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
                        | DataType::Float32
                        | DataType::Float64
                        | DataType::Decimal { .. }
                        | DataType::Year
                )
            ),
            _ => false,
        };
        if offsets.into_iter().flatten().any(|expr| !valid(expr)) {
            return Err(unsupported());
        }
    }
    let bound = |edge: &sqlparser::ast::WindowFrameBound, preceding_side: bool| {
        use sqlparser::ast::WindowFrameBound as Edge;
        let offset = |value: &Option<Box<Expr>>| -> Result<BoundFrameOffset, BindError> {
            let Some(expr) = value else {
                return Err(unsupported());
            };
            match expr.as_ref() {
                Expr::Value(value) => match &value.value {
                    sqlparser::ast::Value::Number(text, _) => {
                        if range {
                            let scale = text
                                .split_once('.')
                                .map_or(0, |(_, fraction)| fraction.len());
                            let scale = u8::try_from(scale).map_err(|_| unsupported())?;
                            let units = pintail_types::parse_decimal_scaled(text, scale)
                                .filter(|units| *units >= 0)
                                .ok_or_else(unsupported)?;
                            Ok(BoundFrameOffset::Numeric { units, scale })
                        } else {
                            Ok(BoundFrameOffset::Rows(
                                text.parse::<u64>().map_err(|_| unsupported())?,
                            ))
                        }
                    }
                    _ => Err(unsupported()),
                },
                Expr::Interval(interval)
                    if range
                        && interval.leading_precision.is_none()
                        && interval.last_field.is_none()
                        && interval.fractional_seconds_precision.is_none() =>
                {
                    let value = match interval.value.as_ref() {
                        Expr::Value(value) => match &value.value {
                            sqlparser::ast::Value::Number(text, _)
                            | sqlparser::ast::Value::SingleQuotedString(text) => {
                                text.parse::<u64>().map_err(|_| unsupported())?
                            }
                            _ => return Err(unsupported()),
                        },
                        _ => return Err(unsupported()),
                    };
                    let unit = match interval.leading_field {
                        Some(DateTimeField::Year) => IntervalUnit::Year,
                        Some(DateTimeField::Month) => IntervalUnit::Month,
                        Some(DateTimeField::Day) => IntervalUnit::Day,
                        Some(DateTimeField::Hour) => IntervalUnit::Hour,
                        Some(DateTimeField::Minute) => IntervalUnit::Minute,
                        Some(DateTimeField::Second) => IntervalUnit::Second,
                        _ => return Err(unsupported()),
                    };
                    Ok(BoundFrameOffset::Interval { value, unit })
                }
                _ => Err(unsupported()),
            }
        };
        match edge {
            Edge::CurrentRow => Ok(BoundFrameBound::CurrentRow),
            Edge::Preceding(None) if preceding_side => Ok(BoundFrameBound::UnboundedPreceding),
            Edge::Preceding(None) => Err(unsupported()),
            Edge::Preceding(value) => Ok(BoundFrameBound::Preceding(offset(value)?)),
            Edge::Following(None) if preceding_side => Err(unsupported()),
            Edge::Following(None) => Ok(BoundFrameBound::UnboundedFollowing),
            Edge::Following(value) => Ok(BoundFrameBound::Following(offset(value)?)),
        }
    };
    let start = bound(&frame.start_bound, true)?;
    // The shorthand `ROWS <n> PRECEDING` means `... AND CURRENT ROW`.
    let end = match &frame.end_bound {
        None => BoundFrameBound::CurrentRow,
        Some(edge) => bound(edge, false)?,
    };
    // MySQL refuses a frame whose start is a later KIND of bound than its
    // end (`CURRENT ROW AND 1 PRECEDING`). Two bounds on one side written
    // the wrong way round (`1 PRECEDING AND 2 PRECEDING`) it accepts: the
    // frame is empty for every row, so a count is 0 and a value NULL.
    let rank = |edge: BoundFrameBound| match edge {
        BoundFrameBound::UnboundedPreceding => 0_u8,
        BoundFrameBound::Preceding(_) => 1,
        BoundFrameBound::CurrentRow => 2,
        BoundFrameBound::Following(_) => 3,
        BoundFrameBound::UnboundedFollowing => 4,
    };
    if rank(start) > rank(end) {
        return Err(BindError::UnsupportedQueryClause(format!(
            "window frame start follows its end on {function}"
        )));
    }
    Ok(Some(BoundWindowFrame { range, start, end }))
}

/// Grouped variable reads retain input values before result assignments execute.
/// Joined grouping also materializes assignments that depend only on input rows.
fn materialize_group_variables(
    expr: &mut BoundExpr,
    aggregates: &mut Vec<BoundAggregate>,
    assignments: bool,
    reads: bool,
) {
    fn reads_input(expr: &BoundExpr) -> bool {
        match &expr.kind {
            BoundExprKind::Literal(_) | BoundExprKind::Column(_) => true,
            BoundExprKind::Scalar { args, .. } => args.iter().all(reads_input),
            BoundExprKind::Unary { expr, .. } | BoundExprKind::IsNull { expr, .. } => {
                reads_input(expr)
            }
            BoundExprKind::Binary { left, right, .. } => reads_input(left) && reads_input(right),
            _ => false,
        }
    }
    if (reads
        && matches!(
            expr.kind,
            BoundExprKind::Scalar {
                function: ScalarFunction::UserVariableRead,
                ..
            }
        ))
        || (assignments
            && matches!(
                expr.kind,
                BoundExprKind::Scalar {
                    function: ScalarFunction::UserVariableAssign,
                    ..
                }
            )
            && reads_input(expr))
    {
        let index = aggregates.len();
        aggregates.push(BoundAggregate {
            output_column: None,
            declared: false,
            function: AggregateFunction::AnyValue,
            data_type: expr.data_type,
            expr: Some(expr.clone()),
            distinct: false,
            nullable: true,
            separator: None,
            order_within: Vec::new(),
        });
        expr.kind = BoundExprKind::Aggregate(index);
        expr.nullable = true;
        return;
    }
    match &mut expr.kind {
        BoundExprKind::Scalar { args, .. } => {
            for argument in args {
                materialize_group_variables(argument, aggregates, assignments, reads);
            }
        }
        BoundExprKind::Unary { expr, .. } | BoundExprKind::IsNull { expr, .. } => {
            materialize_group_variables(expr, aggregates, assignments, reads);
        }
        BoundExprKind::Binary { left, right, .. } => {
            materialize_group_variables(left, aggregates, assignments, reads);
            materialize_group_variables(right, aggregates, assignments, reads);
        }
        _ => {}
    }
}

fn rewrite_group_references(
    expr: &mut BoundExpr,
    group_by: &[BoundExpr],
    determined: &dependency::DeterminedColumns,
    aggregates: &mut Vec<BoundAggregate>,
) -> Result<(), BindError> {
    if let Some(index) = group_by.iter().position(|group| group == expr) {
        expr.kind = BoundExprKind::GroupKey(index);
        return Ok(());
    }
    // A column of an outer query is one value for the whole of this one: it
    // needs no grouping, and it is there when there is no row to read.
    if matches!(&expr.kind, BoundExprKind::Column(column) if column.outer) {
        return Ok(());
    }
    // A column the grouping keys determine holds one value per group, which
    // is what ANY_VALUE reads. Permissive grouping also reads a representative
    // value through this aggregate. Adding it to the grouping keys instead would
    // be wrong for the outer-join case: a group whose join matched for some
    // rows and not others would split in two and the counts alongside it
    // would split with it, where MySQL returns one row.
    if let BoundExprKind::Column(column) = &expr.kind
        && !column.relation_name.starts_with(SCALAR_TABLE_PREFIX)
        && (determined.contains(column) || crate::session_parse_mode().permissive_grouping)
        && is_mysql_scalar(expr.data_type)
    {
        let argument = expr.clone();
        let index = aggregates
            .iter()
            .position(|aggregate| {
                aggregate.function == AggregateFunction::AnyValue
                    && !aggregate.declared
                    && !aggregate.distinct
                    && aggregate.expr.as_ref() == Some(&argument)
            })
            .unwrap_or_else(|| {
                aggregates.push(BoundAggregate {
                    output_column: None,
                    declared: false,
                    function: AggregateFunction::AnyValue,
                    data_type: argument.data_type,
                    expr: Some(argument),
                    distinct: false,
                    nullable: true,
                    separator: None,
                    order_within: Vec::new(),
                });
                aggregates.len() - 1
            });
        // Already offset: the arm below shifts the aggregates it finds in
        // the tree past the group keys, and this one is written after that
        // shift would have applied.
        expr.kind = BoundExprKind::Aggregate(group_by.len().saturating_add(index));
        expr.nullable = true;
        return Ok(());
    }
    match &mut expr.kind {
        // A correlated scalar subquery is decorrelated into a derived join
        // whose table and value column are synthesised names. Reporting one
        // of those names asks the author to edit something they never wrote
        // and cannot see - a user received
        // "column __scalar_2.__scalar_value is neither grouped nor
        // aggregated" and correctly observed that nothing in their query
        // could be changed in response. Name the construct instead.
        BoundExprKind::Column(column) if column.relation_name.starts_with(SCALAR_TABLE_PREFIX) => {
            Err(BindError::UngroupedSubquery)
        }
        // Without a GROUP BY the statement mixes an aggregate with a bare
        // column, which is its own error (1140); with one, the column is
        // missing from the grouping (1055).
        BoundExprKind::Column(column) => {
            let name = format!("{}.{}", column.relation_name, column.name);
            Err(if group_by.is_empty() {
                BindError::UngroupedWithoutGroupBy(name)
            } else {
                BindError::UngroupedColumn(name)
            })
        }
        BoundExprKind::PreparedIn { expr, .. }
        | BoundExprKind::Unary { expr, .. }
        | BoundExprKind::IsNull { expr, .. }
        | BoundExprKind::InSubquery { expr, .. } => {
            rewrite_group_references(expr, group_by, determined, aggregates)
        }
        BoundExprKind::Binary { left, right, .. } => {
            rewrite_group_references(left, group_by, determined, aggregates)?;
            rewrite_group_references(right, group_by, determined, aggregates)
        }
        BoundExprKind::Scalar { args, .. } => {
            for argument in args {
                rewrite_group_references(argument, group_by, determined, aggregates)?;
            }
            Ok(())
        }
        BoundExprKind::Aggregate(index) => {
            *index = index.saturating_add(group_by.len());
            Ok(())
        }
        // Window references resolve above the aggregation; the window's own
        // internals are rewritten separately by the caller.
        BoundExprKind::Window(_)
        | BoundExprKind::ScalarSubquery(_)
        | BoundExprKind::ExistsSubquery { .. }
        | BoundExprKind::Literal(_)
        | BoundExprKind::GroupKey(_) => Ok(()),
    }
}

/// Fraction digits and integer digits an exact numeric type contributes to
/// decimal result-type inference. `None` for types that are not exact
/// numerics (floats, text, temporal).
fn exact_numeric_digits(data_type: DataType) -> Option<(u8, u8)> {
    match data_type {
        DataType::Decimal { precision, scale } => Some((scale, precision.saturating_sub(scale))),
        DataType::Boolean
        | DataType::Int8
        | DataType::Int16
        | DataType::Int32
        | DataType::Int64
        | DataType::UInt8
        | DataType::UInt16
        | DataType::UInt32
        | DataType::UInt64 => Some((0, 20)),
        DataType::Year => Some((0, 4)),
        _ => None,
    }
}

/// Aggregate output column of a decorrelated scalar-subquery derived table.
const SCALAR_VALUE_COLUMN: &str = "__scalar_value";

/// Prefix of the derived table a decorrelated scalar subquery becomes.
const SCALAR_TABLE_PREFIX: &str = "__scalar_";

/// Prefix of the DISTINCT pair table an outer join's right input is widened
/// by, so a correlated `IN` or `EXISTS` in its ON condition reads as join
/// equalities (`widen_outer_join_right`).
const WIDENED_PAIRS_PREFIX: &str = "__widened_pairs_";

/// What a decorrelated scalar subquery correlates on, by physical identity.
struct ScalarCorrelation {
    /// The derived table the subquery became.
    alias: String,
    /// `(table, column)` of each correlation key's outer side.
    outer: Vec<(pintail_catalog::TableId, u32)>,
    /// Whether every key resolved to a plain column. A key that did not is
    /// not provably functionally determined, so the whole subquery is left
    /// to the ordinary refusal.
    complete: bool,
}

/// Everything one FROM clause contributes to binding: the join structure,
/// the resolution scope, and the unqualified-`*` expansion order.
struct BoundFromScope {
    from: Vec<BoundFrom>,
    tables: Vec<BoundTable>,
    wildcard_order: Vec<BoundColumn>,
}

/// One join operand plus the individual relations and wildcard layout that a
/// parenthesized join group continues to expose to its containing query.
struct BoundJoinRelation {
    table: BoundTable,
    tables: Vec<BoundTable>,
    wildcard_order: Vec<BoundColumn>,
}

fn expression_scope(local: &[BoundTable], outer: &[BoundTable]) -> Vec<BoundTable> {
    let mut visible = Vec::with_capacity(local.len().saturating_add(outer.len()));
    visible.extend_from_slice(local);
    visible.extend_from_slice(outer);
    visible
}

/// Pintail v1 decimal bounds (`DataType::is_valid`).
const MAX_DECIMAL_SCALE: u8 = 30;
const MAX_DECIMAL_PRECISION: u8 = 65;

fn division_result_type(left: DataType, right: DataType) -> Option<DataType> {
    let (left_scale, left_integer) = exact_numeric_digits(left)?;
    let (right_scale, _) = exact_numeric_digits(right)?;
    // MySQL: result scale is dividend scale + increment; the integer part
    // can grow by the divisor's scale (dividing by a small fraction).
    let scale = left_scale
        .saturating_add(crate::bound::session_div_precision_increment())
        .min(MAX_DECIMAL_SCALE);
    let precision = left_integer
        .saturating_add(right_scale)
        .saturating_add(scale)
        .min(MAX_DECIMAL_PRECISION);
    Some(DataType::Decimal { precision, scale })
}

fn arithmetic_type(
    op: BinaryOp,
    left: Option<DataType>,
    right: Option<DataType>,
) -> Option<DataType> {
    let (Some(left), Some(right)) = (left, right) else {
        return None;
    };
    // Arithmetic over exact numerics with a DECIMAL operand follows MySQL
    // decimal semantics and evaluates exactly on scaled units. Integer-only
    // expressions keep their integer fast paths untouched.
    if op == BinaryOp::Divide
        && let Some(result) = division_result_type(left, right)
    {
        return Some(result);
    }
    if matches!(
        op,
        BinaryOp::Add | BinaryOp::Subtract | BinaryOp::Multiply | BinaryOp::Modulo
    ) && (matches!(left, DataType::Decimal { .. }) || matches!(right, DataType::Decimal { .. }))
        && let (Some((left_scale, left_integer)), Some((right_scale, right_integer))) =
            (exact_numeric_digits(left), exact_numeric_digits(right))
    {
        let (scale, integer_digits) = if op == BinaryOp::Multiply {
            (
                left_scale
                    .saturating_add(right_scale)
                    .min(MAX_DECIMAL_SCALE),
                left_integer.saturating_add(right_integer),
            )
        } else if op == BinaryOp::Modulo {
            (left_scale.max(right_scale), left_integer.min(right_integer))
        } else {
            (
                left_scale.max(right_scale),
                left_integer.max(right_integer).saturating_add(1),
            )
        };
        return Some(DataType::Decimal {
            precision: integer_digits
                .saturating_add(scale)
                .min(MAX_DECIMAL_PRECISION),
            scale,
        });
    }
    // DIV answers a BIGINT whatever its operands: the quotient is taken in
    // their own domain and then cut toward zero, so 1.2e19 DIV 2 is exact
    // and 7.5 DIV 2.5 is 3, not 7 DIV 2. It is an UNSIGNED bigint when
    // either operand is unsigned - signed, the top half of the unsigned
    // range has nowhere to land and answers became overflow errors.
    if op == BinaryOp::IntegerDivide
        && [left, right].iter().any(|operand| {
            matches!(
                operand,
                DataType::Float64
                    | DataType::Float32
                    | DataType::Decimal { .. }
                    | DataType::Utf8
                    | DataType::Binary
            )
        })
    {
        let unsigned = [left, right].iter().any(|operand| {
            matches!(
                operand,
                DataType::UInt8 | DataType::UInt16 | DataType::UInt32 | DataType::UInt64
            )
        });
        return Some(if unsigned {
            DataType::UInt64
        } else {
            DataType::Int64
        });
    }
    if op == BinaryOp::Divide
        || left == DataType::Float64
        || right == DataType::Float64
        || matches!(
            left,
            DataType::Utf8 | DataType::Binary | DataType::Decimal { .. } | DataType::Float32
        )
        || matches!(
            right,
            DataType::Utf8 | DataType::Binary | DataType::Decimal { .. } | DataType::Float32
        )
    {
        Some(DataType::Float64)
    } else if op == BinaryOp::Modulo && left != DataType::UInt64 {
        // A remainder is as signed as its dividend, whatever divides it:
        // -255 % CAST(7 AS UNSIGNED) is -3.
        Some(DataType::Int64)
    } else if left == DataType::UInt64 || right == DataType::UInt64 {
        // Either BIGINT UNSIGNED operand makes the whole result unsigned,
        // as in MySQL: CAST(-3 AS UNSIGNED) + 0 answers the wrapped value,
        // and an out-of-range intermediate errors rather than going signed.
        Some(DataType::UInt64)
    } else {
        Some(DataType::Int64)
    }
}

/// `MySQL` compares two JSON documents by its JSON type ladder, not as
/// text. The binder turns such a comparison into a byte comparison of
/// order-preserving `JsonSortKey` keys, so every downstream consumer -
/// filters, IN, BETWEEN, constant folding, join keys - inherits the ladder
/// without a JSON-aware branch of its own. Only fires when BOTH sides are
/// JSON: mixed JSON/scalar comparison follows a different (coercion) rule
/// and stays rejected.
/// The recursive-CTE dedup runs its own fixpoint machinery, which has no
/// per-key collation slot yet - JSON dedup there stays rejected.
fn has_json_projection(query: &BoundQuery) -> bool {
    query
        .projection
        .iter()
        .any(|item| item.expr.data_type == Some(DataType::Json))
}

/// Whether `expr` is a column `MySQL` stores a JSON constant into before
/// comparing (see `ScalarFunction::JsonColumnCompare`), for the shapes
/// measured against `MySQL` 8.4 exactly as written here - each one held by
/// the JSON truth sweep with its variants. This is the one question `=`,
/// `IN`, BETWEEN and NULLIF ask; any other shape takes rc4's path for that
/// operator, so it can be wrong only where rc4 was (recorded in
/// `docs/limitations.md`). The measured shapes:
///
/// - a table's own BIGINT, BIGINT UNSIGNED or YEAR column, and a
///   `JSON_TABLE` BIGINT column;
/// - through a derived table or CTE `MySQL` merges, a column it selects;
/// - a recursive CTE's column widened to BIGINT;
/// - a set operation's BIGINT column when one branch is such a column on
///   its own and no branch is an integer of the other sign; not under
///   ROLLUP, which is one grouped query in `MySQL`;
/// - in a table `MySQL` materializes, a BIGINT or YEAR column read from a
///   table, or from a merged derived table's `bigint_column + literal`; an
///   integer aggregate or window; a user variable typed BIGINT;
///   `bigint_column + - * literal`; an integer literal of nine digits or
///   more.
fn converting_field(expr: &BoundExpr, tables: &[BoundTable]) -> bool {
    let BoundExprKind::Column(column) = &expr.kind else {
        return false;
    };
    stored_column(column, tables)
}

/// The item a derived column selects, with the query it comes from.
fn selected_item<'a>(
    column: &BoundColumn,
    tables: &'a [BoundTable],
) -> Option<(&'a BoundTable, &'a BoundQuery, &'a BoundExpr)> {
    let table = tables.iter().find(|table| {
        table.table_id == column.table_id && table.relation_name == column.relation_name
    })?;
    crate::planning::check();
    let query = table.input.as_deref()?;
    let selected = usize::try_from(column.column_id)
        .ok()
        .and_then(|id| id.checked_sub(1))
        .and_then(|index| query.projection.get(index))?;
    Some((table, query, &selected.expr))
}

fn materializes(table: &BoundTable, query: &BoundQuery) -> bool {
    table.lateral
        || query.tables.is_empty()
        || !query.union_all.is_empty()
        || !query.set_ops.is_empty()
        || query.recursive.is_some()
        || query.distinct
        || !query.group_by.is_empty()
        || !query.aggregates.is_empty()
        || !query.windows.is_empty()
        || query.limit.is_some()
        || query.having.is_some()
}

fn wide(data_type: Option<DataType>) -> bool {
    matches!(
        data_type,
        Some(DataType::Int64 | DataType::UInt64 | DataType::Year)
    )
}

/// A table's own BIGINT or YEAR column, read directly.
fn base_wide_column(expr: &BoundExpr) -> bool {
    matches!(&expr.kind, BoundExprKind::Column(column)
        if column.database_id != pintail_catalog::DatabaseId::new(u64::MAX)
            && wide(Some(column.data_type)))
}

/// A table's own BIGINT column, read directly: arithmetic on it stays
/// BIGINT (on a YEAR it is a narrower integer).
fn base_bigint_column(expr: &BoundExpr) -> bool {
    base_wide_column(expr) && matches!(expr.data_type, Some(DataType::Int64 | DataType::UInt64))
}

/// Whether an integer aggregate is BIGINT in `MySQL`: not `ANY_VALUE` (an
/// ordinary function there, as wide as its argument), and not `MIN` or
/// `MAX` of a column that is narrower (a grouping column, a narrower
/// table column or derived column).
fn bigint_aggregate(aggregate: &BoundAggregate, query: &BoundQuery) -> bool {
    match aggregate.function {
        AggregateFunction::AnyValue => false,
        AggregateFunction::Minimum | AggregateFunction::Maximum => aggregate
            .expr
            .as_ref()
            .is_none_or(|expr| bigint_source(expr, query)),
        _ => true,
    }
}

/// The aggregate a bound query numbers after its grouping keys.
fn aggregate_of(query: &BoundQuery, index: usize) -> Option<&BoundAggregate> {
    index
        .checked_sub(query.group_by.len())
        .and_then(|index| query.aggregates.get(index))
}

/// Whether a value `query` selects is BIGINT in `MySQL` by where it comes
/// from: a column only when it is a stored BIGINT, a grouping key as the
/// expression it groups, an aggregate as above; an integer expression or
/// literal is (measured).
fn bigint_source(expr: &BoundExpr, query: &BoundQuery) -> bool {
    match &uncast(expr).kind {
        BoundExprKind::Column(column) => {
            matches!(column.data_type, DataType::Int64 | DataType::UInt64)
                && stored_column(column, &query.tables)
        }
        BoundExprKind::GroupKey(index) => query
            .group_by
            .get(*index)
            .is_some_and(|key| bigint_source(key, query)),
        BoundExprKind::Aggregate(index) => {
            aggregate_of(query, *index).is_some_and(|aggregate| bigint_aggregate(aggregate, query))
        }
        BoundExprKind::Window(_) => false,
        _ => true,
    }
}

/// An expression without the casts a set operation wraps its branches in.
fn uncast(expr: &BoundExpr) -> &BoundExpr {
    match &expr.kind {
        BoundExprKind::Scalar {
            function: ScalarFunction::Cast(_),
            args,
        } if args.len() == 1 => uncast(&args[0]),
        _ => expr,
    }
}

/// A set operation built by the ROLLUP rewrite.
fn rollup_union(query: &BoundQuery) -> bool {
    query
        .projection
        .iter()
        .any(|item| item.name.starts_with("<rollup-"))
}

fn stored_column(column: &BoundColumn, tables: &[BoundTable]) -> bool {
    crate::planning::check();
    if column.database_id != pintail_catalog::DatabaseId::new(u64::MAX) {
        return wide(Some(column.data_type));
    }
    let Some(table) = tables.iter().find(|table| {
        table.table_id == column.table_id && table.relation_name == column.relation_name
    }) else {
        return false;
    };
    if table.json_table.is_some() || table.input.is_none() {
        // `JSON_TABLE`, or a recursive CTE's working table.
        return matches!(column.data_type, DataType::Int64 | DataType::UInt64);
    }
    let Some((table, query, item)) = selected_item(column, tables) else {
        return false;
    };
    if !materializes(table, query) {
        return match &item.kind {
            BoundExprKind::Column(inner) => stored_column(inner, &query.tables),
            _ => false,
        };
    }
    if query.recursive.is_some() {
        // Measured: a recursive CTE's column is widened to BIGINT.
        return match &item.kind {
            BoundExprKind::Literal(Value::Null) => false,
            _ => wide(Some(column.data_type)),
        };
    }
    if !query.union_all.is_empty() || !query.set_ops.is_empty() {
        return set_operation_column(column, query);
    }
    match &item.kind {
        BoundExprKind::Column(inner) => {
            base_wide_column(item)
                || selected_item(inner, &query.tables).is_some_and(
                    |(inner_table, inner_query, inner_item)| {
                        !materializes(inner_table, inner_query) && wide_arithmetic(inner_item)
                    },
                )
        }
        BoundExprKind::Aggregate(index) => {
            matches!(item.data_type, Some(DataType::Int64 | DataType::UInt64))
                && aggregate_of(query, *index)
                    .is_some_and(|aggregate| bigint_aggregate(aggregate, query))
        }
        // A ranking or an aggregate over a window; a value read from another
        // row (`FIRST_VALUE(1)`, `LAG`) keeps its own narrower type.
        BoundExprKind::Window(index) => {
            matches!(item.data_type, Some(DataType::Int64 | DataType::UInt64))
                && query.windows.get(*index).is_some_and(|window| {
                    matches!(
                        window.function,
                        WindowFunction::RowNumber
                            | WindowFunction::Rank
                            | WindowFunction::DenseRank
                    ) || matches!(&window.function,
                        WindowFunction::Aggregate(aggregate) if bigint_aggregate(aggregate, query))
                })
        }
        BoundExprKind::Scalar {
            function: ScalarFunction::UserVariableRead,
            ..
        } => matches!(item.data_type, Some(DataType::Int64)),
        BoundExprKind::Literal(Value::Int64(value)) => value.unsigned_abs() >= 100_000_000,
        _ => wide_arithmetic(item),
    }
}

/// `bigint_column + - * literal` (either side): BIGINT wherever stored.
fn wide_arithmetic(expr: &BoundExpr) -> bool {
    let BoundExprKind::Binary {
        op: BinaryOp::Add | BinaryOp::Subtract | BinaryOp::Multiply,
        left,
        right,
    } = &expr.kind
    else {
        return false;
    };
    let literal = |side: &BoundExpr| matches!(side.kind, BoundExprKind::Literal(Value::Int64(_)));
    (base_bigint_column(left) && literal(right)) || (literal(left) && base_bigint_column(right))
}

/// A set operation's column (measured): BIGINT or YEAR when one branch is
/// such a column on its own (stored into as one) and no branch is an
/// integer of the other sign, which `MySQL` widens past BIGINT; narrow
/// branches widened together (TINYINT UNSIGNED with TINYINT, YEAR with INT)
/// stay narrower in `MySQL`. Also BIGINT: integer literals alone (a
/// table-less union, `VALUES`); integer expressions, truth values and
/// literals with no column among them, NULLs beside them. Not under
/// ROLLUP, which is one grouped query in `MySQL`.
fn set_operation_column(column: &BoundColumn, query: &BoundQuery) -> bool {
    if rollup_union(query) {
        return false;
    }
    let Some(index) = usize::try_from(column.column_id)
        .ok()
        .and_then(|id| id.checked_sub(1))
    else {
        return false;
    };
    let branches = || {
        std::iter::once(query)
            .chain(query.union_all.iter())
            .chain(query.set_ops.iter().map(|(_, branch)| branch))
            .map(|branch| (branch, branch.projection.get(index).map(|item| &item.expr)))
    };
    let other_sign = |data_type: Option<DataType>| match column.data_type {
        DataType::UInt64 => matches!(
            data_type,
            Some(DataType::Int8 | DataType::Int16 | DataType::Int32 | DataType::Int64)
        ),
        _ => data_type == Some(DataType::UInt64),
    };
    let literal = |item: &BoundExpr| matches!(item.kind, BoundExprKind::Literal(Value::Int64(_)));
    let null = |item: &BoundExpr| matches!(item.kind, BoundExprKind::Literal(Value::Null));
    let truth = |item: &BoundExpr| {
        item.data_type == Some(DataType::Boolean)
            && !matches!(
                item.kind,
                BoundExprKind::Column(_) | BoundExprKind::Literal(Value::Null)
            )
    };
    if column.data_type == DataType::Boolean {
        return branches().all(|(_, item)| item.is_some_and(|item| truth(item) || null(item)))
            && branches().any(|(_, item)| item.is_some_and(truth));
    }
    if !wide(Some(column.data_type)) {
        return false;
    }
    if column.data_type == DataType::Int64
        && branches().all(|(branch, item)| branch.tables.is_empty() && item.is_some_and(literal))
    {
        return true;
    }
    // Integer expressions and literals, NULLs beside them, and no column.
    if column.data_type == DataType::Int64
        && branches().all(|(branch, item)| {
            item.is_some_and(|item| {
                !matches!(uncast(item).kind, BoundExprKind::Column(_))
                    && bigint_source(item, branch)
                    && (null(item)
                        || matches!(
                            item.data_type,
                            Some(
                                DataType::Int8
                                    | DataType::Int16
                                    | DataType::Int32
                                    | DataType::Int64
                                    | DataType::Boolean
                            )
                        ))
            })
        })
        && branches().any(|(_, item)| item.is_some_and(|item| !null(item)))
    {
        return true;
    }
    branches().all(|(_, item)| item.is_some_and(|item| !other_sign(item.data_type)))
        && branches().any(|(branch, item)| {
            matches!(item.map(|item| &item.kind), Some(BoundExprKind::Column(inner))
                if inner.data_type == column.data_type
                    && stored_column(inner, &branch.tables))
        })
}

/// `column BETWEEN low AND high` for a column a JSON constant is stored into
/// (see `converting_field`), with JSON constants for both bounds:
/// `ScalarFunction::JsonColumnBetween`. Measured: with one JSON bound and an
/// integer, `MySQL` compares all three as doubles instead. `None` where it
/// does not apply.
pub(super) fn json_column_between(
    column: &BoundExpr,
    low: &BoundExpr,
    high: &BoundExpr,
    tables: &[BoundTable],
) -> Option<BoundExpr> {
    let json = |expr: &BoundExpr| expr.data_type == Some(DataType::Json) && row_independent(expr);
    if !json(low) || !json(high) || !converting_field(column, tables) {
        return None;
    }
    Some(BoundExpr {
        nullable: column.nullable || low.nullable || high.nullable,
        data_type: Some(DataType::Boolean),
        kind: BoundExprKind::Scalar {
            function: ScalarFunction::JsonColumnBetween,
            args: vec![stored_operand(column.clone()), low.clone(), high.clone()],
        },
    })
}

/// `left op right` where one side is a table's integer column and the other
/// a JSON constant: the comparison `MySQL` makes, storing the constant into
/// the column's type (`ScalarFunction::JsonColumnCompare`, whose executor
/// holds the rule and whose literal form the optimizer folds to an
/// ordinary integer comparison). `None` where it does not apply.
pub(super) fn json_column_comparison(
    op: BinaryOp,
    left: &BoundExpr,
    right: &BoundExpr,
    tables: &[BoundTable],
) -> Option<BoundExpr> {
    let constant =
        |expr: &BoundExpr| expr.data_type == Some(DataType::Json) && row_independent(expr);
    let (column, json, op) = if constant(right) && converting_field(left, tables) {
        (left, right, op)
    } else if constant(left) && converting_field(right, tables) {
        let mirrored = match op {
            BinaryOp::Less => BinaryOp::Greater,
            BinaryOp::LessOrEqual => BinaryOp::GreaterOrEqual,
            BinaryOp::Greater => BinaryOp::Less,
            BinaryOp::GreaterOrEqual => BinaryOp::LessOrEqual,
            other => other,
        };
        (right, left, mirrored)
    } else {
        return None;
    };
    if !matches!(
        op,
        BinaryOp::Equal
            | BinaryOp::NotEqual
            | BinaryOp::Less
            | BinaryOp::LessOrEqual
            | BinaryOp::Greater
            | BinaryOp::GreaterOrEqual
    ) {
        return None;
    }
    Some(BoundExpr {
        nullable: column.nullable || json.nullable,
        data_type: Some(DataType::Boolean),
        kind: BoundExprKind::Scalar {
            function: ScalarFunction::JsonColumnCompare { op },
            args: vec![stored_operand(column.clone()), json.clone()],
        },
    })
}

/// A stored column as the executor's rule reads it: a truth value a
/// materialized table stored as a BIGINT is read as one.
fn stored_operand(column: BoundExpr) -> BoundExpr {
    if column.data_type == Some(DataType::Boolean) {
        cast_to(column, DataType::Int64)
    } else {
        column
    }
}

/// Whether an expression reads nothing from a row: literals and functions
/// of them.
pub(super) fn row_independent(expr: &BoundExpr) -> bool {
    match &expr.kind {
        BoundExprKind::Literal(_) => true,
        BoundExprKind::Scalar { function, args } => {
            !matches!(
                function,
                ScalarFunction::Rand
                    | ScalarFunction::Uuid
                    | ScalarFunction::UuidShort
                    | ScalarFunction::UserVariableRead
                    | ScalarFunction::UserVariableAssign
            ) && args.iter().all(row_independent)
        }
        BoundExprKind::Unary { expr, .. } | BoundExprKind::IsNull { expr, .. } => {
            row_independent(expr)
        }
        BoundExprKind::Binary { left, right, .. } => {
            row_independent(left) && row_independent(right)
        }
        _ => false,
    }
}

fn rewrite_json_comparison(left: BoundExpr, right: BoundExpr) -> (BoundExpr, BoundExpr) {
    let json = |data_type| data_type == Some(DataType::Json);
    if json(left.data_type) && joins_json(&right) || json(right.data_type) && joins_json(&left) {
        (
            json_sort_key_expr(json_comparand(left)),
            json_sort_key_expr(json_comparand(right)),
        )
    } else if json(left.data_type) && right.data_type.is_none() {
        // Beside an untyped NULL only the JSON value's own NULL-ness
        // matters, and its key keeps that.
        (json_sort_key_expr(left), right)
    } else if json(right.data_type) && left.data_type.is_none() {
        (left, json_sort_key_expr(right))
    } else {
        (left, right)
    }
}

/// The list form of [`rewrite_json_comparison`]: IN and BETWEEN wrap every
/// operand when the list holds JSON and nothing but values that compare
/// with JSON (numbers, truth values, text and untyped NULLs).
fn rewrite_json_comparison_list(args: Vec<BoundExpr>) -> Vec<BoundExpr> {
    if args.len() > 1
        && args
            .iter()
            .any(|argument| argument.data_type == Some(DataType::Json))
        && args
            .iter()
            .all(|argument| argument.data_type.is_none() || joins_json(argument))
    {
        args.into_iter()
            .map(|argument| {
                if argument.data_type.is_none() {
                    // An untyped NULL item is NULL against any value.
                    argument
                } else {
                    json_sort_key_expr(json_comparand(argument))
                }
            })
            .collect()
    } else {
        args
    }
}

/// The bounds of `json BETWEEN low AND high` decide how `MySQL` compares,
/// not the JSON ladder: between numbers or truth values - or a mix of
/// numbers and text - the JSON value is the DOUBLE it converts to and text
/// bounds are read as doubles too; between text bounds only, it is its own
/// JSON text compared byte for byte (`"b"` with its quotes is below `'a'`).
/// JSON bounds keep the ladder.
fn json_between_operands(args: Vec<BoundExpr>) -> Vec<BoundExpr> {
    let numeric =
        |expr: &BoundExpr| compares_as_number(expr) || expr.data_type == Some(DataType::Boolean);
    // An untyped NULL bound takes no part in choosing the comparison; the
    // other bound decides it.
    let typed: Vec<&BoundExpr> = args[1..]
        .iter()
        .filter(|bound| bound.data_type.is_some())
        .collect();
    if args[0].data_type != Some(DataType::Json)
        || typed.is_empty()
        || !typed
            .iter()
            .all(|bound| numeric(bound) || is_plain_text(bound))
    {
        return args;
    }
    let text_only = typed.iter().all(|bound| is_plain_text(bound));
    let mut args = args;
    if text_only {
        args[0] = json_raw_text(args[0].clone());
        return args;
    }
    args[0] = json_as_number(args[0].clone());
    for bound in &mut args[1..] {
        if bound.data_type.is_some() && !compares_as_number(bound) {
            *bound = cast_to(bound.clone(), DataType::Float64);
        }
    }
    args
}

/// A simple `CASE json WHEN v` (or `CASE v WHEN json`) compares each pair
/// by the other side's type, never by the JSON ladder: against a number or truth value the JSON
/// value is the DOUBLE it converts to (`"1"` matches `WHEN 1`), and against
/// text or another JSON value it is its JSON text compared byte for byte
/// (`"x"` matches `WHEN '"x"'`, not `WHEN 'x'`).
fn json_case_operands(operand: BoundExpr, value: BoundExpr) -> (BoundExpr, BoundExpr) {
    if operand.data_type != Some(DataType::Json) {
        // The same rule with the sides swapped: `CASE 'a' WHEN json` reads
        // the JSON value as its text, `CASE 1 WHEN json` as a double.
        if value.data_type == Some(DataType::Json)
            && (operand.data_type == Some(DataType::Boolean)
                || compares_as_number(&operand)
                || is_plain_text(&operand))
        {
            let (value, operand) = json_case_operands(value, operand);
            return (operand, value);
        }
        return (operand, value);
    }
    if compares_as_number(&value) || value.data_type == Some(DataType::Boolean) {
        let value = if compares_as_number(&value) {
            value
        } else {
            cast_to(value, DataType::Int64)
        };
        (json_as_number(operand), value)
    } else if is_plain_text(&value) {
        (json_raw_text(operand), value)
    } else if value.data_type == Some(DataType::Json) {
        (json_raw_text(operand), json_raw_text(value))
    } else {
        (operand, value)
    }
}

/// A JSON value as the bytes of its JSON text.
fn json_raw_text(expr: BoundExpr) -> BoundExpr {
    cast_to(expr, DataType::Binary)
}

/// Whether a value compares with a JSON value by the JSON ladder: JSON
/// itself, numbers, text, and a BOOLEAN (TINYINT(1)) column of a table.
/// Any other truth-typed value is refused here: one the query wrote as a
/// truth value beside the JSON value was already made the JSON boolean
/// by [`json_truth_operand`], and what is left - a subquery, a derived
/// table's column, `IF` or `COALESCE` over truth values, an aggregate of
/// them - is one whose JSON type `MySQL` decides by rules not followed
/// here.
fn joins_json(expr: &BoundExpr) -> bool {
    expr.data_type == Some(DataType::Json)
        || is_json_number(expr.data_type)
        || is_json_text(expr.data_type)
        || matches!(
            &expr.kind,
            BoundExprKind::Column(column)
                if column.data_type == DataType::Boolean
                    && column.database_id != pintail_catalog::DatabaseId::new(u64::MAX)
        )
}

/// The JSON value `MySQL` compares a scalar operand of a JSON comparison
/// as. A BOOLEAN table column is a TINYINT(1) and becomes the JSON number
/// it holds.
fn json_comparand(expr: BoundExpr) -> BoundExpr {
    if expr.data_type == Some(DataType::Boolean) {
        return as_json(cast_to(expr, DataType::Int64));
    }
    as_json(json_text_operand(expr))
}

/// Whether the query wrote this expression as a truth value of its own -
/// a comparison, a logical operator, a truth or NULL test, `LIKE`, `IN`,
/// `BETWEEN`, `EXISTS`, `TRUE`/`FALSE`, one of the functions `MySQL` types
/// the same way, or a subquery selecting one - rather than an integer that
/// happens to be 0 or 1. Decided from the written form, as `MySQL` decides
/// it, never from the shape a truth value is bound to: `x IS TRUE` binds to
/// an `IF` and `a <=> b` to a `COALESCE`, both of which the query could
/// also have written itself and meant as integers.
pub(super) fn written_truth_value(expr: &Expr) -> bool {
    match expr {
        // `+x` is `x` in MySQL.
        Expr::Nested(inner)
        | Expr::UnaryOp {
            op: UnaryOperator::Plus,
            expr: inner,
        } => written_truth_value(inner),
        Expr::Value(value) => matches!(value.value, SqlValue::Boolean(_)),
        Expr::BinaryOp { op, .. } => matches!(
            op,
            BinaryOperator::Eq
                | BinaryOperator::NotEq
                | BinaryOperator::Lt
                | BinaryOperator::LtEq
                | BinaryOperator::Gt
                | BinaryOperator::GtEq
                | BinaryOperator::Spaceship
                | BinaryOperator::And
                | BinaryOperator::Or
                | BinaryOperator::Xor
        ),
        Expr::UnaryOp { op, .. } => matches!(op, UnaryOperator::Not | UnaryOperator::BangNot),
        Expr::IsNull(_)
        | Expr::IsNotNull(_)
        | Expr::IsTrue(_)
        | Expr::IsNotTrue(_)
        | Expr::IsFalse(_)
        | Expr::IsNotFalse(_)
        | Expr::IsUnknown(_)
        | Expr::IsNotUnknown(_)
        | Expr::InList { .. }
        | Expr::Between { .. }
        | Expr::Like { .. }
        | Expr::ILike { .. }
        | Expr::RLike { .. }
        | Expr::SimilarTo { .. }
        | Expr::Exists { .. }
        | Expr::MemberOf(_) => true,
        Expr::Function(function) => object_name_parts(&function.name).is_ok_and(|parts| {
            matches!(parts.as_slice(), [name] if TRUTH_FUNCTIONS
                .iter()
                .any(|truth| name.eq_ignore_ascii_case(truth)))
        }),
        // A subquery, `IN (SELECT ...)` and `= ANY`/`ALL` are not read as
        // truth values here: beside JSON they are refused.
        _ => false,
    }
}

/// The functions `MySQL` 8.4 types as truth values of their own: beside JSON
/// they are JSON booleans, whatever they bind to here (most bind as
/// integers, and `STRCMP` answers -1). Measured: `MySQL` was asked
/// `CAST('true' AS JSON) = f(...)` and `CAST('1' AS JSON) = f(...)` for
/// every function Pintail binds, and the oracle's "json beside every
/// function" family holds each answer, so a name missing here fails there.
const TRUTH_FUNCTIONS: &[&str] = &[
    "ISNULL",
    "IS_IPV4",
    "IS_IPV4_COMPAT",
    "IS_IPV4_MAPPED",
    "IS_IPV6",
    "IS_UUID",
    "JSON_CONTAINS",
    "JSON_CONTAINS_PATH",
    "JSON_OVERLAPS",
    "JSON_VALID",
    "MBRCONTAINS",
    "MBRDISJOINT",
    "MBREQUALS",
    "MBRINTERSECTS",
    "MBRWITHIN",
    "REGEXP_LIKE",
    "STRCMP",
    "ST_CONTAINS",
    "ST_DISJOINT",
    "ST_INTERSECTS",
    "ST_ISCLOSED",
    "ST_ISEMPTY",
    "ST_WITHIN",
];

/// A scalar subquery with no table (no FROM, or `FROM DUAL`, in any
/// parentheses) that selects a truth value, written or itself such a
/// subquery, or a unary plus over one. `MySQL` reads a table-less subquery
/// as the item it selects and `+x` as `x`, so it is a truth value too; a
/// subquery that reads a table is the integer it answers.
fn table_less_truth_subquery(expr: &Expr) -> bool {
    fn body_item(body: &SetExpr) -> Option<&Expr> {
        match body {
            SetExpr::Query(query) => body_item(&query.body),
            SetExpr::Select(select) => {
                let table_less = match select.from.as_slice() {
                    [] => true,
                    [only] => {
                        only.joins.is_empty()
                            && matches!(&only.relation, TableFactor::Table { name, alias: None, args: None, .. }
                                if name.to_string().eq_ignore_ascii_case("DUAL"))
                    }
                    _ => false,
                };
                match select.projection.as_slice() {
                    [
                        SelectItem::UnnamedExpr(item)
                        | SelectItem::ExprWithAlias { expr: item, .. },
                    ] if table_less => Some(item),
                    _ => None,
                }
            }
            _ => None,
        }
    }
    match expr {
        Expr::Nested(inner)
        | Expr::UnaryOp {
            op: UnaryOperator::Plus,
            expr: inner,
        } => table_less_truth_subquery(inner),
        Expr::Subquery(query) => body_item(&query.body)
            .is_some_and(|item| written_truth_value(item) || table_less_truth_subquery(item)),
        _ => false,
    }
}

/// `NULLIF(a, b)` beside JSON: NULL where `a = b` holds by `MySQL`'s JSON
/// comparison (the same rule as `=`, truth values included), else `a`.
/// Bound as `IF(a = b, NULL, a)`, which reads `a` twice, so an `a` that can
/// answer differently each time (`RAND()`, a user variable, a subquery) is
/// refused rather than read twice.
#[allow(clippy::too_many_lines)] // MySQL's NULLIF beside JSON, case by case
pub(super) fn json_null_if(
    mut args: Vec<BoundExpr>,
    written_left: &Expr,
    written_right: &Expr,
    tables: &[BoundTable],
) -> Result<BoundExpr, BindError> {
    fn reads_once(expr: &BoundExpr) -> bool {
        match &expr.kind {
            // An aggregate, window or grouping result is a stored value.
            BoundExprKind::Column(_)
            | BoundExprKind::Literal(_)
            | BoundExprKind::Aggregate(_)
            | BoundExprKind::Window(_)
            | BoundExprKind::GroupKey(_) => true,
            BoundExprKind::Scalar { function, args } => {
                !matches!(
                    function,
                    ScalarFunction::Rand
                        | ScalarFunction::Uuid
                        | ScalarFunction::UuidShort
                        | ScalarFunction::UserVariableRead
                        | ScalarFunction::UserVariableAssign
                ) && args.iter().all(reads_once)
            }
            BoundExprKind::Unary { expr, .. } | BoundExprKind::IsNull { expr, .. } => {
                reads_once(expr)
            }
            BoundExprKind::Binary { left, right, .. } => reads_once(left) && reads_once(right),
            _ => false,
        }
    }
    let (Some(right), Some(left)) = (args.pop(), args.pop()) else {
        return Err(BindError::InvalidScalarFunction("NULLIF".to_owned()));
    };
    let json = |expr: &BoundExpr| expr.data_type == Some(DataType::Json);
    // A DECIMAL with a fraction cast to JSON loses its scale through NULLIF
    // here (2.50 answers 2.5): refused.
    let decimal_json = |expr: &BoundExpr| match &expr.kind {
        BoundExprKind::Scalar {
            function:
                ScalarFunction::Cast(DataType::Json)
                | ScalarFunction::DeclaredCast {
                    target: DataType::Json,
                    ..
                },
            args,
        } => matches!(args[0].data_type, Some(DataType::Decimal { scale, .. }) if scale > 0),
        _ => false,
    };
    // Negative zero beside a YEAR prints as 0 in MySQL, by rules not
    // followed here.
    let negative_zero = json_literal_text(&left)
        .and_then(|text| text.trim().parse::<f64>().ok())
        .is_some_and(|value| value.to_bits() == (-0.0_f64).to_bits());
    if !reads_once(&left)
        || decimal_json(&left)
        || (negative_zero && right.data_type == Some(DataType::Year))
    {
        return Err(BindError::InvalidScalarFunction("NULLIF".to_owned()));
    }
    // A derived table's integer column not on the list of stored columns
    // (`converting_field`) takes rc4's NULLIF.
    let unlisted = |expr: &BoundExpr| {
        matches!(&expr.kind, BoundExprKind::Column(column)
            if column.database_id == pintail_catalog::DatabaseId::new(u64::MAX)
                && matches!(column.data_type, DataType::Int64 | DataType::UInt64))
            && !converting_field(expr, tables)
    };
    if (json(&left) && unlisted(&right)) || (json(&right) && unlisted(&left)) {
        return function::bind_scalar(ScalarFunction::NullIf, vec![left, right]);
    }
    let null = BoundExpr {
        kind: BoundExprKind::Literal(Value::Null),
        data_type: left.data_type,
        nullable: true,
    };
    // A JSON constant compared with a column it is stored into (see
    // `json_column_comparison`) answers as the stored value.
    if json(&left)
        && let Some(equal) = json_column_comparison(BinaryOp::Equal, &left, &right, tables)
    {
        let column = stored_operand(right.clone())
            .data_type
            .unwrap_or(DataType::Int64);
        // A constant written in the statement is stored now, and NULLIF
        // answers it in the column's type, as `MySQL` types it: a BIGINT,
        // or text beside a YEAR.
        // A value past BIGINT's range keeps the JSON type (measured).
        // A JSON double from 2^53 inside BIGINT's signed range is stored, or
        // clamped, by rounding rules not followed here: refused. Outside it
        // (below zero or from 2^63 beside BIGINT UNSIGNED) it stays JSON, and
        // a YEAR never stores a double.
        let big_double = json_literal_text(&left).is_some_and(|text| {
            !decimal_cast_to_json(&left)
                && crate::json_field::mysql_json_double(text.trim()).is_some_and(|value| {
                    value.abs() >= 9_007_199_254_740_992.0
                        && match column {
                            DataType::Int64 => (-9_223_372_036_854_775_808.0
                                ..=9_223_372_036_854_775_808.0)
                                .contains(&value),
                            // Measured: from 2^63 a double stays JSON beside
                            // a BIGINT UNSIGNED too.
                            DataType::UInt64 => (0.0..9_223_372_036_854_775_808.0).contains(&value),
                            _ => false,
                        }
                })
        });
        if big_double {
            return Err(BindError::InvalidScalarFunction("NULLIF".to_owned()));
        }
        // Measured: a JSON double from 2^63 below 2^64 beside a BIGINT
        // UNSIGNED is not stored; rc4's NULLIF answers it.
        if column == DataType::UInt64
            && json_literal_text(&left).is_some_and(|text| {
                !decimal_cast_to_json(&left)
                    && crate::json_field::mysql_json_double(text.trim()).is_some_and(|value| {
                        (9_223_372_036_854_775_808.0..18_446_744_073_709_551_616.0).contains(&value)
                    })
            })
        {
            return function::bind_scalar(ScalarFunction::NullIf, vec![left, right]);
        }
        if let Some(stored) = json_literal_text(&left)
            .and_then(|text| {
                // JSON text is read as MySQL's parser reads it; a DECIMAL
                // cast to JSON keeps its digits.
                let reading = if decimal_cast_to_json(&left) {
                    std::borrow::Cow::Borrowed(text)
                } else {
                    crate::json_field::with_mysql_numbers(text)
                };
                crate::json_field::json_constant_for_column(&reading, column)
            })
            .filter(
                |stored| !matches!(stored, Value::UInt64(value) if i64::try_from(*value).is_err()),
            )
        {
            let data_type = match stored {
                Value::UInt64(_) => DataType::UInt64,
                _ => DataType::Int64,
            };
            let stored = BoundExpr {
                kind: BoundExprKind::Literal(stored),
                data_type: Some(data_type),
                nullable: false,
            };
            let null = BoundExpr {
                kind: BoundExprKind::Literal(Value::Null),
                data_type: Some(data_type),
                nullable: true,
            };
            return Ok(year_as_text(
                function::bind_scalar(ScalarFunction::If, vec![equal, null, stored])?,
                column,
            ));
        }
        let stored = function::bind_scalar(ScalarFunction::JsonColumnValue { column }, vec![left])?;
        return function::bind_scalar(ScalarFunction::If, vec![equal, null, stored]);
    }
    // The column first: the same comparison, answering the column's value.
    if json(&right)
        && let Some(equal) = json_column_comparison(BinaryOp::Equal, &left, &right, tables)
    {
        let column = left.data_type.unwrap_or(DataType::Int64);
        return Ok(year_as_text(
            function::bind_scalar(ScalarFunction::If, vec![equal, null, left])?,
            column,
        ));
    }
    // A date or time beside a JSON value that holds none: never equal, and
    // `MySQL` answers the date as text.
    if json(&right) && temporal(&left) && !holds_temporal(&right) {
        return Ok(cast_to(left, DataType::Utf8));
    }
    // Beside a date or time, a JSON value that holds no date or time never
    // compares equal: `MySQL` compares them as JSON, where a date is a type
    // of its own.
    if json(&left) && temporal(&right) && !holds_temporal(&left) {
        let unequal = BoundExpr {
            kind: BoundExprKind::Literal(Value::Boolean(false)),
            data_type: Some(DataType::Boolean),
            nullable: false,
        };
        return function::bind_scalar(ScalarFunction::If, vec![unequal, null, left]);
    }
    // Beside JSON, NULLIF's comparison reads a truth value the way `=`
    // does, and any other BOOLEAN-typed operand (IF, COALESCE, an alias, a
    // derived column) as the integer it is: measured against MySQL 8.4,
    // which compares those as JSON numbers here.
    let as_number = |expr: BoundExpr, written: &Expr| {
        if expr.data_type == Some(DataType::Boolean) && !table_less_truth_subquery(written) {
            cast_to(expr, DataType::Int64)
        } else {
            expr
        }
    };
    let compared_right = if json(&left) {
        as_number(json_truth_operand(right, written_right), written_right)
    } else {
        right
    };
    let compared_left = if json(&compared_right) {
        as_number(json_truth_operand(left.clone(), written_left), written_left)
    } else {
        left.clone()
    };
    let equal = function::equality_expr_converting(compared_left, compared_right, Some(tables))
        .map_err(|_| BindError::InvalidScalarFunction("NULLIF".to_owned()))?;
    function::bind_scalar(ScalarFunction::If, vec![equal, null, left])
}

/// The text of a JSON constant written in the statement (`CAST('2' AS
/// JSON)`), or `None`.
fn json_literal_text(expr: &BoundExpr) -> Option<&str> {
    match &expr.kind {
        BoundExprKind::Scalar {
            function:
                ScalarFunction::Cast(DataType::Json)
                | ScalarFunction::DeclaredCast {
                    target: DataType::Json,
                    ..
                },
            args,
        } => match args.first().map(|arg| &arg.kind) {
            Some(BoundExprKind::Literal(Value::Utf8(text))) => Some(text.as_str()),
            _ => None,
        },
        BoundExprKind::Literal(Value::Utf8(text)) if expr.data_type == Some(DataType::Json) => {
            Some(text.as_str())
        }
        _ => None,
    }
}

/// `CAST(<decimal> AS JSON)`: a JSON decimal with its own digits.
fn decimal_cast_to_json(expr: &BoundExpr) -> bool {
    matches!(&expr.kind, BoundExprKind::Scalar {
        function: ScalarFunction::Cast(DataType::Json) | ScalarFunction::DeclaredCast { target: DataType::Json, .. },
        args,
    } if matches!(args[0].data_type, Some(DataType::Decimal { .. })))
}

/// `NULLIF` over a YEAR beside JSON: `MySQL` answers it as text (measured).
fn year_as_text(answer: BoundExpr, column: DataType) -> BoundExpr {
    if column == DataType::Year {
        cast_to(answer, DataType::Utf8)
    } else {
        answer
    }
}

/// A date, time or timestamp operand.
pub(super) fn temporal(expr: &BoundExpr) -> bool {
    matches!(
        expr.data_type,
        Some(DataType::Date32 | DataType::DateTime64 { .. } | DataType::Time64 { .. })
    )
}

/// Whether a JSON expression may hold a date or time: anything but
/// constants and functions over constants of other types (a JSON column can,
/// as can a cast of a date).
pub(super) fn holds_temporal(expr: &BoundExpr) -> bool {
    match &expr.kind {
        BoundExprKind::Literal(_) => temporal(expr),
        BoundExprKind::Scalar { args, .. } => temporal(expr) || args.iter().any(holds_temporal),
        _ => true,
    }
}

/// An operand of a comparison with a JSON value, as `MySQL` converts it:
/// written as a truth value (see [`written_truth_value`]) it is the JSON
/// boolean, so `doc->'$.f' = TRUE` holds for `true` and not for `1`;
/// anything else is left to [`json_comparand`]. Some of those functions
/// (`JSON_CONTAINS`, `STRCMP`, `MEMBER OF`) bind as integers and are truth
/// values all the same: `STRCMP('a', 'b')` beside JSON is `true`.
///
/// An operand reached through an alias is the alias's value, never a
/// written truth value: `MySQL` compares the number it holds, a truth value
/// as 1 or 0. A table-less subquery
/// selecting a truth value is a truth value to `MySQL` (measured: `json
/// 'true' = (SELECT TRUE FROM DUAL)` is 1 and `json '1' < (SELECT TRUE FROM
/// DUAL)` is 1), as a written one is.
pub(super) fn json_truth_operand(expr: BoundExpr, written: &Expr) -> BoundExpr {
    // An alias names a value, not the written truth value: beside JSON it
    // is the integer it holds (measured: `(SELECT TRUE FROM DUAL) AS p ...
    // HAVING p = json 'true'` keeps no row, `p = json '1'` keeps them all).
    if expanded_alias(written) && expr.data_type == Some(DataType::Boolean) {
        return cast_to(expr, DataType::Int64);
    }
    if !matches!(expr.data_type, Some(DataType::Boolean | DataType::Int64))
        || expanded_alias(written)
    {
        return expr;
    }
    if !written_truth_value(written) && !table_less_truth_subquery(written) {
        return expr;
    }
    if let BoundExprKind::Literal(Value::Boolean(value)) = expr.kind {
        return BoundExpr {
            kind: BoundExprKind::Literal(Value::Utf8(
                if value { "true" } else { "false" }.to_owned(),
            )),
            data_type: Some(DataType::Json),
            nullable: false,
        };
    }
    // One evaluation answers both the value and whether it is NULL: a
    // volatile predicate read twice could be TRUE for one and NULL for the
    // other.
    let nullable = expr.nullable;
    BoundExpr {
        kind: BoundExprKind::Scalar {
            function: ScalarFunction::JsonBoolean,
            args: vec![expr],
        },
        data_type: Some(DataType::Json),
        nullable,
    }
}

/// A number compared with a JSON value compares as JSON in `MySQL`: the
/// number becomes a JSON number, which orders numerically against a JSON
/// number and by type precedence against anything else. Text is not in
/// this set - how a string meets a JSON value is a refusal of its own.
fn is_json_number(data_type: Option<DataType>) -> bool {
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
                | DataType::Float32
                | DataType::Float64
                | DataType::Decimal { .. }
        )
    )
}

/// Text compared with a JSON value becomes a JSON string in `MySQL` - it is
/// not parsed, so `'1'` is the string "1" and unequal to the number 1.
fn is_json_text(data_type: Option<DataType>) -> bool {
    data_type == Some(DataType::Utf8)
}

/// Quotes a text operand so that reading it as JSON yields the string
/// itself; anything else passes through.
fn json_text_operand(expr: BoundExpr) -> BoundExpr {
    if !is_json_text(expr.data_type) {
        return expr;
    }
    let nullable = expr.nullable;
    BoundExpr {
        kind: BoundExprKind::Scalar {
            function: ScalarFunction::JsonQuote,
            args: vec![expr],
        },
        data_type: Some(DataType::Utf8),
        nullable,
    }
}

fn as_json(expr: BoundExpr) -> BoundExpr {
    if expr.data_type == Some(DataType::Json) {
        return expr;
    }
    let nullable = expr.nullable;
    BoundExpr {
        kind: BoundExprKind::Scalar {
            function: ScalarFunction::Cast(DataType::Json),
            args: vec![expr],
        },
        data_type: Some(DataType::Json),
        nullable,
    }
}

/// Whether a select item computes an aggregate.
fn select_item_has_aggregate(item: &SelectItem) -> bool {
    let (SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. }) = item else {
        return false;
    };
    let mut found = false;
    let _ = sqlparser::ast::visit_expressions(expr, |candidate| {
        if let Expr::Function(function) = candidate
            && aggregate_function_name(function).is_some()
        {
            found = true;
            return std::ops::ControlFlow::Break(());
        }
        std::ops::ControlFlow::Continue(())
    });
    found
}

fn is_temporal(data_type: Option<DataType>) -> bool {
    matches!(
        data_type,
        Some(DataType::Date32 | DataType::DateTime64 { .. })
    )
}

fn cast_to(expr: BoundExpr, target: DataType) -> BoundExpr {
    BoundExpr {
        nullable: expr.nullable,
        data_type: Some(target),
        kind: BoundExprKind::Scalar {
            function: ScalarFunction::Cast(target),
            args: vec![expr],
        },
    }
}

const COMMON_TEMPORAL: DataType = DataType::DateTime64 { fsp: 6 };

/// Two temporal operands of different types compare as instants in `MySQL`: a
/// DATE is midnight of its day, and fractional precision does not separate
/// equal instants. Their canonical texts differ in width, so compared as
/// written a DATE never equalled the DATETIME at its midnight. Both are read
/// as DATETIME(6), whose fixed-width text orders as time does.
fn unify_temporal_operands(left: BoundExpr, right: BoundExpr) -> (BoundExpr, BoundExpr) {
    // Two TIMESTAMP columns compare by their session-zone readings, as
    // MySQL hashes and compares them, unless it looks one up in a source
    // index the column leads, which matches the stored instants: the hour
    // a zone repeats reads the same for two instants that are not equal.
    let (left, right) = match (column_instant(&left), column_instant(&right)) {
        (Some(stored_left), Some(stored_right))
            if matches!(
                (&stored_left.kind, &stored_right.kind),
                (BoundExprKind::Column(a), BoundExprKind::Column(b))
                    if index_read::looks_up_instants(a, b)
            ) =>
        {
            (stored_left.clone(), stored_right.clone())
        }
        _ => (left, right),
    };
    if matches!(left.data_type, Some(DataType::DateTime64 { .. }))
        && let Some(right) = datetime_coalesce(&right)
    {
        return datetime_pair(left, right);
    }
    if matches!(right.data_type, Some(DataType::DateTime64 { .. }))
        && let Some(left) = datetime_coalesce(&left)
    {
        let (right, left) = datetime_pair(right, left);
        return (left, right);
    }
    // Text that is not a written constant - a column, or an expression
    // over one - is read as a DATETIME beside a calendar value, its
    // seventh fraction digit rounding the sixth; compared as text, a value
    // a microsecond short of midnight never met the next day.
    let text_column = |expr: &BoundExpr| is_plain_text(expr) && !reads_no_row(expr);
    // Beside a DATE that is not a written constant the text is read as a
    // DATE too: its time of day is dropped, not compared with midnight.
    let row_date =
        |expr: &BoundExpr| expr.data_type == Some(DataType::Date32) && !reads_no_row(expr);
    if row_date(&left) && text_column(&right) {
        return (cast_to(left, DataType::Utf8), calendar_text_date(right));
    }
    if row_date(&right) && text_column(&left) {
        return (calendar_text_date(left), cast_to(right, DataType::Utf8));
    }
    if is_temporal(left.data_type) && text_column(&right) {
        return (
            cast_to(as_common_temporal(left), DataType::Utf8),
            calendar_text_comparand(right),
        );
    }
    if is_temporal(right.data_type) && text_column(&left) {
        return (
            calendar_text_comparand(left),
            cast_to(as_common_temporal(right), DataType::Utf8),
        );
    }
    // A TIME beside a DATE or DATETIME is that time on the current date -
    // except a TIME column beside a constant, which reads the constant as
    // a TIME and so never looks at its date.
    if ((is_time(&left) && is_temporal(right.data_type))
        || (is_time(&right) && is_temporal(left.data_type)))
        && !time_column_beside_constant(&left, &right)
    {
        return (as_common_temporal(left), as_common_temporal(right));
    }
    if is_temporal(left.data_type)
        && is_temporal(right.data_type)
        && left.data_type != right.data_type
    {
        (as_common_temporal(left), as_common_temporal(right))
    } else {
        (left, right)
    }
}

/// Whether an expression is built from written constants alone.
fn reads_no_row(expr: &BoundExpr) -> bool {
    match &expr.kind {
        // An uncorrelated scalar subquery has one value for the statement.
        BoundExprKind::Literal(_) | BoundExprKind::ScalarSubquery(_) => true,
        BoundExprKind::Unary { expr, .. } => reads_no_row(expr),
        BoundExprKind::Binary { left, right, .. } => reads_no_row(left) && reads_no_row(right),
        BoundExprKind::Scalar { args, .. } => args.iter().all(reads_no_row),
        _ => false,
    }
}

/// The date a piece of text holds, as the ten characters a DATE prints:
/// read as a DATETIME first, so a seventh fraction digit can carry into
/// the next day, and the zero date where no date can be read.
fn calendar_text_date(expr: BoundExpr) -> BoundExpr {
    let text = calendar_text_comparand(expr);
    let nullable = text.nullable;
    BoundExpr {
        data_type: Some(DataType::Utf8),
        nullable,
        kind: BoundExprKind::Scalar {
            function: ScalarFunction::Left,
            args: vec![
                text,
                BoundExpr {
                    data_type: Some(DataType::Int64),
                    nullable: false,
                    kind: BoundExprKind::Literal(Value::Int64(10)),
                },
            ],
        },
    }
}

/// Whether one operand is a TIME column and the other reads no row: the
/// comparison `MySQL` settles by storing the constant in the column's type.
fn time_column_beside_constant(left: &BoundExpr, right: &BoundExpr) -> bool {
    let constant = reads_no_row;
    let column = |expr: &BoundExpr| is_time(expr) && matches!(expr.kind, BoundExprKind::Column(_));
    (column(left) && constant(right)) || (column(right) && constant(left))
}

/// Whether a CTE's body names the CTE itself as a relation.
fn reads_own_name(cte: &sqlparser::ast::Cte) -> bool {
    let own_name = &cte.alias.name.value;
    let mut found = false;
    let _ = sqlparser::ast::visit_relations(&cte.query, |relation| {
        if let [part] = relation.0.as_slice()
            && part
                .as_ident()
                .is_some_and(|ident| ident.value.eq_ignore_ascii_case(own_name))
        {
            found = true;
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
    found
}

/// Whether numeric types that meet in this order - branches of a
/// conditional, arms of a UNION - make a FLOAT rather than a DOUBLE.
///
/// `MySQL` merges the types left to right, and the merge is not symmetric:
/// a FLOAT absorbs a BIGINT that follows it (every whole-number literal is
/// one) and becomes a DOUBLE when it follows one. The integers narrower
/// than INT join a FLOAT from either side; an INT, a DECIMAL or a DOUBLE
/// anywhere makes a DOUBLE.
pub(super) fn float_stays_single(types: &[DataType]) -> bool {
    #[derive(Clone, Copy, PartialEq)]
    enum Merged {
        Narrow,
        Big,
        Single,
        Double,
    }
    let class = |data_type: &DataType| match data_type {
        DataType::Float32 => Merged::Single,
        DataType::Boolean
        | DataType::Int8
        | DataType::Int16
        | DataType::UInt8
        | DataType::UInt16
        | DataType::Year => Merged::Narrow,
        DataType::Int64 | DataType::UInt64 => Merged::Big,
        _ => Merged::Double,
    };
    let mut merged: Option<Merged> = None;
    for data_type in types {
        let next = class(data_type);
        merged = Some(match (merged, next) {
            (None, next) => next,
            (Some(Merged::Double), _)
            | (_, Merged::Double)
            | (Some(Merged::Big), Merged::Single) => Merged::Double,
            (Some(Merged::Single), _) | (Some(Merged::Narrow), Merged::Single) => Merged::Single,
            (Some(Merged::Big), _) | (_, Merged::Big) => Merged::Big,
            (Some(Merged::Narrow), Merged::Narrow) => Merged::Narrow,
        });
    }
    merged == Some(Merged::Single)
}

/// Two DATETIME operands read at one type: as they are where the types
/// already agree, else both as DATETIME(6).
fn datetime_pair(left: BoundExpr, right: BoundExpr) -> (BoundExpr, BoundExpr) {
    if left.data_type == right.data_type {
        (left, right)
    } else {
        (as_common_temporal(left), as_common_temporal(right))
    }
}

/// `COALESCE(datetime, 'literal')` typed as the DATETIME it holds, for a
/// comparison with a DATETIME.
///
/// `MySQL` types the COALESCE as text, and compares that text with the
/// DATETIME as a DATETIME - so each row's value was spelled out and read
/// back, and here compared as text under the collation, per row and per
/// join candidate. The text of a DATETIME reads back as that DATETIME, and
/// a literal that is a valid calendar datetime reads as its canonical
/// spelling, so the COALESCE of the DATETIMEs and that spelling compares
/// exactly as the text does. Any other shape - another argument type, or a
/// literal other than a valid date or whole-second datetime in its plain
/// spelling - is left as written.
fn datetime_coalesce(expr: &BoundExpr) -> Option<BoundExpr> {
    let BoundExprKind::Scalar {
        function: ScalarFunction::Coalesce,
        args,
    } = &expr.kind
    else {
        return None;
    };
    if expr.data_type != Some(DataType::Utf8) {
        return None;
    }
    let datetime = |argument: &BoundExpr| -> Option<BoundExpr> {
        if matches!(argument.data_type, Some(DataType::DateTime64 { .. })) {
            return Some(argument.clone());
        }
        match &argument.kind {
            BoundExprKind::Scalar {
                function: ScalarFunction::Cast(DataType::Utf8),
                args,
            } if matches!(args[0].data_type, Some(DataType::DateTime64 { .. })) => {
                Some(args[0].clone())
            }
            _ => None,
        }
    };
    let mut target = None;
    for argument in args {
        if let Some(argument) = datetime(argument) {
            match target {
                None => target = argument.data_type,
                Some(seen) if Some(seen) != argument.data_type => target = Some(COMMON_TEMPORAL),
                Some(_) => {}
            }
        }
    }
    let target = target?;
    let DataType::DateTime64 { fsp } = target else {
        return None;
    };
    let mut rewritten = Vec::with_capacity(args.len());
    for argument in args {
        if let Some(argument) = datetime(argument) {
            rewritten.push(if argument.data_type == Some(target) {
                argument
            } else {
                as_common_temporal(argument)
            });
            continue;
        }
        let BoundExprKind::Literal(value) = &argument.kind else {
            return None;
        };
        match value {
            Value::Null => rewritten.push(argument.clone()),
            Value::Utf8(text) => {
                let parsed = TemporalLiteral::parse(text)?;
                // Only the plain spellings, `YYYY-MM-DD` and
                // `YYYY-MM-DD HH:MM:SS`, of a valid day.
                let plain = *text == parsed.canonical(false, 0)
                    || (*text == parsed.canonical(true, 0) && text.len() == 10);
                if !plain || !parsed.is_valid() || parsed.day == 0 || parsed.month == 0 {
                    return None;
                }
                rewritten.push(BoundExpr {
                    kind: BoundExprKind::Literal(Value::Utf8(
                        parsed.canonical(false, usize::from(fsp)),
                    )),
                    data_type: Some(DataType::Utf8),
                    nullable: false,
                });
            }
            _ => return None,
        }
    }
    Some(BoundExpr {
        kind: BoundExprKind::Scalar {
            function: ScalarFunction::Coalesce,
            args: rewritten,
        },
        data_type: Some(target),
        nullable: expr.nullable,
    })
}

/// A text column compared with a calendar value is parsed as DATETIME.
/// Invalid text compares as the zero datetime, while SQL NULL stays NULL.
fn calendar_text_comparand(expr: BoundExpr) -> BoundExpr {
    let nullable = expr.nullable;
    let null_test = BoundExpr {
        data_type: Some(DataType::Boolean),
        nullable: false,
        kind: BoundExprKind::IsNull {
            expr: Box::new(expr.clone()),
            negated: false,
        },
    };
    let parsed = cast_to(as_common_temporal(expr), DataType::Utf8);
    let zero = BoundExpr {
        data_type: Some(DataType::Utf8),
        nullable: false,
        kind: BoundExprKind::Literal(Value::Utf8("0000-00-00 00:00:00.000000".to_owned())),
    };
    let parsed_or_zero = BoundExpr {
        data_type: Some(DataType::Utf8),
        nullable: false,
        kind: BoundExprKind::Scalar {
            function: ScalarFunction::Coalesce,
            args: vec![parsed, zero],
        },
    };
    BoundExpr {
        data_type: Some(DataType::Utf8),
        nullable,
        kind: BoundExprKind::Scalar {
            function: ScalarFunction::If,
            args: vec![
                null_test,
                BoundExpr {
                    data_type: None,
                    nullable: true,
                    kind: BoundExprKind::Literal(Value::Null),
                },
                parsed_or_zero,
            ],
        },
    }
}

/// The list form of [`unify_temporal_operands`]: when an IN or BETWEEN list
/// mixes temporal types, every temporal member is read as DATETIME(6).
fn unify_temporal_list(args: Vec<BoundExpr>) -> Vec<BoundExpr> {
    let first = args
        .iter()
        .find_map(|argument| is_temporal(argument.data_type).then_some(argument.data_type));
    let mixed = args
        .iter()
        .any(|argument| is_temporal(argument.data_type) && Some(argument.data_type) != first);
    // A TIME among DATEs or DATETIMEs is that time on the current date.
    // Beside a number or text each pair compares by its own rule, and the
    // TIME stays the number it reads as.
    // One item in an IN list is the equality, with its column rule.
    let timed = first.is_some()
        && args.iter().any(is_time)
        && args.iter().all(|argument| {
            is_time(argument) || is_temporal(argument.data_type) || argument.data_type.is_none()
        })
        && !matches!(args.as_slice(), [subject, item] if time_column_beside_constant(subject, item));
    if !mixed && !timed {
        return args;
    }
    args.into_iter()
        .map(|argument| {
            if is_temporal(argument.data_type) || (timed && is_time(&argument)) {
                as_common_temporal(argument)
            } else {
                argument
            }
        })
        .collect()
}

/// Integer digits of a TIME read as a number: 838:59:59 is 8385959.
const TIME_NUMBER_DIGITS: u8 = 7;

/// Whole digits of a DATETIME read as a number: YYYYMMDDHHMMSS.
const DATETIME_NUMBER_DIGITS: u8 = 14;

/// DAYNAME exposes a weekday number in implicit numeric contexts. Explicit
/// casts and string-producing wrappers read its label instead; IF delegates
/// the numeric context to its selected branch, while COALESCE materializes text.
fn implicit_day_number(expr: &BoundExpr) -> Option<BoundExpr> {
    let BoundExprKind::Scalar { function, args } = &expr.kind else {
        return None;
    };
    match function {
        ScalarFunction::DayName => Some(cast_to(
            BoundExpr {
                data_type: Some(DataType::Int64),
                nullable: expr.nullable,
                kind: BoundExprKind::Scalar {
                    function: ScalarFunction::DatePart(DatePart::WeekDay),
                    args: vec![args[0].clone()],
                },
            },
            DataType::Float64,
        )),
        ScalarFunction::TextCharset(_, _) | ScalarFunction::Collate { .. } => {
            implicit_day_number(&args[0])
        }
        ScalarFunction::If => {
            let yes = implicit_day_number(&args[1]);
            let no = implicit_day_number(&args[2]);
            if yes.is_none() && no.is_none() {
                return None;
            }
            let mut selected = expr.clone();
            selected.kind = BoundExprKind::Scalar {
                function: ScalarFunction::If,
                args: vec![
                    args[0].clone(),
                    yes.unwrap_or_else(|| args[1].clone()),
                    no.unwrap_or_else(|| args[2].clone()),
                ],
            };
            Some(cast_to(selected, DataType::Float64))
        }
        _ => None,
    }
}

/// A TIME in a numeric context is the number `[-]HHMMSS[.ffffff]` in `MySQL`,
/// at the value's fractional precision: `TIME + 0` is that number.
/// An arithmetic operand read as a number: a TIME, DATE or DATETIME is its
/// digits - HHMMSS, YYYYMMDD and YYYYMMDDHHMMSS[.fraction].
fn temporal_extremum_as_number(expr: BoundExpr) -> BoundExpr {
    // Temporal extrema choose again in a numeric context. Their displayed
    // winner can differ: mixed TIME operands compare as strings for display.
    if let BoundExprKind::Scalar { function, args } = &expr.kind
        && matches!(
            function,
            ScalarFunction::Greatest { .. } | ScalarFunction::Least { .. }
        )
        && args.iter().any(|arg| {
            matches!(
                arg.data_type,
                Some(DataType::Date32 | DataType::DateTime64 { .. } | DataType::Time64 { .. })
            )
        })
    {
        return BoundExpr {
            data_type: Some(DataType::Float64),
            nullable: expr.nullable,
            kind: BoundExprKind::Scalar {
                function: if matches!(function, ScalarFunction::Greatest { .. }) {
                    ScalarFunction::Greatest { decimal: false }
                } else {
                    ScalarFunction::Least { decimal: false }
                },
                args: args
                    .iter()
                    .cloned()
                    .map(|arg| cast_to(temporal_as_number(arg), DataType::Float64))
                    .collect(),
            },
        };
    }
    expr
}

/// A JSON value in arithmetic is the DOUBLE its scalar converts to: a
/// number is its value, a string the number it starts with, `true` 1, and
/// `false`, `null`, an array or an object 0.
pub(super) fn json_as_number(expr: BoundExpr) -> BoundExpr {
    if expr.data_type == Some(DataType::Json) {
        cast_to(expr, DataType::Float64)
    } else {
        expr
    }
}

/// A JSON value as the truth value `NOT`, `AND`, `OR`, `XOR`, `IS TRUE` and
/// a WHERE clause read from it: false for a JSON number that is zero, NULL
/// for NULL, and true for every other document - `false`, `null`, an empty
/// string and an empty array among them. The condition of `IF` and `CASE`
/// reads the value as a number instead (see [`json_as_number`]).
pub(super) fn json_truth(expr: BoundExpr) -> BoundExpr {
    // A TIME is true when it is not zero. Its text is no guide: read as a
    // number, `00:30:00` and `00:00:00.5` both start with a zero.
    let expr = time_as_number(expr);
    if expr.data_type != Some(DataType::Json) {
        return expr;
    }
    let text = |value: &str| BoundExpr {
        kind: BoundExprKind::Literal(Value::Utf8(value.to_owned())),
        data_type: Some(DataType::Utf8),
        nullable: false,
    };
    let truth = |kind: BoundExprKind, nullable: bool| BoundExpr {
        kind,
        data_type: Some(DataType::Boolean),
        nullable,
    };
    let nonzero = truth(
        BoundExprKind::Binary {
            op: BinaryOp::NotEqual,
            left: Box::new(cast_to(expr.clone(), DataType::Float64)),
            right: Box::new(BoundExpr {
                kind: BoundExprKind::Literal(Value::float64(0.0)),
                data_type: Some(DataType::Float64),
                nullable: false,
            }),
        },
        true,
    );
    let missing = truth(
        BoundExprKind::IsNull {
            expr: Box::new(expr.clone()),
            negated: false,
        },
        false,
    );
    let otherwise = function::bind_scalar(
        ScalarFunction::If,
        vec![
            missing,
            BoundExpr {
                kind: BoundExprKind::Literal(Value::Null),
                data_type: None,
                nullable: true,
            },
            truth(BoundExprKind::Literal(Value::Boolean(true)), false),
        ],
    );
    function::bind_scalar(ScalarFunction::JsonType, vec![expr.clone()])
        .and_then(|kind| {
            function::bind_scalar(
                ScalarFunction::InList { negated: false },
                vec![
                    kind,
                    text("INTEGER"),
                    text("DOUBLE"),
                    text("DECIMAL"),
                    text("UNSIGNED INTEGER"),
                ],
            )
        })
        .and_then(|number| {
            function::bind_scalar(ScalarFunction::If, vec![number, nonzero, otherwise?])
        })
        .unwrap_or(expr)
}

fn temporal_as_number(expr: BoundExpr) -> BoundExpr {
    let expr = temporal_extremum_as_number(expr);
    if let Some(number) = implicit_day_number(&expr) {
        return number;
    }
    // The TIME-valued functions answer text; from integer arguments their
    // TIME has whole seconds.
    if let BoundExprKind::Scalar { function, args } = &expr.kind
        && matches!(
            function,
            ScalarFunction::SecToTime
                | ScalarFunction::AddTime
                | ScalarFunction::SubTime
                | ScalarFunction::TimeDiff
        )
        && expr.data_type == Some(DataType::Utf8)
        && args.iter().all(|argument| {
            matches!(
                argument.data_type.map(DataType::storage_type),
                Some(DataType::Int64 | DataType::UInt64)
            )
        })
    {
        return time_as_number(cast_to(expr, DataType::Time64 { fsp: 0 }));
    }
    // From TIME text their result is a TIME too, so `ADDTIME('01:00:00',
    // '00:30:00') * 2` counts 13000 twice rather than the text's leading 1.
    if let BoundExprKind::Scalar { function, args } = &expr.kind
        && matches!(function, ScalarFunction::AddTime | ScalarFunction::SubTime)
        && expr.data_type == Some(DataType::Utf8)
        && let Some(fsp) = args
            .iter()
            .map(function::time_literal_precision)
            .collect::<Option<Vec<_>>>()
            .and_then(|precisions| precisions.into_iter().max())
    {
        // The result is still text to MySQL, so the number it reads from
        // it is a double.
        return cast_to(
            time_as_number(cast_to(expr, DataType::Time64 { fsp })),
            DataType::Float64,
        );
    }
    match expr.data_type {
        Some(DataType::Date32 | DataType::DateTime64 { fsp: 0 }) => cast_to(expr, DataType::Int64),
        Some(DataType::DateTime64 { fsp }) => cast_to(
            expr,
            DataType::Decimal {
                precision: DATETIME_NUMBER_DIGITS + fsp,
                scale: fsp,
            },
        ),
        _ => time_as_number(expr),
    }
}

pub(super) fn time_as_number(expr: BoundExpr) -> BoundExpr {
    match expr.data_type {
        Some(DataType::Time64 { fsp: 0 }) => cast_to(expr, DataType::Int64),
        Some(DataType::Time64 { fsp }) => cast_to(
            expr,
            DataType::Decimal {
                precision: TIME_NUMBER_DIGITS + fsp,
                scale: fsp,
            },
        ),
        _ => expr,
    }
}

/// Typed TIME operands compare numerically. A remaining text operand uses
/// lexical comparison; only a column's constant bounds convert to TIME.
fn unify_time_operands(left: BoundExpr, right: BoundExpr) -> (BoundExpr, BoundExpr) {
    let right = time_column_constant(&left, right);
    let left = time_column_constant(&right, left);
    if (is_time(&left) && is_plain_text(&right)) || (is_time(&right) && is_plain_text(&left)) {
        (time_as_text(left), time_as_text(right))
    } else if is_time(&left) || is_time(&right) {
        (time_comparand(left), time_comparand(right))
    } else {
        (left, right)
    }
}

/// The list form of [`unify_time_operands`], for IN and BETWEEN.
fn unify_time_list(args: Vec<BoundExpr>) -> Vec<BoundExpr> {
    let target = args
        .iter()
        .find(|arg| is_time(arg) && matches!(arg.kind, BoundExprKind::Column(_)))
        .cloned();
    let args = if let Some(target) = target {
        args.into_iter()
            .map(|arg| time_column_constant(&target, arg))
            .collect()
    } else {
        args
    };
    if args.iter().any(is_time)
        && args.iter().any(is_plain_text)
        && args
            .iter()
            .all(|arg| is_time(arg) || is_plain_text(arg) || arg.data_type.is_none())
    {
        args.into_iter().map(time_as_text).collect()
    } else if args.iter().any(is_time) {
        args.into_iter().map(time_comparand).collect()
    } else {
        args
    }
}

/// A TIME column compares untyped constant bounds at its declared precision.
/// A typed TIME operand retains its own precision, including fractions.
fn time_column_constant(target: &BoundExpr, operand: BoundExpr) -> BoundExpr {
    fn constant(expr: &BoundExpr) -> bool {
        match &expr.kind {
            BoundExprKind::Literal(_) => true,
            BoundExprKind::Unary { expr, .. } => constant(expr),
            BoundExprKind::Scalar {
                function:
                    ScalarFunction::Cast(_)
                    | ScalarFunction::DeclaredCast { .. }
                    | ScalarFunction::TextCharset(_, _)
                    | ScalarFunction::DecodeText(_)
                    | ScalarFunction::CoerceText(_)
                    | ScalarFunction::Collate { .. },
                args,
            } => args.iter().all(constant),
            _ => false,
        }
    }
    // A text constant that is exactly a TIME compares as that TIME, rounded
    // to the column's precision; one MySQL would have to cut or clamp to
    // read as a TIME stays text, and the column is compared with it as text.
    if matches!(target.kind, BoundExprKind::Column(_))
        && let Some(DataType::Time64 { fsp }) = target.data_type
        && let BoundExprKind::Literal(Value::Utf8(text)) = &operand.kind
        && is_plain_text(&operand)
    {
        let exact = pintail_types::exact_time_text(text)
            .as_deref()
            .and_then(pintail_types::parse_time_micros)
            .map(|micros| {
                pintail_types::format_time_micros(
                    pintail_types::round_micros_to_fsp(micros, fsp),
                    fsp,
                )
            });
        return match exact {
            Some(time) => BoundExpr {
                kind: BoundExprKind::Literal(Value::Utf8(time)),
                data_type: Some(DataType::Time64 { fsp }),
                nullable: false,
            },
            None => operand,
        };
    }
    if matches!(target.kind, BoundExprKind::Column(_))
        && let Some(DataType::Time64 { fsp }) = target.data_type
        && !is_time(&operand)
        && constant(&operand)
    {
        cast_to(operand, DataType::Time64 { fsp })
    } else {
        operand
    }
}

fn is_time(expr: &BoundExpr) -> bool {
    matches!(expr.data_type, Some(DataType::Time64 { .. }))
}

fn time_as_text(expr: BoundExpr) -> BoundExpr {
    if is_time(&expr) {
        cast_to(expr, DataType::Utf8)
    } else {
        expr
    }
}

fn time_comparand(expr: BoundExpr) -> BoundExpr {
    if is_plain_text(&expr) {
        time_as_number(cast_to(expr, DataType::Time64 { fsp: 6 }))
    } else {
        time_as_number(expr)
    }
}

fn as_common_temporal(expr: BoundExpr) -> BoundExpr {
    if expr.data_type == Some(COMMON_TEMPORAL) {
        expr
    } else {
        cast_to(expr, COMMON_TEMPORAL)
    }
}

/// Text an ENUM or SET column carries compares by its own rules.
fn is_plain_text(expr: &BoundExpr) -> bool {
    expr.data_type == Some(DataType::Utf8)
        && !matches!(&expr.kind, BoundExprKind::Column(column) if column.enum_labels.is_some())
}

/// A DECIMAL compared with text compares as a double in `MySQL`, the text
/// read by its numeric prefix. Both travel as text here, so compared as
/// written `99.00 > '100.5x'` held; the text side is read as a double, and
/// the comparison then reads the DECIMAL as one too.
fn text_as_number(left: BoundExpr, right: BoundExpr) -> (BoundExpr, BoundExpr) {
    let numeric = |expr: &BoundExpr| {
        matches!(expr.data_type, Some(DataType::Decimal { .. }))
            || matches!(
                expr.data_type.map(DataType::storage_type),
                Some(DataType::Boolean | DataType::Int64 | DataType::UInt64 | DataType::Float64)
            )
    };
    let left = if numeric(&right) {
        implicit_day_number(&left).unwrap_or(left)
    } else {
        left
    };
    let right = if numeric(&left) {
        implicit_day_number(&right).unwrap_or(right)
    } else {
        right
    };
    let decimal = |expr: &BoundExpr| matches!(expr.data_type, Some(DataType::Decimal { .. }));
    if decimal(&left) && is_plain_text(&right) {
        (left, cast_to(right, DataType::Float64))
    } else if is_plain_text(&left) && decimal(&right) {
        (cast_to(left, DataType::Float64), right)
    } else {
        (left, right)
    }
}

/// IN and BETWEEN compare their whole list under one type in `MySQL`: when a
/// DECIMAL shares it with text or a floating-point number, every member
/// compares as a double. Compared pair by pair instead, the DECIMAL members
/// met each other as text and `7.00 IN ('x', 7.0)` failed.
/// True where this operand is a number for comparison-typing purposes.
fn compares_as_number(expr: &BoundExpr) -> bool {
    exact_numeric_type(expr.data_type)
        || matches!(expr.data_type, Some(DataType::Float32 | DataType::Float64))
}

/// A number compared with a string compares as a double, both sides cast.
///
/// This is `MySQL`'s ordinary rule for the pair. What hides it is that the
/// two most common places to write such a comparison - `WHERE id = '1'` and
/// `id IN ('1')` - are the ones `MySQL` optimizes, converting the constant to
/// the column's own exact type while preparing. A simple `CASE x WHEN ...`
/// gets no such conversion, so it is the plain rule that applies there, and
/// above 2^53 a double stops telling neighbouring integers apart: `MySQL`
/// answers the first branch for three different ids where an exact
/// comparison answers a different branch for each.
fn number_and_text_as_double(left: BoundExpr, right: BoundExpr) -> (BoundExpr, BoundExpr) {
    if compares_as_number(&left) && is_plain_text(&right) {
        return (
            cast_to(left, DataType::Float64),
            cast_to(right, DataType::Float64),
        );
    }
    if is_plain_text(&left) && compares_as_number(&right) {
        return (
            cast_to(left, DataType::Float64),
            cast_to(right, DataType::Float64),
        );
    }
    (left, right)
}

fn numeric_list_as_double(args: Vec<BoundExpr>) -> Vec<BoundExpr> {
    let decimal = |expr: &BoundExpr| matches!(expr.data_type, Some(DataType::Decimal { .. }));
    let inexact = |expr: &BoundExpr| {
        is_plain_text(expr) || matches!(expr.data_type, Some(DataType::Float32 | DataType::Float64))
    };
    if !(args.iter().any(decimal) && args.iter().any(inexact)) {
        return args;
    }
    args.into_iter()
        .map(|argument| {
            if decimal(&argument) || is_plain_text(&argument) {
                cast_to(argument, DataType::Float64)
            } else {
                argument
            }
        })
        .collect()
}

/// A temporal operand compared with a literal compares as the temporal
/// type in `MySQL`: the literal is read as a date or datetime first. The
/// executor compares these values in their canonical text, byte for byte,
/// so a literal written any other way - a date-only bound against a
/// DATETIME, `'2024-3-1'`, a zero fraction, the integer `20240301` - has to
/// arrive in that form, or the comparison silently asks about a different
/// string and answers wrongly. Anything that is not such a literal comes
/// back unchanged; a literal shaped like a date that names an impossible
/// one is refused against a column, as `MySQL` refuses it.
/// A constant compared with a YEAR column is first read as a year, the way
/// the column itself would store it: 10 is 2010, 99 is 1999, a fraction
/// rounds, and the text '0' is 2000 where the number 0 is the zero year.
/// A constant no year can hold is compared as written.
pub(super) fn year_constant_operand(target: &BoundExpr, operand: BoundExpr) -> BoundExpr {
    if target.data_type != Some(DataType::Year) || !matches!(target.kind, BoundExprKind::Column(_))
    {
        return operand;
    }
    let two_digit = |number: u64| match number {
        0..=69 => Some(number + 2000),
        70..=99 => Some(number + 1900),
        1901..=2155 => Some(number),
        _ => None,
    };
    // The number 0 is the zero year; only the text '0' is 2000.
    let number_year = |number: u64| {
        if number == 0 {
            Some(0)
        } else {
            two_digit(number)
        }
    };
    let year = match crate::text_charset::literal_value(&operand).as_deref() {
        Some(Value::Int64(number)) => u64::try_from(*number).ok().and_then(number_year),
        Some(Value::UInt64(number)) => number_year(*number),
        Some(Value::Float64(number)) => rounded_year(number.get()).and_then(number_year),
        Some(Value::Utf8(text)) if operand.data_type == Some(DataType::Utf8) => {
            let digits = text.trim_matches(' ');
            if digits.is_empty()
                || digits.len() > 4
                || !digits.bytes().all(|byte| byte.is_ascii_digit())
            {
                None
            } else {
                match digits.parse::<u64>() {
                    Ok(0) if text.len() == 4 => Some(0),
                    Ok(number) => two_digit(number),
                    Err(_) => None,
                }
            }
        }
        Some(Value::Utf8(text)) if matches!(operand.data_type, Some(DataType::Decimal { .. })) => {
            text.parse::<f64>()
                .ok()
                .and_then(rounded_year)
                .and_then(number_year)
        }
        _ => None,
    };
    match year {
        Some(year) => BoundExpr {
            kind: BoundExprKind::Literal(Value::UInt64(year)),
            data_type: Some(DataType::UInt64),
            nullable: false,
        },
        None => operand,
    }
}

/// A fractional constant as the whole number a YEAR column rounds it to.
fn rounded_year(number: f64) -> Option<u64> {
    let rounded = number.round();
    if !(0.0..=2155.0).contains(&rounded) {
        return None;
    }
    format!("{rounded:.0}").parse().ok()
}

fn canonical_literal_operand(
    target: &BoundExpr,
    operand: BoundExpr,
) -> Result<BoundExpr, BindError> {
    canonical_operand(target, operand, true)
}

/// One of several values in an IN list, where `MySQL` compares text that
/// cannot start a date as it is written and does not refuse it.
pub(super) fn canonical_list_operand(
    target: &BoundExpr,
    operand: BoundExpr,
) -> Result<BoundExpr, BindError> {
    canonical_operand(target, operand, false)
}

fn canonical_operand(
    target: &BoundExpr,
    operand: BoundExpr,
    shapeless: bool,
) -> Result<BoundExpr, BindError> {
    let date_only = match target.data_type {
        Some(DataType::Date32) => true,
        Some(DataType::DateTime64 { .. }) => false,
        target_type if exact_numeric_type(target_type) => {
            if matches!(target.kind, BoundExprKind::Column(_))
                && !matches!(target_type, Some(DataType::Decimal { .. }))
                && operand.data_type == Some(DataType::Utf8)
                && let Some(value) = integer_string_constant(&operand)
            {
                return Ok(value);
            }
            // A DECIMAL literal travels as text and is no string: it keeps
            // its exact type, and the comparison stays an exact one. Read
            // as a string here, `amount > 998.50` compared doubles - which
            // cannot tell apart two decimals of more than fifteen digits
            // that differ in their last - and left every packed kernel for
            // the row path, each value spelled as text and parsed again.
            if matches!(operand.data_type, Some(DataType::Decimal { .. })) {
                return Ok(operand);
            }
            return Ok(numeric_literal(operand));
        }
        _ => return Ok(operand),
    };
    let fsp = match target.data_type {
        Some(DataType::DateTime64 { fsp }) => fsp,
        _ => 0,
    };
    // Against a column `MySQL` raises ERROR 1525 for text no date can be
    // read from; against an expression such as `DATE(c)` it compares and
    // matches nothing, which the text left as written already does.
    let strict = matches!(target.kind, BoundExprKind::Column(_))
        || target.session_timestamp_source().is_some();
    let literal = crate::text_charset::literal_value(&operand);
    let text = match literal.as_deref() {
        Some(Value::Utf8(text)) => text.clone(),
        Some(Value::Int64(number)) if *number > 0 => number.to_string(),
        Some(Value::UInt64(number)) => number.to_string(),
        // Text that is constant without being written out - a function of
        // constants, a user variable, a scalar subquery - is compared by
        // the same rule once its value is known: the bound is computed
        // where it is evaluated, and the other operand stays as it is.
        _ if is_plain_text(&operand) && reads_no_row(&operand) => {
            return Ok(BoundExpr {
                nullable: operand.nullable,
                data_type: Some(DataType::Utf8),
                kind: BoundExprKind::Scalar {
                    function: ScalarFunction::CalendarBound {
                        date_only,
                        fsp,
                        strict,
                        shapeless,
                    },
                    args: vec![operand],
                },
            });
        }
        _ => return Ok(operand),
    };
    // A written number is never shapeless text.
    let shapeless = shapeless && matches!(literal.as_deref(), Some(Value::Utf8(_)));
    match calendar_comparison_text(&text, date_only, fsp, strict, shapeless) {
        Ok(Some(canonical)) => Ok(BoundExpr {
            kind: BoundExprKind::Literal(Value::Utf8(canonical)),
            data_type: Some(DataType::Utf8),
            nullable: false,
        }),
        Ok(None) => Ok(operand),
        Err(message) => Err(BindError::UnsupportedExpression(message)),
    }
}

/// The text `text` is compared under beside a DATE (`date_only`) or a
/// DATETIME of `fsp` fraction digits: read as a DATETIME, a seventh
/// fraction digit rounding the sixth, and spelled the way such a column
/// prints - a date alone where it names a day's first instant, the
/// column's fraction digits where it needs no more - so the column is
/// compared as it stands. `Ok(None)` leaves the text as written; an error
/// carries the message for text no date can be read from. A `strict`
/// comparison refuses text with the shape of a date that names none, and
/// one that also refuses `shapeless` text refuses what cannot start a
/// date at all, as `MySQL` does against a column (ERROR 1525).
///
/// # Errors
///
/// Returns the refusal's message.
pub fn calendar_comparison_text(
    text: &str,
    date_only: bool,
    fsp: u8,
    strict: bool,
    shapeless: bool,
) -> Result<Option<String>, String> {
    let incorrect = |text: &str| {
        format!(
            "incorrect {} value: '{text}'",
            if date_only { "DATE" } else { "DATETIME" }
        )
    };
    // No date starts with anything but a digit.
    if strict
        && shapeless
        && !text
            .trim_start()
            .starts_with(|first: char| first.is_ascii_digit())
    {
        return Err(incorrect(text));
    }
    let text = microsecond_temporal_bound(text).unwrap_or_else(|| text.to_owned());
    let Some(parsed) = TemporalLiteral::parse_comparison(&text).map_err(|()| incorrect(&text))?
    else {
        return Ok(None);
    };
    if !parsed.is_valid() {
        return if strict {
            Err(incorrect(&text))
        } else {
            Ok(None)
        };
    }
    Ok(Some(parsed.canonical(date_only, usize::from(fsp))))
}

/// Integer columns can absorb an integer string constant without losing bits.
/// Computed numeric expressions retain the ordinary floating comparison domain.
fn integer_string_constant(operand: &BoundExpr) -> Option<BoundExpr> {
    let literal = crate::text_charset::literal_value(operand)?;
    let Value::Utf8(text) = literal.as_ref() else {
        return None;
    };
    let value = text
        .trim()
        .parse::<i64>()
        .map(Value::Int64)
        .ok()
        .or_else(|| text.trim().parse::<u64>().map(Value::UInt64).ok())?;
    Some(BoundExpr {
        data_type: value.data_type(),
        nullable: false,
        kind: BoundExprKind::Literal(value),
    })
}

/// A numeric expression compared with a string uses the floating domain,
/// however the string is spelled: `'9007199254740992'` and
/// `'9007199254740992x'` meet a BIGINT the same way. A literal that is a plain
/// number is read as that double here; any other text is read by its numeric
/// prefix where it is compared. The DECIMAL carrier is text, so compared as
/// written `balance > '100.5'` would have compared strings.
fn numeric_literal(operand: BoundExpr) -> BoundExpr {
    let literal = crate::text_charset::literal_value(&operand);
    let Some(Value::Utf8(text)) = literal.as_deref() else {
        return operand;
    };
    let number = text.trim();
    let unsigned = number.strip_prefix(['-', '+']).unwrap_or(number);
    let (integer, fraction) = unsigned.split_once('.').unwrap_or((unsigned, "0"));
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(integer) || !digits(fraction) {
        return operand;
    }
    match number.parse::<f64>() {
        Ok(value) => BoundExpr {
            kind: BoundExprKind::Literal(Value::float64(value)),
            data_type: Some(DataType::Float64),
            nullable: false,
        },
        Err(_) => operand,
    }
}

fn exact_numeric_type(data_type: Option<DataType>) -> bool {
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
                | DataType::Decimal { .. }
        )
    )
}

/// The one value a table-free subquery of a single plain expression answers
/// with, when it can be read in place.
///
/// `(SELECT c)` with no FROM, WHERE, grouping, ordering or limit returns
/// exactly one row holding `c`, so it is `c` - bound in the scope that
/// holds it. Bound as a subquery instead, a column two levels out was
/// beyond its reach: `HAVING (SELECT c)` inside a projection subquery of
/// an outer `GROUP BY c` failed with an unknown column. A function call
/// keeps the subquery, since an aggregate there would count the one row.
fn single_row_expression(query: &Query) -> Option<&Expr> {
    if query.with.is_some()
        || query.order_by.is_some()
        || query.limit_clause.is_some()
        || query.fetch.is_some()
        || !query.locks.is_empty()
    {
        return None;
    }
    let SetExpr::Select(select) = query.body.as_ref() else {
        return None;
    };
    let grouped = !matches!(
        &select.group_by,
        GroupByExpr::Expressions(expressions, modifiers) if expressions.is_empty() && modifiers.is_empty()
    );
    if !select.from.is_empty()
        || select.selection.is_some()
        || grouped
        || select.having.is_some()
        || select.distinct.is_some()
        || select.into.is_some()
    {
        return None;
    }
    let [SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. }] =
        select.projection.as_slice()
    else {
        return None;
    };
    let mut plain = true;
    let flow: std::ops::ControlFlow<()> = sqlparser::ast::visit_expressions(expr, |node| {
        plain &= !matches!(
            node,
            Expr::Function(_) | Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. }
        );
        std::ops::ControlFlow::Continue(())
    });
    debug_assert!(flow.is_continue());
    plain.then_some(expr)
}

/// The one item of a FROM-less `(SELECT ...)` whose aggregates all read a
/// column, when it can be read in place.
///
/// With no FROM of its own the subquery has no column to offer, so a column
/// inside one of its aggregates belongs to the query outside, and that makes
/// the aggregate the outer query's: `SELECT (SELECT SUM(c)) FROM t` is
/// `SELECT SUM(c) FROM t`. The caller asks only where the outer query can
/// aggregate - its select list, HAVING and ORDER BY. An aggregate that reads
/// no column (`COUNT(*)`) is the subquery's own, over its one row, and keeps
/// the subquery; so does anything nested or windowed.
fn outer_aggregate_expression(query: &Query) -> Option<&Expr> {
    if query.with.is_some()
        || query.order_by.is_some()
        || query.limit_clause.is_some()
        || query.fetch.is_some()
        || !query.locks.is_empty()
    {
        return None;
    }
    let SetExpr::Select(select) = query.body.as_ref() else {
        return None;
    };
    let grouped = !matches!(
        &select.group_by,
        GroupByExpr::Expressions(expressions, modifiers) if expressions.is_empty() && modifiers.is_empty()
    );
    // `FROM DUAL` is no table either.
    let from_nothing = match select.from.as_slice() {
        [] => true,
        [only] => {
            only.joins.is_empty()
                && matches!(&only.relation, TableFactor::Table { name, alias: None, args: None, .. }
                    if name.to_string().eq_ignore_ascii_case("DUAL"))
        }
        _ => false,
    };
    if !from_nothing
        || select.selection.is_some()
        || grouped
        || select.having.is_some()
        || select.distinct.is_some()
        || select.into.is_some()
    {
        return None;
    }
    let [SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. }] =
        select.projection.as_slice()
    else {
        return None;
    };
    // A subquery that is nothing but another one is that one.
    let mut item = expr;
    while let Expr::Nested(inner) = item {
        item = inner;
    }
    if let Expr::Subquery(inner) = item {
        return outer_aggregate_expression(inner);
    }
    let mut aggregates = 0_usize;
    let mut in_place = true;
    let flow: std::ops::ControlFlow<()> = sqlparser::ast::visit_expressions(expr, |node| {
        match node {
            Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } => in_place = false,
            Expr::Function(function) if function.over.is_some() => in_place = false,
            Expr::Function(function) if aggregate_function_name(function).is_some() => {
                aggregates += 1;
                in_place &= names_a_column(node);
            }
            _ => {}
        }
        std::ops::ControlFlow::Continue(())
    });
    debug_assert!(flow.is_continue());
    (in_place && aggregates > 0).then_some(expr)
}

/// An introducer labels literal bytes; it does not transcode connection text.
fn bind_introducer(prefix: &str, literal: BoundExpr) -> Result<BoundExpr, BindError> {
    let charset = prefix
        .strip_prefix('_')
        .unwrap_or(prefix)
        .to_ascii_lowercase();
    let refuse = || {
        Err(BindError::UnsupportedExpression(format!(
            "character set introducer {prefix}"
        )))
    };
    let BoundExprKind::Literal(value) = &literal.kind else {
        return refuse();
    };
    let encoded;
    let bytes = match value {
        Value::Utf8(text) => {
            encoded = crate::text_charset::session_client_character_set().encode(text);
            encoded.as_slice()
        }
        Value::Binary(bytes) => bytes.as_slice(),
        Value::Null => return Ok(literal),
        _ => return refuse(),
    };
    if let Some(encoding) = pintail_types::CharacterSet::from_name(&charset) {
        if encoding == pintail_types::CharacterSet::Tis620 {
            return Ok(crate::text_charset::wrap(
                BoundExpr {
                    data_type: Some(DataType::Binary),
                    nullable: false,
                    kind: BoundExprKind::Literal(Value::Binary(bytes.to_vec())),
                },
                ScalarFunction::RawText(encoding, crate::bound::NamedCollation::Tis620ThaiCi),
                DataType::Utf8,
            ));
        }
        if encoding.minimum_width() == 1 {
            let text = match encoding.decode(bytes) {
                Some(text) => text,
                // Bytes that do not spell UTF-8 behind a UTF-8 introducer -
                // a latin1 connection sending `÷` - MySQL accepts with a
                // warning; two literals of the same bytes still compare equal.
                None if matches!(charset.as_str(), "utf8" | "utf8mb3" | "utf8mb4") => {
                    String::from_utf8_lossy(bytes).into_owned()
                }
                None => return refuse(),
            };
            return Ok(crate::text_charset::wrap(
                BoundExpr {
                    data_type: Some(DataType::Utf8),
                    nullable: false,
                    kind: BoundExprKind::Literal(Value::Utf8(text)),
                },
                ScalarFunction::TextCharset(
                    encoding,
                    crate::bound::NamedCollation::from_name(encoding.default_collation())
                        .expect("supported encoding collation"),
                ),
                DataType::Utf8,
            ));
        }
        let width = encoding.minimum_width();
        let mut padded = vec![0; (width - bytes.len() % width) % width];
        padded.extend_from_slice(bytes);
        if encoding.converted_bytes(&padded).is_none() {
            return refuse();
        }
        return Ok(crate::text_charset::wrap(
            BoundExpr {
                data_type: Some(DataType::Binary),
                nullable: false,
                kind: BoundExprKind::Literal(Value::Binary(padded)),
            },
            ScalarFunction::DecodeText(encoding),
            DataType::Utf8,
        ));
    }
    let value = match charset.as_str() {
        "binary" => Value::Binary(bytes.to_vec()),
        // As above: bytes that do not spell UTF-8 are accepted, not refused.
        "utf8mb4" | "utf8mb3" | "utf8" => Value::Utf8(String::from_utf8_lossy(bytes).into_owned()),
        // A wide set never spells ASCII as ASCII; every other set does.
        "ucs2" | "utf16" | "utf16le" | "utf32" => return refuse(),
        _ if bytes.is_ascii() => Value::Utf8(String::from_utf8_lossy(bytes).into_owned()),
        _ => return refuse(),
    };
    Ok(BoundExpr {
        data_type: value.data_type(),
        nullable: false,
        kind: BoundExprKind::Literal(value),
    })
}

// Comparisons read temporal constants at the engine's microsecond precision,
// independently of the stored column's fractional precision.
fn microsecond_temporal_bound(text: &str) -> Option<String> {
    let (whole, fraction) = text.rsplit_once('.')?;
    if fraction.len() <= 6 || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let parsed = TemporalLiteral::parse(&format!("{whole}.{}", &fraction[..6]))?;
    if !parsed.is_valid() {
        return None;
    }
    let canonical = parsed.canonical(false, 6);
    let mut micros = pintail_types::parse_datetime_micros(&canonical)?;
    if !crate::session_parse_mode().time_truncate_fractional && fraction.as_bytes()[6] >= b'5' {
        micros = micros.checked_add(1)?;
    }
    pintail_types::format_datetime_micros(micros, 6)
}

/// A date or datetime literal in one of the spellings `MySQL` reads:
/// `YYYY-M-D`, optionally followed by `[ T]H:M[:S[.fraction]]`, with any one
/// punctuation character between date parts, or the digit runs `YYYYMMDD`
/// and `YYYYMMDDHHMMSS`.
struct TemporalLiteral {
    year: u32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    /// Fraction digits as written, trailing zeros removed.
    fraction: String,
}

/// Whether `text` is exactly a `+HH:MM` or `-HH:MM` offset.
fn time_zone_offset(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 6
        && matches!(bytes[0], b'+' | b'-')
        && bytes[1..3].iter().all(u8::is_ascii_digit)
        && bytes[3] == b':'
        && bytes[4..6].iter().all(u8::is_ascii_digit)
}

impl TemporalLiteral {
    /// Comparisons consume a calendar prefix even when trailing text remains.
    /// Once a numeric field begins, an invalid field must not fall back to a
    /// shorter valid date or to a lexical string comparison.
    fn parse_comparison(text: &str) -> Result<Option<Self>, ()> {
        fn digits<'a>(remaining: &mut &'a str, width: usize) -> Result<&'a str, ()> {
            let count = remaining.bytes().take_while(u8::is_ascii_digit).count();
            if count == 0 || count > width {
                return Err(());
            }
            let result = &remaining[..count];
            *remaining = &remaining[count..];
            Ok(result)
        }
        fn separators(remaining: &mut &str, clock: bool) -> bool {
            let before = remaining.len();
            *remaining = remaining.trim_start_matches(|character: char| {
                character.is_ascii_punctuation()
                    || (clock && (character.is_ascii_whitespace() || character == 'T'))
            });
            remaining.len() < before
        }
        if let Some(parsed) = Self::parse(text) {
            return Ok(Some(parsed));
        }
        let mut remaining = text.trim();
        let year_digits = remaining.bytes().take_while(u8::is_ascii_digit).count();
        if year_digits == 0
            || year_digits > 4
            || !remaining
                .as_bytes()
                .get(year_digits)
                .is_some_and(u8::is_ascii_punctuation)
        {
            return Ok(None);
        }
        let written_year = digits(&mut remaining, 4)?;
        let mut year = written_year.parse::<u32>().map_err(|_| ())?;
        if written_year.len() <= 2 {
            year += if year < 70 { 2000 } else { 1900 };
        }
        if !separators(&mut remaining, false) {
            return Ok(None);
        }
        let month = digits(&mut remaining, 2)?.parse().map_err(|_| ())?;
        if !separators(&mut remaining, false) {
            return Ok(None);
        }
        let day = digits(&mut remaining, 2)?.parse().map_err(|_| ())?;
        // Zero calendar components retain the existing literal comparison
        // path; they are not invalid civil dates to reject here.
        if year == 0 || month == 0 || day == 0 {
            return Ok(None);
        }
        let mut clock = [0; 3];
        for part in &mut clock {
            if !separators(&mut remaining, true)
                || !remaining.as_bytes().first().is_some_and(u8::is_ascii_digit)
            {
                break;
            }
            *part = digits(&mut remaining, 2)?.parse().map_err(|_| ())?;
        }
        let fraction = remaining.strip_prefix('.').map_or("", |fraction| {
            let count = fraction.bytes().take_while(u8::is_ascii_digit).count();
            &fraction[..count]
        });
        // A trailing time-zone offset (`+03:30`, `-14:00`) is part of the value,
        // not trailing text: the instant it names depends on it. Consuming the
        // prefix alone compared the clock as if written in the session zone,
        // so the literal goes to the comparison that applies the offset.
        let after_fraction = remaining
            .strip_prefix('.')
            .map_or(remaining, |rest| &rest[fraction.len()..])
            .trim();
        if time_zone_offset(after_fraction) {
            return Ok(None);
        }
        let literal = Self {
            year,
            month,
            day,
            hour: clock[0],
            minute: clock[1],
            second: clock[2],
            fraction: fraction.trim_end_matches('0').into(),
        };
        if let Some(rounded) = microsecond_temporal_bound(&literal.canonical(false, 6)) {
            return Ok(Self::parse(&rounded));
        }
        Ok(Some(literal))
    }

    fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.bytes().all(|byte| byte.is_ascii_digit()) {
            let digits = |range: std::ops::Range<usize>| text.get(range)?.parse::<u32>().ok();
            // A run of digits names its parts by how many there are, and the
            // short forms carry a two-digit year on the same 70 pivot the
            // rest of this file uses. Reading only the four-digit-year widths
            // refused every short one: `CAST(200012010000 AS DATETIME)` is
            // `2020-00-12 01:00:00` to MySQL - a zero month, which is legal
            // where no zero-date mode forbids it - and answered NULL here.
            return match text.len() {
                6 | 12 => Some(Self {
                    year: digits(0..2).map(|year| year + if year < 70 { 2000 } else { 1900 })?,
                    month: digits(2..4)?,
                    day: digits(4..6)?,
                    hour: if text.len() == 12 { digits(6..8)? } else { 0 },
                    minute: if text.len() == 12 { digits(8..10)? } else { 0 },
                    second: if text.len() == 12 { digits(10..12)? } else { 0 },
                    fraction: String::new(),
                }),
                8 | 14 => Some(Self {
                    year: digits(0..4)?,
                    month: digits(4..6)?,
                    day: digits(6..8)?,
                    hour: if text.len() == 14 { digits(8..10)? } else { 0 },
                    minute: if text.len() == 14 { digits(10..12)? } else { 0 },
                    second: if text.len() == 14 { digits(12..14)? } else { 0 },
                    fraction: String::new(),
                }),
                _ => None,
            };
        }
        let (date, time) = match text.find([' ', 'T']) {
            Some(split) => (&text[..split], Some(text[split + 1..].trim_start())),
            None => (text, None),
        };
        if !date.as_bytes().first().is_some_and(u8::is_ascii_digit)
            || !date.as_bytes().last().is_some_and(u8::is_ascii_digit)
        {
            return None;
        }
        let parts = date
            .split(|character: char| character.is_ascii_punctuation())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>();
        let number = |part: &str, widths: std::ops::RangeInclusive<usize>| {
            (widths.contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| part.parse::<u32>().ok())
                .flatten()
        };
        let [year, month, day] = parts.as_slice() else {
            return None;
        };
        let parsed_year = number(year, 1..=4)?;
        let parsed_year = if year.len() <= 2 {
            parsed_year + if parsed_year < 70 { 2000 } else { 1900 }
        } else {
            parsed_year
        };
        let mut literal = Self {
            year: parsed_year,
            month: number(month, 1..=2)?,
            day: number(day, 1..=2)?,
            hour: 0,
            minute: 0,
            second: 0,
            fraction: String::new(),
        };
        if let Some(time) = time {
            let (clock, fraction) = match time.split_once('.') {
                Some((clock, fraction)) => (clock, Some(fraction)),
                None => (time, None),
            };
            let pieces = clock.split(':').collect::<Vec<_>>();
            if !(2..=3).contains(&pieces.len()) {
                return None;
            }
            literal.hour = number(pieces[0], 1..=2)?;
            literal.minute = number(pieces[1], 1..=2)?;
            literal.second = match pieces.get(2) {
                Some(second) => number(second, 1..=2)?,
                None => 0,
            };
            if let Some(fraction) = fraction {
                if fraction.is_empty()
                    || fraction.len() > 6
                    || !fraction.bytes().all(|byte| byte.is_ascii_digit())
                    || pieces.len() != 3
                {
                    return None;
                }
                fraction
                    .trim_end_matches('0')
                    .clone_into(&mut literal.fraction);
            }
        }
        // A zero date is a value of its own in MySQL, not a calendar date;
        // it keeps its original spelling.
        (literal.year != 0 && literal.month != 0 && literal.day != 0).then_some(literal)
    }

    fn is_valid(&self) -> bool {
        let leap = self.year.is_multiple_of(4)
            && (!self.year.is_multiple_of(100) || self.year.is_multiple_of(400));
        let days = match self.month {
            2 if leap => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            1..=12 => 31,
            _ => return false,
        };
        self.day <= days && self.hour < 24 && self.minute < 60 && self.second < 60
    }

    /// The column's canonical text. A DATE target keeps the time only when
    /// it is not midnight - `MySQL` compares a DATE as midnight of its day -
    /// and a DATETIME target pads the fraction to its declared digits, or
    /// keeps every significant digit when there are more: byte order over
    /// these digits is numeric order once no shorter form hides a zero.
    fn canonical(&self, date_only: bool, fsp: usize) -> String {
        let date = format!("{:04}-{:02}-{:02}", self.year, self.month, self.day);
        let midnight = self.hour == 0 && self.minute == 0 && self.second == 0;
        if date_only && midnight && self.fraction.is_empty() {
            return date;
        }
        let mut text = format!(
            "{date} {:02}:{:02}:{:02}",
            self.hour, self.minute, self.second
        );
        let digits = if date_only { 0 } else { fsp };
        if self.fraction.len() > digits {
            text.push('.');
            text.push_str(&self.fraction);
        } else if digits > 0 {
            text.push('.');
            text.push_str(&self.fraction);
            text.extend(std::iter::repeat_n('0', digits - self.fraction.len()));
        }
        text
    }
}

fn json_sort_key_expr(expr: BoundExpr) -> BoundExpr {
    let nullable = expr.nullable;
    BoundExpr {
        kind: BoundExprKind::Scalar {
            function: ScalarFunction::JsonSortKey,
            args: vec![expr],
        },
        data_type: Some(DataType::Binary),
        nullable,
    }
}

fn comparable(left: Option<DataType>, right: Option<DataType>) -> bool {
    is_mysql_scalar(left)
        && is_mysql_scalar(right)
        && left != Some(DataType::Json)
        && right != Some(DataType::Json)
}

fn is_numeric(data_type: Option<DataType>) -> bool {
    matches!(
        data_type,
        None | Some(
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
                | DataType::Float32
                | DataType::Float64
                | DataType::Decimal { .. }
                | DataType::Utf8
                | DataType::Binary
        )
    )
}

fn is_truth_value(data_type: Option<DataType>) -> bool {
    is_mysql_scalar(data_type)
}

fn is_mysql_scalar(data_type: Option<DataType>) -> bool {
    matches!(
        data_type,
        None | Some(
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
                | DataType::Float32
                | DataType::Float64
                | DataType::Decimal { .. }
                | DataType::Date32
                | DataType::DateTime64 { .. }
                | DataType::Time64 { .. }
                | DataType::Utf8
                | DataType::Binary
                | DataType::Json
        )
    )
}

fn bind_limit(limit: &LimitClause) -> Result<BoundLimit, BindError> {
    match limit {
        LimitClause::LimitOffset {
            limit: Some(limit),
            offset,
            limit_by,
        } if limit_by.is_empty() => Ok(BoundLimit {
            offset: offset
                .as_ref()
                .map_or(Ok(0), |offset| unsigned_literal(&offset.value))?,
            count: unsigned_literal(limit)?,
        }),
        LimitClause::OffsetCommaLimit { offset, limit } => Ok(BoundLimit {
            offset: unsigned_literal(offset)?,
            count: unsigned_literal(limit)?,
        }),
        LimitClause::LimitOffset { .. } => Err(BindError::InvalidLimit(limit.to_string())),
    }
}

#[allow(clippy::too_many_lines)] // resolve output names, grouped expressions, then sort metadata
fn bind_order_by(
    source: Option<&str>,
    query: &Query,
    bound: &mut BoundQuery,
    outer: &[BoundTable],
    resolve_subquery: &ProjectionSubqueryResolver<'_>,
    next_id: &Cell<u64>,
) -> Result<(), BindError> {
    let Some(order_by) = &query.order_by else {
        return Ok(());
    };
    if order_by.interpolate.is_some() {
        return Err(BindError::InvalidOrderBy(order_by.to_string()));
    }
    let OrderByKind::Expressions(expressions) = &order_by.kind else {
        return Err(BindError::InvalidOrderBy(order_by.to_string()));
    };
    let mut has_subquery = false;
    let flow: std::ops::ControlFlow<()> = sqlparser::ast::visit_expressions(expressions, |expr| {
        has_subquery |= matches!(
            expr,
            Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. }
        );
        std::ops::ControlFlow::Continue(())
    });
    debug_assert!(flow.is_continue());
    let outputs = if has_subquery {
        register_aggregate_outputs(&mut bound.aggregates, next_id)
    } else {
        Vec::new()
    };
    let columns = outputs
        .iter()
        .filter_map(|aggregate| aggregate.output_column.as_deref().cloned())
        .collect::<Vec<_>>();
    let scope = bound.tables.clone();
    let aliases = match query.body.as_ref() {
        SetExpr::Select(select) => select.projection.as_slice(),
        _ => &[],
    };
    let resolve = |query: &Query| {
        let query = projection_subquery_aliases(query, aliases, &scope, &outputs);
        resolve_subquery(&query, &columns)
    };
    // MySQL lets ORDER BY reach source columns that never made it into the
    // select list. That needs a hidden trailing projection column (trimmed
    // after the sort), which is only sound when the projection is a plain
    // row-per-row mapping of one scope: aggregation, DISTINCT, windows, and
    // UNION all change the row set or reject unprojected sorts outright.
    let allow_hidden = bound.group_by.is_empty()
        && bound.aggregates.is_empty()
        && !bound.distinct
        && bound.union_all.is_empty();
    // Inside an expression a name is a source column first and an alias only
    // where no column has it; standing alone it is the alias first. Where the
    // rows are grouped away and the column with them, the alias is what is
    // left to sort by.
    let unshadowed = aliases
        .iter()
        .filter(|item| {
            !matches!(item, SelectItem::ExprWithAlias { alias, .. }
                if bind_column(std::slice::from_ref(alias), &bound.tables)
                    .is_ok_and(|column| allow_hidden || groups_decide(bound, &column.instant_key())))
        })
        .cloned()
        .collect::<Vec<_>>();
    let visible = bound.projection.len();
    let expressions = expressions
        .iter()
        .filter(|order| !is_outer_column(&order.expr, bound, outer))
        .collect::<Vec<_>>();
    // A key of a set operation is over what it answers. The outer row is not
    // in its reach, and neither is a hidden column of its first branch.
    let set_operation = !bound.union_all.is_empty() || !bound.set_ops.is_empty();
    let reach = if set_operation {
        bound.tables.clone()
    } else {
        expression_scope(&bound.tables, outer)
    };
    let keys = expressions
        .into_iter()
        .map(|order| {
            if order.with_fill.is_some() {
                return Err(BindError::InvalidOrderBy(order.to_string()));
            }
            // A name in parentheses is still that name, not an expression.
            let mut key = &order.expr;
            while let Expr::Nested(inner) = key {
                key = inner;
            }
            // Inside a subquery the resolver reads the names.
            let expression = if has_subquery && set_operation {
                key.clone()
            } else {
                // An expression that is a grouping key, or a part that is, is
                // that key whatever aliases go by the names in it: `SELECT
                // YEAR(d) AS d .. GROUP BY YEAR(d) ORDER BY YEAR(d)`.
                // DISTINCT keeps no key beside the selected ones.
                let keys =
                    bound
                        .group_by
                        .iter()
                        .enumerate()
                        .filter(|(index, _)| {
                            bound.union_all.is_empty()
                                && bound.set_ops.is_empty()
                                && (!bound.distinct
                                    || bound.projection.iter().take(visible).any(|item| {
                                        item.expr.kind == BoundExprKind::GroupKey(*index)
                                    }))
                        })
                        .map(|(_, key)| key)
                        .collect::<Vec<_>>();
                substitute_projection_aliases(
                    key,
                    &unshadowed,
                    &bound.group_by,
                    &keys,
                    &bound.tables,
                    false,
                )
            };
            let resolved = if grouped_column_behind_alias(key, visible, aliases, bound) {
                Err(BindError::InvalidOrderBy(key.to_string()))
            } else {
                resolve_order_index(
                    source,
                    key,
                    visible,
                    &mut bound.projection,
                    &bound.tables,
                    allow_hidden,
                )
            };
            let index = match resolved {
                Ok(index) => index,
                // A grouped query can sort by an EXPRESSION over its
                // aggregates - `ORDER BY COALESCE(COUNT(*), 0)` - which is
                // neither an output name nor a source column, so the lookups
                // above cannot reach it. `allow_hidden` is false here for
                // good reason: a hidden SOURCE column is unsound once rows
                // have been grouped away. A hidden column evaluated in the
                // post-aggregation scope is not, and is exactly what MySQL
                // sorts by. Binding it here also registers any aggregate it
                // introduces, so COUNT(*) that appears only in ORDER BY is
                // computed rather than dangling.
                Err(BindError::InvalidOrderBy(_))
                    if !bound.group_by.is_empty() || !bound.aggregates.is_empty() =>
                {
                    let mut expr = bind_aggregate_expr(
                        &expression,
                        &reach,
                        &mut bound.aggregates,
                        Some(&resolve),
                    )?;
                    // Same rule the select list obeys: every column in the
                    // expression must be grouped or aggregated. `ORDER BY id`
                    // over `GROUP BY name` is still meaningless and still
                    // rejects - reported as an invalid ORDER BY, because that
                    // is the clause the author has to fix.
                    let determined = dependency::determined_columns(
                        &bound.group_by,
                        &bound.from,
                        &bound.tables,
                        bound.filter.as_ref(),
                    );
                    rewrite_group_references(
                        &mut expr,
                        &bound.group_by,
                        &determined,
                        &mut bound.aggregates,
                    )
                    .map_err(|_| BindError::InvalidOrderBy(order.expr.to_string()))?;
                    bound.projection.push(BoundProjection {
                        name: format!("<order-{}>", bound.projection.len()),
                        expr,
                    });
                    bound.projection.len() - 1
                }
                // The same need without aggregation: an ungrouped query
                // sorting by an expression over a column it did not select,
                // `ORDER BY COALESCE(score, 0)`. The hidden-column path
                // already exists for a bare column here; an expression over
                // one is the same thing with a computation attached, and is
                // sound for the same reason - the projection is still a
                // row-per-row mapping of one scope.
                Err(BindError::InvalidOrderBy(_)) if allow_hidden => {
                    let expr = bind_expr(&expression, &reach, Some(&resolve))?;
                    bound.projection.push(BoundProjection {
                        name: format!("<order-{}>", bound.projection.len()),
                        expr,
                    });
                    bound.projection.len() - 1
                }
                Err(error) => return Err(error),
            };
            // A session-zone reading of a TIMESTAMP sorts by the instant it
            // reads, through a hidden column: the stored column for a plain
            // projection, the grouping key for a grouped one.
            let instant = bound
                .projection
                .get(index)
                .and_then(|projection| projection.expr.session_timestamp_source())
                .filter(|source| match source.kind {
                    BoundExprKind::Column(_) => allow_hidden,
                    BoundExprKind::GroupKey(_) => !bound.distinct && bound.union_all.is_empty(),
                    _ => false,
                })
                .cloned();
            let index = match instant {
                Some(expr) => {
                    bound.projection.push(BoundProjection {
                        name: format!("<order-{}>", bound.projection.len()),
                        expr,
                    });
                    bound.projection.len() - 1
                }
                None => index,
            };
            if let Some(projection) = bound.projection.get(index) {
                ensure_supported_text_collation(&[&projection.expr])?;
            }
            let ascending = order.options.asc.unwrap_or(true);
            Ok(BoundOrderKey {
                value_kind: crate::OrderValueKind::from_type(
                    bound.projection.get(index).and_then(|p| p.expr.data_type),
                ),
                index,
                ascending,
                // From the projection this key points at, so each key sorts by
                // its own column's rules. A grouped projection is a GroupKey
                // reference - opaque to the collation walk - so the key looks
                // through to the grouping expression itself: ORDER BY an
                // alias of a bin-collated JSON group key must order byte-wise
                // exactly as ordering by the expression does.
                collation: bound.projection.get(index).and_then(|projection| {
                    let key_expr = match &projection.expr.kind {
                        BoundExprKind::GroupKey(key) => bound.group_by.get(*key)?,
                        _ => &projection.expr,
                    };
                    if key_expr.data_type == Some(DataType::Json) {
                        Some(crate::bound::JSON_TEXT_COLLATION)
                    } else {
                        key_expr.text_collation()
                    }
                }),
                nulls_first: order.options.nulls_first.unwrap_or(ascending),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    bound.order_by = keys;
    bound.hidden_sort_columns = bound.projection.len() - visible;
    Ok(())
}

/// Whether an ORDER BY key is a column of an outer query and nothing else.
/// That is one value for all rows of this one, so it sorts by nothing. A
/// qualified name is a column's whatever the select items are called; a bare
/// one is a select item's first. A set operation sorts by its own columns
/// alone.
fn is_outer_column(key: &Expr, bound: &BoundQuery, outer: &[BoundTable]) -> bool {
    let mut key = key;
    while let Expr::Nested(inner) = key {
        key = inner;
    }
    let name = match key {
        Expr::Identifier(name) => std::slice::from_ref(name),
        Expr::CompoundIdentifier(name) => name.as_slice(),
        _ => return false,
    };
    !outer.is_empty()
        && bound.union_all.is_empty()
        && bound.set_ops.is_empty()
        && !matches!(name, [name] if bound
            .projection
            .iter()
            .any(|item| item.name.eq_ignore_ascii_case(&name.value)))
        && matches!(
            bind_column(name, &bound.tables),
            Err(BindError::UnknownColumn(_))
        )
        && bind_column(name, outer).is_ok()
}

/// Whether every group of `bound` has one value of `column`: it is a
/// grouping key, or one determines it. A `TIMESTAMP` is given and grouped as
/// the instant it stores.
fn groups_decide(bound: &BoundQuery, column: &BoundExpr) -> bool {
    if bound.group_by.is_empty()
        || bound.distinct
        || !bound.union_all.is_empty()
        || !bound.set_ops.is_empty()
    {
        return false;
    }
    bound
        .group_by
        .iter()
        .any(|key| same_source(&key.clone().instant_key(), column))
        || crate::session_parse_mode().permissive_grouping
        || matches!(&column.kind, BoundExprKind::Column(column)
            if dependency::determined_columns(
                &bound.group_by,
                &bound.from,
                &bound.tables,
                bound.filter.as_ref(),
            )
            .contains(column))
}

/// Whether both read one column of one relation.
fn same_source(left: &BoundExpr, right: &BoundExpr) -> bool {
    match (&left.kind, &right.kind) {
        (BoundExprKind::Column(left), BoundExprKind::Column(right)) => {
            left.table_id == right.table_id
                && left.column_id == right.column_id
                && left
                    .relation_name
                    .eq_ignore_ascii_case(&right.relation_name)
        }
        _ => left == right,
    }
}

/// Whether `key` names a source column that `bound`, a grouped query, has
/// one value of in each group, while the output of that name is an alias of
/// something else: `SELECT COUNT(*) AS k .. GROUP BY t.k ORDER BY t.k` sorts
/// by the grouping column and not by the count.
fn grouped_column_behind_alias(
    key: &Expr,
    visible: usize,
    aliases: &[SelectItem],
    bound: &BoundQuery,
) -> bool {
    let Expr::CompoundIdentifier(identifiers) = key else {
        return false;
    };
    if bound.group_by.is_empty() || aliases.len() != visible {
        return false;
    }
    let (Some(name), Ok(column)) = (identifiers.last(), bind_column(identifiers, &bound.tables))
    else {
        return false;
    };
    let column = column.instant_key();
    let hidden_by_alias = aliases.iter().any(|item| {
        matches!(item, SelectItem::ExprWithAlias { expr, alias }
            if alias.value.eq_ignore_ascii_case(&name.value)
                && !bind_expr(expr, &bound.tables, None)
                    .is_ok_and(|expr| same_source(&expr.instant_key(), &column)))
    });
    hidden_by_alias && groups_decide(bound, &column)
}

fn resolve_order_index(
    source: Option<&str>,
    expr: &Expr,
    visible: usize,
    projection: &mut Vec<BoundProjection>,
    tables: &[BoundTable],
    allow_hidden: bool,
) -> Result<usize, BindError> {
    if let Expr::Value(value) = expr
        && let SqlValue::Number(value, _) = &value.value
        && !value.contains(['.', 'e', 'E'])
    {
        let ordinal = value
            .parse::<usize>()
            .map_err(|_| BindError::InvalidOrderBy(expr.to_string()))?;
        return ordinal
            .checked_sub(1)
            .filter(|index| *index < visible)
            .ok_or_else(|| BindError::InvalidOrderBy(expr.to_string()));
    }

    // A qualified name (e.id) refers to the source scope first, so two
    // outputs sharing its last part are not ambiguous; the output-name
    // match below stays as the fallback for rewritten projections.
    let qualified = match expr {
        Expr::CompoundIdentifier(identifiers) => bind_column(identifiers, tables).ok(),
        _ => None,
    };
    if let Some(column) = &qualified
        && let Some(index) = projection.iter().position(|item| item.expr == *column)
    {
        return Ok(index);
    }
    let requested = match expr {
        Expr::Identifier(identifier) => identifier.value.clone(),
        _ => projection_name(expr, source, SourceClause::OrderBy),
    };
    let matches = projection[..visible]
        .iter()
        .enumerate()
        .filter(|(_, item)| item.name.eq_ignore_ascii_case(&requested))
        // A qualified name that binds is that source column, never an
        // output that merely shares its last part: `ORDER BY t.id` beside a
        // selected `e.id`, or beside `DATE(t.id) AS id`, sorts by `t.id`,
        // which is not projected and so becomes a hidden sort column below.
        // Where none can be hidden - DISTINCT, a set operation, a grouping
        // that does not determine the column - the output is what is left.
        .filter(|(_, item)| {
            qualified.is_none()
                || (!allow_hidden && !matches!(item.expr.kind, BoundExprKind::Column(_)))
        })
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [index] => return Ok(*index),
        [] => {}
        _ => return Err(BindError::AmbiguousOrderBy(requested)),
    }

    // Not an output name: try the FROM scope the way MySQL does, first as an
    // already-projected source column (any alias), then as a hidden sort key.
    let identifiers = match expr {
        Expr::Identifier(identifier) => vec![identifier.clone()],
        Expr::CompoundIdentifier(identifiers) => identifiers.clone(),
        _ => return Err(BindError::InvalidOrderBy(expr.to_string())),
    };
    let Ok(column) = bind_column(&identifiers, tables) else {
        return Err(BindError::InvalidOrderBy(expr.to_string()));
    };
    if let Some(index) = projection.iter().position(|item| item.expr == column) {
        return Ok(index);
    }
    if !allow_hidden {
        return Err(BindError::InvalidOrderBy(expr.to_string()));
    }
    projection.push(BoundProjection {
        name: format!("<order-{}>", projection.len()),
        expr: column,
    });
    Ok(projection.len() - 1)
}

fn unsigned_literal(expr: &Expr) -> Result<u64, BindError> {
    let Expr::Value(value) = expr else {
        return Err(BindError::InvalidLimit(expr.to_string()));
    };
    let SqlValue::Number(value, _) = &value.value else {
        return Err(BindError::InvalidLimit(expr.to_string()));
    };
    value
        .parse()
        .map_err(|_| BindError::InvalidLimit(expr.to_string()))
}

/// The name `MySQL` gives an unaliased output column: a column's own name, a
/// string literal's value, and for anything else the expression exactly as
/// the user typed it - `floor(5.5)` stays lowercase, `round(5.64,1)` keeps
/// its spacing. Without the statement text the parser's rendering stands in.
fn projection_name(expr: &Expr, source: Option<&str>, clause: SourceClause) -> String {
    let mut inner = expr;
    while let Expr::Nested(nested) = inner {
        inner = nested;
    }
    // A bare NULL is named in capitals however it was typed or wrapped.
    if matches!(inner, Expr::Value(value) if matches!(value.value, SqlValue::Null)) {
        return "NULL".to_owned();
    }
    let expr = if matches!(inner, Expr::Identifier(_) | Expr::CompoundIdentifier(_)) {
        inner
    } else {
        expr
    };

    let mut name = match expr {
        Expr::Identifier(identifier) => identifier.value.clone(),
        Expr::CompoundIdentifier(identifiers) => identifiers
            .last()
            .map_or_else(|| expr.to_string(), |identifier| identifier.value.clone()),
        // A string literal is named by its text, with or without a character
        // set introducer or the N prefix.
        Expr::Value(value)
            if matches!(
                value.value,
                SqlValue::SingleQuotedString(_)
                    | SqlValue::DoubleQuotedString(_)
                    | SqlValue::NationalStringLiteral(_)
            ) =>
        {
            match &value.value {
                SqlValue::SingleQuotedString(text)
                | SqlValue::DoubleQuotedString(text)
                | SqlValue::NationalStringLiteral(text) => source
                    .and_then(|sql| first_literal_name(sql, expr))
                    .unwrap_or_else(|| text.clone()),
                _ => unreachable!("guarded above"),
            }
        }
        Expr::Prefixed { value, .. }
            if matches!(
                value.as_ref(),
                Expr::Value(literal)
                    if matches!(
                        literal.value,
                        SqlValue::SingleQuotedString(_) | SqlValue::DoubleQuotedString(_)
                    )
            ) =>
        {
            projection_name(value, source, clause)
        }
        Expr::UnaryOp {
            op: UnaryOperator::Plus,
            expr: value,
        } if matches!(value.as_ref(), Expr::Value(literal) if matches!(literal.value, SqlValue::Number(..))) => {
            value.to_string()
        }
        // `+'text'` is named as the string is.
        Expr::UnaryOp {
            op: UnaryOperator::Plus,
            expr: value,
        } if matches!(value.as_ref(), Expr::Value(_)) => projection_name(value, source, clause),
        // The NULL literal is named in capitals however it is written.
        Expr::Value(value) if matches!(value.value, SqlValue::Null) => "NULL".to_owned(),
        Expr::Value(_) => source
            .and_then(|sql| source_text(sql, expr, clause))
            .map_or_else(|| expr.to_string(), |text| text.trim_end().to_owned()),
        // The text as written, without the space before what follows it.
        // Under IGNORE_SPACE `MySQL` keeps that space in the name.
        _ => source
            .and_then(|sql| source_text(sql, expr, clause))
            .map_or_else(
                || expr.to_string(),
                |text| {
                    if crate::session_parse_mode().ignore_space {
                        text
                    } else {
                        text.trim_end().to_owned()
                    }
                },
            ),
    };
    let mut length = name.len().min(255);
    while !name.is_char_boundary(length) {
        length -= 1;
    }
    name.truncate(length);
    name
}

/// Adjacent string literals concatenate their values but keep the first label.
fn first_literal_name(sql: &str, expr: &Expr) -> Option<String> {
    use sqlparser::tokenizer::Token;
    let text = |token: &Token| match token {
        Token::SingleQuotedString(text)
        | Token::DoubleQuotedString(text)
        | Token::NationalStringLiteral(text) => Some(text.clone()),
        _ => None,
    };
    let span = expr.span();
    let start = (span.start.line, span.start.column);
    let end = (span.end.line, span.end.column);
    let tokens = source_tokens(sql, false)?;
    let mut first = tokens.iter().position(|token| {
        let at = (token.span.start.line, token.span.start.column);
        at >= start && at <= end && text(&token.token).is_some()
    })?;
    // A prefixed concatenation's span can start at its last string token.
    // Walk the contiguous literal sequence back to the label-bearing token.
    while let Some(previous) = tokens[..first]
        .iter()
        .rposition(|token| !matches!(token.token, Token::Whitespace(_)))
    {
        if text(&tokens[previous].token).is_none() {
            break;
        }
        first = previous;
    }
    text(&tokens[first].token)
}

/// Which list an expression sits in, and so which tokens bound it.
#[derive(Clone, Copy)]
enum SourceClause {
    /// The select list: items end at a comma or the next clause keyword.
    Projection,
    /// ORDER BY: items end at a comma, a direction, or the next clause.
    OrderBy,
}

impl SourceClause {
    /// Whether `word` is a keyword before the clause's first item. In quotes
    /// it is a name.
    fn opens(self, word: &sqlparser::tokenizer::Word) -> bool {
        let keyword = word.value.to_ascii_uppercase();
        word.quote_style.is_none() && self.opening_word(&keyword)
    }

    fn opening_word(self, word: &str) -> bool {
        match self {
            Self::Projection => matches!(
                word,
                "SELECT"
                    | "DISTINCT"
                    | "DISTINCTROW"
                    | "ALL"
                    | "HIGH_PRIORITY"
                    | "STRAIGHT_JOIN"
                    | "SQL_SMALL_RESULT"
                    | "SQL_BIG_RESULT"
                    | "SQL_BUFFER_RESULT"
                    | "SQL_NO_CACHE"
                    | "SQL_CALC_FOUND_ROWS"
            ),
            Self::OrderBy => word == "BY",
        }
    }

    /// Whether `word` is a keyword behind the clause's last item. All of
    /// them are reserved: any other word, `OFFSET` too, can be a column's
    /// name in the item, and `OFFSET` comes only after `LIMIT`.
    fn closes(self, word: &sqlparser::tokenizer::Word) -> bool {
        let keyword = word.value.to_ascii_uppercase();
        word.quote_style.is_none() && self.closing_word(&keyword)
    }

    fn closing_word(self, word: &str) -> bool {
        let shared = matches!(
            word,
            "FROM"
                | "WHERE"
                | "GROUP"
                | "HAVING"
                | "WINDOW"
                | "ORDER"
                | "LIMIT"
                | "FETCH"
                | "UNION"
                | "EXCEPT"
                | "INTERSECT"
                | "INTO"
                | "FOR"
                | "LOCK"
                | "PROCEDURE"
        );
        shared || (matches!(self, Self::OrderBy) && matches!(word, "ASC" | "DESC" | "WITH"))
    }
}

/// The longest text whose tokens a thread keeps for the next statement.
const KEPT_TOKENS_OF: usize = 64 * 1024;

type LocatedTokens = std::rc::Rc<Vec<sqlparser::tokenizer::TokenWithSpan>>;

struct SourceTokens {
    sql: String,
    mode: crate::ParseMode,
    tokens: LocatedTokens,
    expanded: LocatedTokens,
}

std::thread_local! {
    /// Whether the query being bound is a branch of a rewritten rollup.
    pub(super) static ROLLUP_GROUPING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The statement last tokenized for projection names, with its tokens:
    /// every unnamed projection of one statement reads the same ones, and
    /// tokenizing the whole statement again for each was a cost per column.
    static SOURCE_TOKENS: std::cell::RefCell<Option<SourceTokens>> = const { std::cell::RefCell::new(None) };
}

/// `sql`'s tokens, tokenized once per statement text.
fn source_tokens(sql: &str, expand: bool) -> Option<LocatedTokens> {
    SOURCE_TOKENS.with(|cache| {
        let mut cache = cache.borrow_mut();
        let mode = crate::session_parse_mode();
        if let Some(cached) = cache.as_ref()
            && cached.sql == sql
            && cached.mode == mode
        {
            return Some(std::rc::Rc::clone(if expand {
                &cached.expanded
            } else {
                &cached.tokens
            }));
        }
        let dialect = crate::PintailDialect(sqlparser::dialect::MySqlDialect {}, mode);
        let tokens = std::rc::Rc::new(
            crate::counted_tokens(&mut sqlparser::tokenizer::Tokenizer::new(&dialect, sql)).ok()?,
        );
        let expanded = std::rc::Rc::new(crate::tokenize_mysql(sql, &dialect).ok()?);
        *cache = Some(SourceTokens {
            sql: sql.to_owned(),
            mode,
            tokens: std::rc::Rc::clone(&tokens),
            expanded: std::rc::Rc::clone(&expanded),
        });
        Some(if expand { expanded } else { tokens })
    })
}

fn source_offset(
    sql: &str,
    offsets: &[usize],
    location: sqlparser::tokenizer::Location,
) -> Option<usize> {
    let line = offsets.get(usize::try_from(location.line).ok()?.checked_sub(1)?)?;
    let column = usize::try_from(location.column).ok()?.checked_sub(1)?;
    let mut chars = sql[*line..].char_indices();
    Some(
        *line
            + chars
                .nth(column)
                .map_or(sql.len() - *line, |(index, _)| index),
    )
}

fn source_label_end(
    sql: &str,
    last: &sqlparser::tokenizer::TokenWithSpan,
    previous: Option<&sqlparser::tokenizer::TokenWithSpan>,
    boundary: usize,
    clause: SourceClause,
    offsets: &[usize],
) -> Option<usize> {
    use sqlparser::tokenizer::Token;
    let token_end = source_offset(sql, offsets, last.span.end)?;
    let keep_space = matches!(clause, SourceClause::Projection)
        && crate::session_parse_mode().ignore_space
        // Qualified names use identifier lexing after the period, which
        // does not consume function-name lookahead whitespace.
        && !previous.is_some_and(|token| matches!(token.token, Token::Period))
        // `0b101` reaches here as a word, and is a number: no lookahead
        // whitespace belongs to it.
        && matches!(&last.token, Token::Word(word)
            if word.quote_style.is_none() && !is_bit_literal_word(&word.value));
    let end = if keep_space {
        token_end
            + sql[token_end..boundary]
                .chars()
                .take_while(|character| character.is_whitespace())
                .map(char::len_utf8)
                .sum::<usize>()
    } else {
        token_end
    };
    Some(end)
}

/// Whether an unquoted word is a bit literal written `0b101`.
fn is_bit_literal_word(word: &str) -> bool {
    word.strip_prefix("0b")
        .is_some_and(|bits| !bits.is_empty() && bits.bytes().all(|bit| matches!(bit, b'0' | b'1')))
}

/// The exact text of `expr` inside `sql`: the item that contains the
/// parser's recorded start of the expression, bounded by the list it sits
/// in. The parser's spans are used only to land inside the item - for some
/// nodes they start inside an argument or end a character late - and the
/// tokens around that point say where the item really begins and ends.
fn source_text(sql: &str, expr: &Expr, clause: SourceClause) -> Option<String> {
    use sqlparser::tokenizer::Token;

    // Regular-expression nodes have no outer span; their left operand locates
    // the same select-list item without regenerating its text.
    let start = match expr {
        Expr::RLike { expr, .. } => expr.span().start,
        _ => expr.span().start,
    };
    if start.line == 0 {
        return None;
    }
    let tokens = source_tokens(sql, true)?;
    let offsets = line_offsets(sql);
    let offset_of = |location| source_offset(sql, &offsets, location);
    let mut at = tokens.iter().position(|token| {
        (token.span.start.line, token.span.start.column) >= (start.line, start.column)
    })?;
    // A scalar subquery's span may begin at its SELECT; the item begins at
    // the parenthesis before it.
    if matches!(&tokens[at].token, Token::Word(word)
        if word.quote_style.is_none() && word.value.eq_ignore_ascii_case("SELECT"))
        && let Some(paren) = tokens[..at]
            .iter()
            .rposition(|token| !matches!(token.token, Token::Whitespace(_)))
            .filter(|&index| matches!(tokens[index].token, Token::LParen))
    {
        at = paren;
    }

    // Walk back to the list's opening keyword, counting the parentheses the
    // recorded position sits inside: that many levels of the item are
    // function calls or nesting, and only commas at that level separate
    // items. Parentheses closed on the way are skipped whole.
    let mut skipped = 0u32;
    let mut exited = 0u32;
    let mut separators: Vec<(usize, u32)> = Vec::new();
    let mut opener = None;
    let mut item_depth = None;
    for (index, token) in tokens[..at].iter().enumerate().rev() {
        match &token.token {
            Token::RParen => skipped += 1,
            Token::LParen => {
                if skipped > 0 {
                    skipped -= 1;
                } else {
                    exited += 1;
                }
            }
            Token::Comma if skipped == 0 => separators.push((index, exited)),
            Token::Word(word) if skipped == 0 && clause.opens(word) => {
                opener = Some(index);
                item_depth = Some(exited);
                break;
            }
            _ => {}
        }
    }
    let depth = item_depth?;
    let after = separators
        .iter()
        .find(|(_, level)| *level == depth)
        .map_or(opener?, |(index, _)| *index);
    let first = tokens[after + 1..=at]
        .iter()
        .position(|token| !matches!(token.token, Token::Whitespace(_)))
        .map(|offset| after + 1 + offset)?;

    // Forward to the item's end: a separator or clause keyword at the item's
    // level, the parenthesis that closes the enclosing list, or the end.
    let mut skipped = 0u32;
    let mut closed = 0u32;
    let mut end = sql.len();
    let mut last = None;
    let mut previous = None;
    for token in &tokens[at..] {
        let boundary = match &token.token {
            Token::LParen => {
                skipped += 1;
                false
            }
            Token::RParen => {
                if skipped > 0 {
                    skipped -= 1;
                    false
                } else if closed == depth {
                    true
                } else {
                    closed += 1;
                    false
                }
            }
            Token::Comma => skipped == 0 && closed == depth,
            Token::Word(word) => skipped == 0 && closed == depth && clause.closes(word),
            Token::EOF | Token::SemiColon => true,
            _ => false,
        };
        if boundary {
            end = offset_of(token.span.start)?;
            break;
        }
        if !matches!(token.token, Token::Whitespace(_)) {
            previous = last;
            last = Some(token);
        }
    }
    let end = source_label_end(sql, last?, previous, end, clause, &offsets)?;
    let begin = offset_of(tokens[first].span.start)?;
    source_comment_label(sql, begin, end, &source_tokens(sql, false)?, &offsets)
}

fn source_comment_label(
    sql: &str,
    begin: usize,
    end: usize,
    tokens: &[sqlparser::tokenizer::TokenWithSpan],
    offsets: &[usize],
) -> Option<String> {
    use sqlparser::tokenizer::Token;
    let offset_of = |location| source_offset(sql, offsets, location);
    if begin >= end {
        return None;
    }
    let mut label = String::new();
    let mut copied = begin;
    for token in tokens {
        let Token::Whitespace(sqlparser::tokenizer::Whitespace::MultiLineComment(comment)) =
            &token.token
        else {
            continue;
        };
        if !comment.starts_with('!') {
            continue;
        }
        let start = offset_of(token.span.start)?;
        let stop = offset_of(token.span.end)?;
        if stop <= copied || start >= end {
            continue;
        }
        label.push_str(&sql[copied..start.max(copied)]);
        if let Some(body) = crate::executable_comment_body(comment.as_bytes()) {
            let body_start = start + 2 + comment.len() - body.len();
            let body_end = body_start + body.len();
            let left = body_start.max(copied);
            let right = body_end.min(end);
            if left < right {
                label.push_str(&sql[left..right]);
            }
        }
        copied = stop.min(end);
    }
    label.push_str(&sql[copied..end]);
    Some(label)
}

/// Byte offset of the first character of every line.
fn line_offsets(sql: &str) -> Vec<usize> {
    let mut offsets = vec![0];
    for (index, character) in sql.char_indices() {
        if character == '\n' {
            offsets.push(index + 1);
        }
    }
    offsets
}

fn object_name_parts(name: &ObjectName) -> Result<Vec<&str>, BindError> {
    name.0
        .iter()
        .map(|part| {
            part.as_ident()
                .map(|identifier| identifier.value.as_str())
                .ok_or_else(|| BindError::InvalidObjectName(name.to_string()))
        })
        .collect()
}

/// A catalog, ambiguity, type, literal, or supported-surface binding error.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BindError {
    /// The statement nests more levels than the stack is made for.
    TooDeep(usize),
    /// The CASE expressions inside each other have too many branches.
    TooManyBranches(usize),
    /// One FROM joins more tables than `MySQL` does.
    TooManyTables,
    /// This binder entry point accepts query statements only.
    UnsupportedStatement(String),
    /// A query-level clause is not implemented yet.
    UnsupportedQueryClause(String),
    /// A set operation or other query body is not implemented yet.
    UnsupportedQueryBody(String),
    /// UNION ALL branches do not expose compatible result layouts.
    IncompatibleSetOperation(String),
    /// A derived table or table extension is not implemented yet.
    UnsupportedTableFactor(String),
    /// A `LATERAL` derived table in a position the engine cannot evaluate.
    UnsupportedLateral(String),
    /// A projection extension is not implemented yet.
    UnsupportedProjection(String),
    /// A join kind is outside the v1 operator surface.
    UnsupportedJoinOperator(String),
    /// A join constraint cannot yet be lowered safely.
    UnsupportedJoinConstraint(String),
    /// A scalar expression is not implemented yet.
    UnsupportedExpression(String),
    /// A typed literal whose text is not a value of its type.
    IncorrectValue {
        /// The type the literal names.
        kind: &'static str,
        /// The text as written.
        text: String,
    },
    /// A subquery requires relational execution not implemented by this path.
    UnsupportedSubquery(String),
    /// An aggregate call uses an unsupported shape or modifier.
    UnsupportedAggregate(String),
    /// A literal representation is not implemented yet.
    UnsupportedLiteral(String),
    /// A table name requires a current database.
    NoCurrentDatabase,
    /// No catalog database has this name.
    UnknownDatabase(String),
    /// No catalog table has this name.
    UnknownTable {
        /// Resolved database spelling.
        database: String,
        /// Requested table spelling.
        table: String,
    },
    /// No visible relation has this qualifier.
    UnknownRelation(String),
    /// More than one visible relation has this qualifier.
    AmbiguousRelation(String),
    /// The same query-visible table name or alias occurs twice.
    DuplicateRelation(String),
    /// No visible column has this name.
    UnknownColumn(String),
    /// More than one visible column has this unqualified name.
    AmbiguousColumn(String),
    /// An object name has an unsupported number or kind of parts.
    InvalidObjectName(String),
    /// `*` has no input relation to expand.
    WildcardWithoutTable,
    /// A numeric literal cannot be represented by Pintail's scalar types.
    InvalidNumericLiteral(String),
    /// An operator does not accept this operand type.
    InvalidUnaryType {
        /// SQL operator.
        operation: String,
        /// Operand type.
        actual: Option<DataType>,
    },
    /// An operator does not accept this pair of operand types.
    InvalidBinaryTypes {
        /// SQL operator.
        operation: String,
        /// Left operand type.
        left: Option<DataType>,
        /// Right operand type.
        right: Option<DataType>,
    },
    /// An aggregate does not accept this input type.
    InvalidAggregateType {
        /// Aggregate operation.
        function: AggregateFunction,
        /// Input expression type.
        actual: Option<DataType>,
    },
    /// A scalar function has invalid arguments or result types.
    InvalidScalarFunction(String),
    /// A scalar subquery produced more than one row.
    InvalidScalarSubqueryRows(usize),
    /// A correlated subquery in the select list is neither grouped nor
    /// aggregated. Distinct from [`BindError::UngroupedColumn`] because
    /// decorrelation gives it a synthesised name that appears nowhere in the
    /// submitted SQL, so quoting one asks the author to edit something they
    /// cannot see.
    UngroupedSubquery,
    /// A selected column is neither grouped nor aggregated.
    UngroupedColumn(String),
    /// A selected column beside an aggregate in a query that has no
    /// `GROUP BY` at all.
    UngroupedWithoutGroupBy(String),
    /// A group function appeared where no aggregation scope exists
    /// (WHERE, JOIN ON, or inside another aggregate's arguments).
    GroupFunctionMisplaced(String),
    /// A built-in function was called with a number of arguments it does
    /// not take; the function's name.
    ParameterCount(String),
    /// Text operands whose collations tie, so no one collation compares
    /// or unifies them. The message is `MySQL`'s own.
    IllegalCollationMix {
        /// What the client reads.
        message: String,
        /// Two operands named in the message (1267), rather than an
        /// operation over several (1271).
        pair: bool,
    },
    /// GROUP BY and HAVING have an invalid combination.
    InvalidGrouping(String),
    /// A row filter does not have `MySQL` truth-value semantics.
    ExpectedPredicate {
        /// Actual expression type.
        actual: Option<DataType>,
    },
    /// `LIMIT` is not a non-negative integer literal.
    InvalidLimit(String),
    /// ORDER BY does not resolve to one projected output.
    InvalidOrderBy(String),
    /// ORDER BY matches multiple output aliases.
    AmbiguousOrderBy(String),
}

impl fmt::Display for BindError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // An alias expanded in HAVING or ORDER BY carries an internal
        // marker (`ALIAS_MARK`) that a message quoting the expression must
        // not show.
        let text = Rendered(self).to_string();
        formatter.write_str(
            &text
                .replace(&format!(" AS {ALIAS_MARK}"), "")
                .replace(&format!(" AS {ROW_MARK}"), ""),
        )
    }
}

/// A [`BindError`]'s message as each variant writes it.
struct Rendered<'a>(&'a BindError);

impl fmt::Display for Rendered<'_> {
    #[allow(clippy::too_many_lines)] // one arm per variant
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            BindError::UnsupportedStatement(value) => {
                write!(formatter, "unsupported statement: {value}")
            }
            BindError::UnsupportedQueryClause(value) => {
                write!(formatter, "unsupported query clause: {value}")
            }
            BindError::UnsupportedQueryBody(value) => {
                write!(formatter, "unsupported query body: {value}")
            }
            BindError::IncompatibleSetOperation(value) => formatter.write_str(value),
            BindError::UnsupportedTableFactor(value) => {
                write!(formatter, "unsupported table expression: {value}")
            }
            BindError::UnsupportedLateral(value) => {
                write!(formatter, "unsupported LATERAL derived table: {value}")
            }
            BindError::UnsupportedProjection(value) => {
                write!(formatter, "unsupported projection: {value}")
            }
            BindError::UnsupportedJoinOperator(value) => {
                write!(formatter, "unsupported join operator: {value}")
            }
            BindError::UnsupportedJoinConstraint(value) => {
                write!(formatter, "unsupported join constraint: {value}")
            }
            BindError::UnsupportedExpression(value) => {
                write!(formatter, "unsupported expression: {value}")
            }
            BindError::UnsupportedSubquery(value) => {
                write!(formatter, "unsupported subquery: {value}")
            }
            BindError::UnsupportedAggregate(value) => {
                write!(formatter, "unsupported aggregate: {value}")
            }
            BindError::UnsupportedLiteral(value) => {
                write!(formatter, "unsupported literal: {value}")
            }
            BindError::NoCurrentDatabase => formatter.write_str("no current database selected"),
            BindError::UnknownDatabase(name) => write!(formatter, "unknown database {name}"),
            BindError::UnknownTable { database, table } => {
                write!(formatter, "unknown table {database}.{table}")
            }
            BindError::UnknownRelation(name) => write!(formatter, "unknown relation {name}"),
            BindError::AmbiguousRelation(name) => write!(formatter, "ambiguous relation {name}"),
            BindError::DuplicateRelation(name) => write!(formatter, "duplicate relation {name}"),
            BindError::UnknownColumn(name) => write!(formatter, "unknown column {name}"),
            BindError::AmbiguousColumn(name) => write!(formatter, "ambiguous column {name}"),
            BindError::InvalidObjectName(name) => write!(formatter, "invalid object name {name}"),
            BindError::WildcardWithoutTable => {
                formatter.write_str("cannot expand wildcard without a table")
            }
            BindError::InvalidNumericLiteral(value) => {
                write!(formatter, "numeric literal is out of range: {value}")
            }
            BindError::InvalidUnaryType { operation, actual } => {
                write!(formatter, "operator {operation} does not accept {actual:?}")
            }
            BindError::InvalidBinaryTypes {
                operation,
                left,
                right,
            } => write!(
                formatter,
                "operator {operation} does not accept {left:?} and {right:?}"
            ),
            BindError::InvalidAggregateType { function, actual } => {
                write!(
                    formatter,
                    "aggregate {function:?} does not accept {actual:?}"
                )
            }
            BindError::InvalidScalarFunction(function) => {
                write!(formatter, "invalid scalar function {function}")
            }
            BindError::InvalidScalarSubqueryRows(rows) => {
                write!(formatter, "scalar subquery produced {rows} rows")
            }
            BindError::UngroupedSubquery => formatter.write_str(
                "a correlated subquery in the select list is neither grouped nor aggregated",
            ),
            BindError::GroupFunctionMisplaced(expression) => {
                write!(formatter, "invalid use of group function: {expression}")
            }
            BindError::TooDeep(limit) => write!(
                formatter,
                "the statement is nested too deeply; the most is {limit} levels"
            ),
            BindError::TooManyBranches(limit) => write!(
                formatter,
                "the statement has too many WHEN branches in one CASE; the most is {limit}"
            ),
            BindError::TooManyTables => write!(
                formatter,
                "Too many tables; MySQL can only use {MAX_JOINED_TABLES} tables in a join"
            ),
            BindError::ParameterCount(name) => write!(
                formatter,
                "Incorrect parameter count in the call to native function '{name}'"
            ),
            BindError::UngroupedColumn(column) | BindError::UngroupedWithoutGroupBy(column) => {
                write!(
                    formatter,
                    "column {column} is neither grouped nor aggregated"
                )
            }
            BindError::IllegalCollationMix { message, .. }
            | BindError::InvalidGrouping(message) => formatter.write_str(message),
            BindError::IncorrectValue { kind, text } => {
                write!(formatter, "Incorrect {kind} value: '{text}'")
            }
            BindError::ExpectedPredicate { actual } => {
                write!(formatter, "row filter has non-boolean type {actual:?}")
            }
            BindError::InvalidLimit(value) => write!(formatter, "invalid LIMIT value {value}"),
            BindError::InvalidOrderBy(value) => {
                write!(formatter, "invalid ORDER BY expression {value}")
            }
            BindError::AmbiguousOrderBy(value) => {
                write!(formatter, "ambiguous ORDER BY output {value}")
            }
        }
    }
}

impl std::error::Error for BindError {}

#[cfg(test)]
mod parity_surface {
    /// `parity.md` states how many function names are callable. That number
    /// drifted from 110 to 133 without anyone noticing, because nothing tied
    /// the prose to the code. This does.
    ///
    /// The extraction mirrors `scripts/function-surface.ts`: match arms whose
    /// head is one or more quoted upper-case names, plus the handful
    /// dispatched by an equality test ahead of the match.
    #[test]
    fn parity_states_the_real_callable_count() {
        // The binder is split across modules; scan every one of them or the
        // count silently drops the callables that moved out of this file.
        let sources = [include_str!("mod.rs"), include_str!("function.rs")];
        let mut names = std::collections::BTreeSet::new();
        for line in sources.iter().flat_map(|source| source.lines()) {
            let trimmed = line.trim_start();
            // Three dispatch shapes, not two. A matches!() guard ahead of the
            // match binds several names through one path - DATE_ADD is bound
            // that way - and reading only match arms and equality tests
            // counted it as absent while the binder resolved it.
            let dispatches = trimmed.contains("=>")
                || trimmed.contains("function_name ==")
                || trimmed.contains("matches!(function_name");
            if let Some(head) = trimmed.split("=>").next()
                && dispatches
            {
                let mut rest = head;
                while let Some(open) = rest.find('"') {
                    let after = &rest[open + 1..];
                    let Some(close) = after.find('"') else { break };
                    let candidate = &after[..close];
                    if !candidate.is_empty()
                        && candidate
                            .chars()
                            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                    {
                        names.insert(candidate.to_owned());
                    }
                    rest = &after[close + 1..];
                }
            }
        }
        let parity = include_str!("../../../../parity.md");
        let claimed: usize = parity
            .lines()
            .find(|line| line.starts_with("| Callable functions |"))
            .and_then(|line| {
                line.split('|')
                    .nth(2)
                    .and_then(|cell| cell.split_whitespace().next())
            })
            .and_then(|number| number.parse().ok())
            .expect("parity.md states a callable-function count");
        assert_eq!(
            claimed,
            names.len(),
            "parity.md claims {claimed} callable functions; the binder resolves {}. \
             Run `bun run scripts/function-surface.ts` and update the row.",
            names.len()
        );
    }
}

#[cfg(test)]
mod tests {
    use pintail_catalog::{
        CatalogSnapshot, DatabaseEntry, DatabaseId, TableEntry, TableId, TableStatistics,
    };
    use pintail_types::{Column, DataType, TableSchema, Value};

    use super::{BindError, Binder};
    use crate::{
        AggregateFunction, BinaryOp, BoundExprKind, BoundJoinKind, ScalarFunction, parse_statement,
    };

    fn catalog() -> CatalogSnapshot {
        let events = TableEntry::new(
            TableId::new(11),
            "Events",
            TableSchema::new(
                3,
                vec![
                    Column::new(1, "id", DataType::UInt64, false),
                    Column::new(2, "Name", DataType::Utf8, true),
                    Column::new(3, "active", DataType::Boolean, false),
                ],
            )
            .expect("schema"),
            TableStatistics::with_row_count(120),
        )
        .expect("table")
        .with_key_columns([1])
        .expect("events key");
        let users = TableEntry::new(
            TableId::new(12),
            "users",
            TableSchema::new(
                1,
                vec![
                    Column::new(1, "id", DataType::UInt64, false),
                    Column::new(2, "email", DataType::Utf8, false),
                ],
            )
            .expect("schema"),
            TableStatistics::default(),
        )
        .expect("table")
        .with_key_columns([1])
        .expect("users key");
        let payments = TableEntry::new(
            TableId::new(13),
            "payments",
            TableSchema::new(
                1,
                vec![Column::new(
                    1,
                    "amount",
                    DataType::Decimal {
                        precision: 12,
                        scale: 2,
                    },
                    false,
                )],
            )
            .expect("schema"),
            TableStatistics::default(),
        )
        .expect("table");
        let legacy = TableEntry::new(
            TableId::new(14),
            "legacy",
            TableSchema::new(
                1,
                vec![
                    Column::new(1, "name", DataType::Utf8, false)
                        .with_collation(Some("utf8mb4_polish_ci".to_owned())),
                    Column::new(2, "label", DataType::Utf8, false)
                        .with_collation(Some("utf8mb4_general_ci".to_owned())),
                ],
            )
            .expect("schema"),
            TableStatistics::default(),
        )
        .expect("table");
        let database = DatabaseEntry::new(
            DatabaseId::new(7),
            "Analytics",
            [events, users, payments, legacy],
        )
        .expect("database");
        CatalogSnapshot::new([database]).expect("catalog")
    }

    fn bind(sql: &str) -> Result<crate::BoundQuery, BindError> {
        let catalog = catalog();
        let statement = parse_statement(sql).expect("parse");
        Binder::new(&catalog, Some("analytics")).bind(&statement)
    }

    /// A DATE may lie before 1901 or after 2155 and no YEAR is a date, so
    /// neither cast is of a kind that never answers NULL. Measured on
    /// `MySQL` 8.4, as is `FROM_DAYS`, which is declared as one that does not.
    #[test]
    fn a_cast_between_a_date_and_a_year_may_be_null() {
        let day = TableEntry::new(
            TableId::new(1),
            "days",
            TableSchema::new(
                1,
                vec![
                    Column::new(1, "id", DataType::UInt64, false),
                    Column::new(2, "d", DataType::Date32, false),
                    Column::new(3, "at", DataType::DateTime64 { fsp: 0 }, false),
                    Column::new(4, "y", DataType::Year, false),
                ],
            )
            .expect("schema"),
            TableStatistics::default(),
        )
        .expect("table");
        let database = DatabaseEntry::new(DatabaseId::new(1), "app", [day]).expect("database");
        let catalog = CatalogSnapshot::new([database]).expect("catalog");
        for (item, nullable) in [
            ("CAST(d AS YEAR)", true),
            ("CAST(at AS YEAR)", true),
            ("CAST(y AS DATE)", true),
            ("CAST(y AS DATETIME)", true),
            ("CAST(d AS DATETIME)", false),
            ("CAST(at AS DATE)", false),
            ("CAST(y AS YEAR)", false),
            ("CAST(id AS BINARY(1025))", true),
            ("CAST(id AS BINARY(1024))", false),
            ("FROM_DAYS(id)", false),
        ] {
            let statement = parse_statement(&format!("SELECT {item} FROM days")).expect("parse");
            let bound = Binder::new(&catalog, Some("app"))
                .bind(&statement)
                .expect("bind");
            assert_eq!(bound.projection[0].expr.nullable, nullable, "{item}");
        }
    }

    /// A predicate compared with JSON is converted to the JSON boolean from
    /// one evaluation: read once for its NULL-ness and again for its value,
    /// a volatile predicate could be TRUE for one and NULL for the other.
    #[test]
    fn a_predicate_beside_json_is_evaluated_once() {
        fn calls(expr: &crate::BoundExpr, wanted: ScalarFunction) -> usize {
            let own = usize::from(matches!(
                &expr.kind,
                BoundExprKind::Scalar { function, .. } if *function == wanted
            ));
            own + match &expr.kind {
                BoundExprKind::Scalar { args, .. } => {
                    args.iter().map(|arg| calls(arg, wanted)).sum()
                }
                BoundExprKind::Binary { left, right, .. } => {
                    calls(left, wanted) + calls(right, wanted)
                }
                BoundExprKind::Unary { expr, .. } | BoundExprKind::IsNull { expr, .. } => {
                    calls(expr, wanted)
                }
                _ => 0,
            }
        }
        let query =
            bind("SELECT JSON_EXTRACT('false', '$') = (IF(RAND() < 0.5, 1, NULL) = 1) FROM events")
                .expect("bind");
        let expr = &query.projection[0].expr;
        assert_eq!(calls(expr, ScalarFunction::Rand), 1);
        // The predicate is the JSON boolean, read from that one draw.
        assert_eq!(calls(expr, ScalarFunction::JsonBoolean), 1);
    }

    /// Beside JSON a truth value is converted only where it is written:
    /// a BOOLEAN table column is the JSON number it holds, and every other
    /// truth-typed operand is refused rather than read as a number.
    #[test]
    fn truth_values_beside_json_are_converted_where_written_and_refused_elsewhere() {
        for converted in [
            "SELECT CAST('true' AS JSON) = (id > 1) FROM events",
            "SELECT CAST('true' AS JSON) = JSON_CONTAINS('[1]', '1') FROM events",
            "SELECT CAST('true' AS JSON) = STRCMP('b', 'a') FROM events",
            "SELECT CAST('true' AS JSON) = IS_IPV4('1.2.3.4') FROM events",
        ] {
            let query = bind(converted).unwrap_or_else(|error| panic!("{converted}: {error}"));
            assert!(
                format!("{:?}", query.projection[0].expr).contains("JsonBoolean"),
                "{converted}"
            );
        }
        // Numbers, not converted: a BOOLEAN table column, and an integer
        // predicate reached through an alias.
        for number in [
            "SELECT CAST('1' AS JSON) = active FROM events",
            "SELECT JSON_VALID('1') AS p FROM events HAVING CAST('1' AS JSON) = p",
        ] {
            let query = bind(number).unwrap_or_else(|error| panic!("{number}: {error}"));
            let bound = format!("{query:?}");
            assert!(!bound.contains("JsonBoolean"), "{number}");
        }
        for refused in [
            "SELECT CAST('true' AS JSON) = IF(id > 1, TRUE, FALSE) FROM events",
            "SELECT t.j = t.f FROM (SELECT CAST('1' AS JSON) AS j, id > 1 AS f FROM events) t",
            "SELECT CAST('5' AS JSON) BETWEEN CAST('1' AS JSON) AND '9'",
        ] {
            assert!(bind(refused).is_err(), "{refused} must be refused");
        }
        // An alias is the integer it holds beside JSON, in HAVING and ORDER
        // BY alike, whatever its expression (REGEXP included); a table-less
        // subquery selecting a truth value is that truth value.
        for answered in [
            "SELECT COUNT(*) > 0 AS p FROM events HAVING CAST('1' AS JSON) = p",
            "SELECT id > 1 AS p FROM events ORDER BY CAST('1' AS JSON) = p",
            "SELECT id REGEXP '1' AS p FROM events HAVING CAST('1' AS JSON) = p",
            "SELECT GREATEST(CAST('2' AS JSON), 1) FROM events",
            "SELECT CAST('true' AS JSON) = (SELECT TRUE) FROM events",
            "SELECT CAST('true' AS JSON) = (SELECT JSON_VALID('1') FROM DUAL) FROM events",
        ] {
            bind(answered).unwrap_or_else(|error| panic!("{answered}: {error}"));
        }
        // Answered: BETWEEN beside numbers and truth values compares doubles,
        // `+x` is `x`, and an alias whose expression has no source span
        // (REGEXP) is still the alias.
        for answered in [
            "SELECT CAST('true' AS JSON) BETWEEN CAST('false' AS JSON) AND TRUE",
            "SELECT 5 BETWEEN CAST('1' AS JSON) AND CAST('9' AS JSON)",
            "SELECT CAST('true' AS JSON) = +JSON_VALID('1') FROM events",
            "SELECT CAST('true' AS JSON) = (id > 1 IS NULL) FROM events",
        ] {
            bind(answered).unwrap_or_else(|error| panic!("{answered}: {error}"));
        }
        // The same aliases without JSON bind as they always did: the alias
        // record changes nothing else.
        for plain in [
            "SELECT COUNT(*) > 0 AS p FROM events HAVING p",
            "SELECT id > 1 AS p FROM events HAVING NOT p ORDER BY p",
        ] {
            bind(plain).unwrap_or_else(|error| panic!("{plain}: {error}"));
        }
    }

    /// An unqualified outer column whose name the select-list subquery's
    /// table also has stays the outer query's own, in every clause: the
    /// decorrelated subquery's rewrite table must not compete for it.
    #[test]
    fn an_outer_column_named_like_a_scalar_subquery_column_is_not_ambiguous() {
        for sql in [
            "SELECT id, (SELECT COUNT(*) FROM users r WHERE r.id = o.id) FROM events o",
            "SELECT (SELECT COUNT(*) FROM users r WHERE r.id = o.id), id FROM events o",
            "SELECT id, (SELECT MAX(r.id) FROM users r WHERE r.id = o.id) AS m FROM events o \
             ORDER BY id",
            "SELECT id, (SELECT COUNT(*) FROM users r WHERE r.id = o.id) c FROM events o \
             GROUP BY id HAVING id > 1",
            "SELECT id, (SELECT COUNT(*) FROM users r WHERE r.id = o.id AND id > 2) FROM events o",
            "SELECT id, (SELECT COUNT(*) FROM users WHERE users.id = events.id) FROM events",
        ] {
            let query = bind(sql).unwrap_or_else(|error| panic!("{sql}: {error}"));
            let id = query
                .projection
                .iter()
                .find(|item| item.name == "id")
                .unwrap_or_else(|| panic!("{sql}: no id column"));
            let resolved = match &id.expr.kind {
                BoundExprKind::GroupKey(index) => &query.group_by[*index].kind,
                other => other,
            };
            assert!(
                matches!(resolved, BoundExprKind::Column(column)
                    if column.table_id == TableId::new(11) && column.name == "id"),
                "{sql}: id must be the outer table's column, got {resolved:?}"
            );
        }
    }

    #[test]
    fn mysql_literal_forms_bind() {
        let query = bind(
            "SELECT \"dq\", N'nat', X'41', 0x42, b'101', 18446744073709551616, _latin1'ascii' FROM dual",
        )
        .expect("binds");
        let literals = query
            .projection
            .iter()
            .map(|item| {
                crate::text_charset::literal_value(&item.expr)
                    .expect("constant literal")
                    .into_owned()
            })
            .collect::<Vec<_>>();
        assert_eq!(literals[0], Value::Utf8("dq".to_owned()));
        assert_eq!(literals[1], Value::Utf8("nat".to_owned()));
        assert_eq!(literals[2], Value::Binary(vec![0x41]));
        assert_eq!(literals[3], Value::Binary(vec![0x42]));
        assert_eq!(literals[4], Value::Binary(vec![0b101]));
        assert_eq!(literals[5], Value::Utf8("18446744073709551616".to_owned()));
        assert_eq!(
            query.projection[5].expr.data_type,
            Some(DataType::Decimal {
                precision: 20,
                scale: 0
            })
        );
        assert_eq!(literals[6], Value::Utf8("ascii".to_owned()));
        assert!(query.tables.is_empty(), "FROM DUAL is no table");
    }

    #[test]
    fn bit_operators_bind_as_unsigned_integers() {
        let query = bind("SELECT 1 | 2, 6 & 3, 5 ^ 1, 1 << 3, 16 >> 2").expect("binds");
        for item in &query.projection {
            assert_eq!(item.expr.data_type, Some(DataType::UInt64), "{}", item.name);
        }
    }

    #[test]
    fn the_session_database_is_a_string_inside_a_query() {
        let sql = "SELECT DATABASE(), schema() AS s FROM Events WHERE DATABASE() = 'analytics'";
        let catalog = catalog();
        let statement = parse_statement(sql).expect("parse");
        let query = Binder::new(&catalog, Some("analytics"))
            .with_source(sql)
            .bind(&statement)
            .expect("binds");
        assert_eq!(query.projection[0].name, "DATABASE()");
        for item in &query.projection {
            assert!(
                matches!(&item.expr.kind,
                    BoundExprKind::Literal(Value::Utf8(name)) if name == "analytics"),
                "{}",
                item.name
            );
        }
        // No default database: NULL, as the source answers.
        let query = Binder::new(&catalog, None)
            .bind(&parse_statement("SELECT DATABASE() AS d FROM analytics.Events").expect("parse"))
            .expect("binds");
        assert!(matches!(
            query.projection[0].expr.kind,
            BoundExprKind::Literal(Value::Null)
        ));
    }

    #[test]
    fn having_without_group_by_filters_the_select_list() {
        let query =
            bind("SELECT a, 2 AS b FROM (SELECT 1 AS a) t HAVING b = 2 AND a = 1").expect("binds");
        assert!(query.having.is_some(), "HAVING survives as a predicate");
        assert!(query.group_by.is_empty());
    }

    #[test]
    fn typed_string_literals_cast_to_their_type() {
        let query = bind("SELECT DATE '2024-02-29', TIME '10:11:12'").expect("binds");
        assert!(matches!(
            query.projection[0].expr.data_type,
            Some(DataType::Date32)
        ));
        assert!(matches!(
            query.projection[1].expr.data_type,
            Some(DataType::Time64 { .. })
        ));
    }

    /// `MySQL` names an unaliased output column by the text the user typed:
    /// case, spacing and all. A string literal is named by its value.
    /// `MySQL` merges numeric types left to right, and not symmetrically.
    #[test]
    fn a_float_stays_single_only_where_the_ordered_merge_keeps_it() {
        use DataType::{Float32, Float64, Int8, Int16, Int32, Int64, UInt64, Year};
        for types in [
            &[Float32, Int64][..],
            &[Float32, UInt64],
            &[Float32, Int16],
            &[Int16, Float32],
            &[Int8, Float32, Int64],
            &[Year, Float32],
            &[Float32, Float32],
        ] {
            assert!(super::float_stays_single(types), "{types:?}");
        }
        let decimal = DataType::Decimal {
            precision: 10,
            scale: 2,
        };
        for types in [
            &[Int64, Float32][..],
            &[UInt64, Float32],
            &[Float32, Int32],
            &[Int32, Float32],
            &[Float32, Float64],
            &[Float32, decimal],
            &[Int16, Int64, Float32],
            &[Int16, Int64],
        ] {
            assert!(!super::float_stays_single(types), "{types:?}");
        }
    }

    /// A negated unsigned constant is a BIGINT where its value fits one
    /// and a DECIMAL only past the signed range, as `MySQL` types it.
    #[test]
    fn a_negated_unsigned_constant_is_typed_by_its_value() {
        let wide = |precision| {
            Some(DataType::Decimal {
                precision,
                scale: 0,
            })
        };
        for (expression, expected) in [
            ("-CAST(5 AS UNSIGNED)", Some(DataType::Int64)),
            ("-CAST(0 AS UNSIGNED)", Some(DataType::Int64)),
            ("-BIT_COUNT(7)", Some(DataType::Int64)),
            ("-(5 | 2)", Some(DataType::Int64)),
            ("-(1 << 3)", Some(DataType::Int64)),
            ("-(~0 >> 1)", Some(DataType::Int64)),
            (
                "-CAST(9223372036854775807 AS UNSIGNED)",
                Some(DataType::Int64),
            ),
            ("-~1", wide(21)),
            ("-(1 << 63)", wide(21)),
            ("-((~0 >> 1) + 1)", wide(21)),
            ("-CAST(9223372036854775808 AS UNSIGNED)", wide(21)),
            ("-18446744073709551615", wide(20)),
        ] {
            let query = bind(&format!("SELECT {expression} FROM Events")).expect(expression);
            assert_eq!(query.projection[0].expr.data_type, expected, "{expression}");
        }
    }

    /// Constant text that is not a written literal is compared with a
    /// calendar column under the literal's rule, computed on the text's
    /// side: the column is never wrapped.
    #[test]
    fn constant_text_beside_a_calendar_column_leaves_the_column_bare() {
        let stays = TableEntry::new(
            TableId::new(31),
            "stays",
            TableSchema::new(
                1,
                vec![
                    Column::new(1, "id", DataType::UInt64, false),
                    Column::new(2, "stay_date", DataType::Date32, true),
                    Column::new(3, "created_at", DataType::DateTime64 { fsp: 3 }, true),
                    Column::new(4, "note", DataType::Utf8, true),
                ],
            )
            .expect("schema"),
            TableStatistics::default(),
        )
        .expect("table");
        let database = DatabaseEntry::new(DatabaseId::new(9), "inn", [stays]).expect("database");
        let catalog = CatalogSnapshot::new([database]).expect("catalog");
        let filter = |condition: &str| {
            let sql = format!("SELECT id FROM stays WHERE {condition}");
            let statement = parse_statement(&sql).expect("parse");
            Binder::new(&catalog, Some("inn"))
                .bind(&statement)
                .unwrap_or_else(|error| panic!("{condition}: {error}"))
                .filter
                .expect("filter")
        };
        for (condition, date_only, fsp) in [
            ("stay_date >= CONCAT('2024-03-05', ' 00:00:01')", true, 0),
            ("stay_date = DATE_FORMAT(NOW(), '%Y-%m-%d')", true, 0),
            ("created_at < CONCAT('2024-03-05', '')", false, 3),
            ("created_at <= (SELECT MAX(note) FROM stays)", false, 3),
        ] {
            let BoundExprKind::Binary { left, right, .. } = filter(condition).kind else {
                panic!("{condition} is one comparison");
            };
            assert!(
                matches!(left.kind, BoundExprKind::Column(_)),
                "{condition}: the column is compared as it stands, not {left:?}"
            );
            assert!(
                matches!(
                    right.kind,
                    BoundExprKind::Scalar {
                        function: crate::ScalarFunction::CalendarBound {
                            date_only: bound_date,
                            fsp: bound_fsp,
                            strict: true,
                            shapeless: true,
                        },
                        ..
                    } if bound_date == date_only && bound_fsp == fsp
                ),
                "{condition}: {right:?}"
            );
        }
        // Text that reads a row is not a constant: beside a DATE it is
        // read as a DATE for that row.
        let BoundExprKind::Binary { right, .. } = filter("stay_date = CONCAT(note, '')").kind
        else {
            panic!("one comparison");
        };
        assert!(!matches!(
            right.kind,
            BoundExprKind::Scalar {
                function: crate::ScalarFunction::CalendarBound { .. },
                ..
            }
        ));
        // The bound itself, as a written literal would be compared.
        for (text, date_only, fsp, expected) in [
            ("2024-03-05", true, 0, Some("2024-03-05")),
            ("2024-03-05 00:00:00", true, 0, Some("2024-03-05")),
            ("2024-3-5", true, 0, Some("2024-03-05")),
            ("2024-03-05 00:00:01", true, 0, Some("2024-03-05 00:00:01")),
            ("2024-03-05", false, 3, Some("2024-03-05 00:00:00.000")),
            (
                "2024-03-05 10:00:00.5",
                false,
                0,
                Some("2024-03-05 10:00:00.5"),
            ),
            ("2024-03-04 23:59:59.9999999", true, 0, Some("2024-03-05")),
        ] {
            assert_eq!(
                super::calendar_comparison_text(text, date_only, fsp, true, true)
                    .expect(text)
                    .as_deref(),
                expected,
                "{text}"
            );
        }
        for text in ["junk", "", " x"] {
            assert!(super::calendar_comparison_text(text, true, 0, true, true).is_err());
            assert_eq!(
                super::calendar_comparison_text(text, true, 0, true, false),
                Ok(None)
            );
        }
    }

    /// `MySQL` names an unaliased NULL literal `NULL` whatever its case.
    #[test]
    fn an_unaliased_null_literal_is_named_in_capitals() {
        let sql = "SELECT null, Null, NULL, null AS n";
        let catalog = catalog();
        let statement = parse_statement(sql).expect("parse");
        let query = Binder::new(&catalog, Some("analytics"))
            .with_source(sql)
            .bind(&statement)
            .expect("binds");
        let names = query
            .projection
            .iter()
            .map(|item| item.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, ["NULL", "NULL", "NULL", "n"]);
    }

    /// A constant beside a YEAR column is the year the column would store.
    #[test]
    fn a_constant_compared_with_a_year_column_is_read_as_a_year() {
        let vintages = TableEntry::new(
            TableId::new(21),
            "vintages",
            TableSchema::new(
                1,
                vec![
                    Column::new(1, "id", DataType::UInt64, false),
                    Column::new(2, "y", DataType::Year, true),
                ],
            )
            .expect("schema"),
            TableStatistics::default(),
        )
        .expect("table");
        let database =
            DatabaseEntry::new(DatabaseId::new(8), "cellar", [vintages]).expect("database");
        let catalog = CatalogSnapshot::new([database]).expect("catalog");
        let filter = |condition: &str| {
            let sql = format!("SELECT id FROM vintages WHERE {condition}");
            let statement = parse_statement(&sql).expect("parse");
            let query = Binder::new(&catalog, Some("cellar"))
                .bind(&statement)
                .expect("binds");
            format!("{:?}", query.filter.expect("filter"))
        };
        for (condition, year) in [
            ("y = 10", "UInt64(2010)"),
            ("y = 69", "UInt64(2069)"),
            ("y = 70", "UInt64(1970)"),
            ("99 = y", "UInt64(1999)"),
            ("y < 10.5", "UInt64(2011)"),
            ("y <=> 10.4", "UInt64(2010)"),
            ("y = '11'", "UInt64(2011)"),
            ("y = '0'", "UInt64(2000)"),
            ("y = '0000'", "UInt64(0)"),
            ("y = 0", "UInt64(0)"),
            ("y BETWEEN 10 AND 2011", "UInt64(2010)"),
            ("NULLIF(10.1, y) IS NULL", "UInt64(2010)"),
        ] {
            let bound = filter(condition);
            assert!(bound.contains(year), "{condition}: {bound}");
        }
        // No year is 100 or 2156, an IN list compares as written, and only
        // the column itself converts its comparand.
        for (condition, raw) in [
            ("y < 100", "UInt64(20"),
            ("y = 2156", "UInt64(20"),
            ("y IN (10, 11)", "UInt64(20"),
            ("y + 0 = 10", "UInt64(20"),
        ] {
            let bound = filter(condition);
            assert!(!bound.contains(raw), "{condition}: {bound}");
        }
    }

    #[test]
    fn unaliased_output_columns_are_named_by_their_source_text() {
        let sql = "SELECT floor(5.5), round(5.64,1), 'abc', 1 +  1, CONCAT('a', 'b') AS joined, _utf8mb4'12', N'xyz', null, (Null), -null";
        let catalog = catalog();
        let statement = parse_statement(sql).expect("parse");
        let query = Binder::new(&catalog, Some("analytics"))
            .with_source(sql)
            .bind(&statement)
            .expect("binds");
        let names = query
            .projection
            .iter()
            .map(|item| item.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            [
                "floor(5.5)",
                "round(5.64,1)",
                "abc",
                "1 +  1",
                "joined",
                "12",
                "xyz",
                "NULL",
                "NULL",
                "-null"
            ]
        );

        // Without the text, the parser's rendering stands in.
        let query = Binder::new(&catalog, Some("analytics"))
            .bind(&statement)
            .expect("binds");
        assert_eq!(query.projection[0].name, "FLOOR(5.5)");
    }

    #[test]
    fn a_name_that_spells_a_keyword_does_not_end_a_label() {
        let sql = "SELECT t.from + 1, t.all + 1, id + offset, t.`union` + 1, `limit` + 1, t.id FROM \
                   (SELECT id, id AS `from`, id AS `all`, id AS offset, id AS `union`, id AS `limit` \
                   FROM events) t";
        let statement = parse_statement(sql).expect("parse");
        let query = Binder::new(&catalog(), Some("analytics"))
            .with_source(sql)
            .bind(&statement)
            .expect("binds");
        assert_eq!(
            query
                .projection
                .iter()
                .map(|item| item.name.as_str())
                .collect::<Vec<_>>(),
            [
                "t.from + 1",
                "t.all + 1",
                "id + offset",
                "t.`union` + 1",
                "`limit` + 1",
                "id"
            ]
        );
    }

    #[test]
    fn unaliased_names_preserve_literal_boundaries_and_discard_trailing_comments() {
        let catalog = catalog();
        for (sql, names) in [
            (
                "SELECT 'left' 'right', _utf8mb4 'first' 'second', +00042, 1 /* tail */",
                vec!["left", "first", "00042", "1"],
            ),
            ("SELECT 'a'  regexp 'A'", vec!["'a'  regexp 'A'"]),
            ("SELECT 1 # tail", vec!["1"]),
            ("SELECT 1 | 0b1011\nLIMIT 1", vec!["1 | 0b1011"]),
            ("SELECT 0b1011 | 0b1011 \n", vec!["0b1011 | 0b1011"]),
            (
                "SELECT 1 + /*!00000 2 */ + 3 /*!99999 noise*/ + 4",
                vec!["1 +  2  + 3  + 4"],
            ),
            ("SELECT 1 /*!080100\u{000b}+1*/ AS value", vec!["value"]),
        ] {
            let statement = parse_statement(sql).expect("parse");
            let query = Binder::new(&catalog, Some("analytics"))
                .with_source(sql)
                .bind(&statement)
                .expect("bind");
            assert_eq!(
                query
                    .projection
                    .iter()
                    .map(|p| p.name.as_str())
                    .collect::<Vec<_>>(),
                names
            );
        }
        let text = "é".repeat(200);
        let sql = format!("SELECT '{text}'");
        let statement = parse_statement(&sql).expect("parse");
        let query = Binder::new(&catalog, Some("analytics"))
            .with_source(&sql)
            .bind(&statement)
            .expect("bind");
        assert_eq!(query.projection[0].name, "é".repeat(127));
    }

    #[test]
    fn expression_labels_follow_ignore_space_without_changing_literal_labels() {
        let catalog = catalog();
        for (mode, expected) in [("", "NULL IS NULL"), ("IGNORE_SPACE", "NULL IS NULL   ")] {
            crate::with_parse_mode(crate::ParseMode::from_sql_mode(mode), || {
                let sql = "SELECT NULL IS NULL   FROM DUAL";
                let statement = parse_statement(sql).expect("parse");
                let query = Binder::new(&catalog, Some("analytics"))
                    .with_source(sql)
                    .bind(&statement)
                    .expect("bind");
                assert_eq!(query.projection[0].name, expected);
                let sql = "SELECT NULL /* comment */ FROM DUAL";
                let statement = parse_statement(sql).expect("parse");
                let query = Binder::new(&catalog, Some("analytics"))
                    .with_source(sql)
                    .bind(&statement)
                    .expect("bind");
                assert_eq!(query.projection[0].name, "NULL");
            });
        }
    }

    #[test]
    fn a_bit_literal_ending_an_item_keeps_no_trailing_space_under_ignore_space() {
        let catalog = catalog();
        // A client that announces IGNORE_SPACE gets the lookahead whitespace
        // after a word in the name; `0b11` is a number, not a word.
        crate::with_parse_mode(crate::ParseMode::from_sql_mode("IGNORE_SPACE"), || {
            for (sql, names) in [
                ("SELECT id + 0b11\nFROM users", vec!["id + 0b11"]),
                (
                    "SELECT 1 | 0b1011  , id + 0b1 \n FROM users",
                    vec!["1 | 0b1011", "id + 0b1"],
                ),
                // A column that merely looks like one keeps its space.
                ("SELECT 1 + id \nFROM users", vec!["1 + id \n"]),
            ] {
                let statement = parse_statement(sql).expect("parse");
                let query = Binder::new(&catalog, Some("analytics"))
                    .with_source(sql)
                    .bind(&statement)
                    .expect("bind");
                assert_eq!(
                    query
                        .projection
                        .iter()
                        .map(|item| item.name.as_str())
                        .collect::<Vec<_>>(),
                    names,
                    "{sql}"
                );
            }
        });
    }

    #[test]
    fn qualified_identifier_labels_stop_before_trailing_space() {
        let catalog = catalog();
        crate::with_parse_mode(crate::ParseMode::from_sql_mode("IGNORE_SPACE"), || {
            let sql = "SELECT t.v<=>t.v   , v<=>v   , - v   , - t.v   FROM (SELECT 1 v) t";
            let statement = parse_statement(sql).expect("parse");
            let query = Binder::new(&catalog, Some("analytics"))
                .with_source(sql)
                .bind(&statement)
                .expect("bind");
            assert_eq!(
                query
                    .projection
                    .iter()
                    .map(|item| item.name.as_str())
                    .collect::<Vec<_>>(),
                ["t.v<=>t.v", "v<=>v   ", "- v   ", "- t.v"]
            );
        });
    }

    /// A schema on `MySQL` 5.x's default is now queryable, not just readable.
    #[test]
    fn a_general_ci_column_resolves_to_general_ci() {
        for sql in [
            "SELECT label FROM legacy WHERE label = 'a'",
            "SELECT label, COUNT(*) FROM legacy GROUP BY label",
            "SELECT DISTINCT label FROM legacy",
            "SELECT label FROM legacy ORDER BY label",
            "SELECT MIN(label) FROM legacy",
        ] {
            let bound = bind(sql).unwrap_or_else(|error| panic!("{sql}: {error}"));
            assert_eq!(bound.text_collation, "utf8mb4_general_ci", "{sql}");
        }
    }

    /// Both halves are supported and they still cannot meet: `general_ci` and
    /// `0900_ai_ci` disagree about trailing spaces and about every character
    /// above the BMP, so the comparison has no single right answer.
    /// A column the grouped key determines is answered, not refused.
    ///
    /// `MySQL` under `ONLY_FULL_GROUP_BY` accepts this: grouping by a primary
    /// key fixes every other column of the row, so selecting one is
    /// unambiguous. It reads as `ANY_VALUE` because that is what "one value per
    /// group" means to the executor - the group cannot be split on a column
    /// that does not vary within it.
    #[test]
    fn a_column_determined_by_the_grouped_key_is_answered() {
        let bound = bind("SELECT id, Name FROM Events GROUP BY id").expect("bind");
        assert!(matches!(
            bound.projection[0].expr.kind,
            BoundExprKind::GroupKey(0)
        ));
        assert!(matches!(
            bound.projection[1].expr.kind,
            BoundExprKind::Aggregate(1)
        ));
        assert_eq!(bound.aggregates.len(), 1);
        assert_eq!(bound.aggregates[0].function, AggregateFunction::AnyValue);
    }

    /// Grouping by a column that is not a key decides nothing else about the
    /// row, and the refusal stands. This is the load-bearing half: an
    /// analysis that determined too much would answer with an arbitrary
    /// value where `MySQL` reports an error.
    #[test]
    fn a_non_key_grouping_determines_nothing() {
        assert!(matches!(
            bind("SELECT Events.active, COUNT(*) FROM Events GROUP BY Events.Name"),
            Err(BindError::UngroupedColumn(_)),
        ));
        // `amount` belongs to a table with no unique key at all, so even
        // grouping by every column of another table cannot reach it.
        assert!(matches!(
            bind("SELECT payments.amount, COUNT(*) FROM Events, payments GROUP BY Events.id"),
            Err(BindError::UngroupedColumn(_)),
        ));
    }

    /// A reported shape: `GROUP BY fact.plan_id` while selecting
    /// `plan.plan_name` off a LEFT JOIN on that same key. The
    /// join equality carries the grouping key onto the dimension's primary
    /// key, and the primary key fixes the name.
    #[test]
    fn an_equality_carries_the_grouping_key_across_a_join() {
        for sql in [
            "SELECT users.email, COUNT(*) FROM Events \
             JOIN users ON users.id = Events.id GROUP BY Events.id",
            "SELECT users.email, COUNT(*) FROM Events \
             LEFT JOIN users ON users.id = Events.id GROUP BY Events.id",
            // The reported shape: a second ON conjunct that the grouping key
            // does not decide does not undo the first one.
            "SELECT users.email, COUNT(*) FROM Events \
             LEFT JOIN users ON users.id = Events.id AND users.email = Events.Name \
             GROUP BY Events.id",
            // WHERE carries it too, and a constant decides outright.
            "SELECT users.email, COUNT(*) FROM Events, users \
             WHERE users.id = Events.id GROUP BY Events.id",
            "SELECT Events.Name, COUNT(*) FROM Events WHERE Events.Name = 'x'",
        ] {
            bind(sql).unwrap_or_else(|error| panic!("{sql}: {error}"));
        }
        // The join equality runs one way only: grouping by the dimension's
        // NAME does not decide which fact row was joined.
        assert!(matches!(
            bind(
                "SELECT Events.Name, COUNT(*) FROM Events \
                 JOIN users ON users.id = Events.id GROUP BY users.email"
            ),
            Err(BindError::UngroupedColumn(_)),
        ));
    }

    /// Each subquery's alias hides an outer relation of the same name, so a
    /// second EXISTS reusing the first's alias still becomes a join - under a
    /// name of its own, so the two relations never share an identity.
    #[test]
    fn exists_subqueries_reusing_an_alias_both_decorrelate() {
        let query = bind(
            "SELECT e.id FROM Events e \
             WHERE EXISTS (SELECT 1 FROM users u WHERE u.id = e.id AND u.email = 'a') \
             AND NOT EXISTS (SELECT 1 FROM users u WHERE u.id = e.id AND u.email = 'b')",
        )
        .expect("both subqueries decorrelate");
        let joins = &query.from[0].joins;
        assert_eq!(
            joins.iter().map(|join| join.kind).collect::<Vec<_>>(),
            [BoundJoinKind::Semi, BoundJoinKind::Anti]
        );
        assert!(
            !joins[0]
                .table
                .relation_name
                .eq_ignore_ascii_case(&joins[1].table.relation_name)
        );
    }

    /// An INNER join's subquery moves to WHERE to reach decorrelation, but
    /// not when a RIGHT join follows it: that join makes the inner join the
    /// right input of a left join, and a WHERE over its null-extended rows
    /// answers a different question.
    #[test]
    fn a_subquery_stays_in_an_inner_join_that_a_right_join_follows() {
        let hoisted = bind(
            "SELECT e.id FROM Events e \
             JOIN users u ON u.id = e.id AND EXISTS (SELECT 1 FROM users w WHERE w.id = u.id)",
        )
        .expect("the subquery reaches decorrelation");
        assert!(
            hoisted.from[0]
                .joins
                .iter()
                .any(|join| join.kind == BoundJoinKind::Semi),
            "an inner join alone hoists its subquery"
        );
        let kept = bind(
            "SELECT c.id FROM Events e \
             JOIN users u ON u.id = e.id AND EXISTS (SELECT 1 FROM users w WHERE w.id = u.id) \
             RIGHT JOIN Events c ON c.id = e.id",
        )
        .expect("the subquery stays in the ON it was written in");
        assert!(
            kept.filter.is_none(),
            "nothing moved to WHERE: {:?}",
            kept.filter
        );
    }

    /// A reported correlated-scalar shape, both directions. The negative case is the
    /// load-bearing one: accepting it would return an arbitrary value per
    /// group, which is worse than the refusal it replaces.
    #[test]
    fn a_scalar_correlating_on_a_grouping_key_is_accepted() {
        // Qualified throughout, as the reported query is: decorrelation
        // exposes the correlation key on the derived table, so a BARE column
        // name would collide with the outer one.
        bind(
            "SELECT s.id, (SELECT COUNT(*) FROM Events e WHERE e.id = s.id) AS total, \
             COUNT(*) AS c FROM Events s GROUP BY s.id",
        )
        .expect("a scalar correlating only on the grouping key has one value per group");
    }

    #[test]
    fn a_scalar_correlating_off_the_grouping_key_still_refuses() {
        assert!(
            matches!(
                bind(
                    "SELECT s.id, (SELECT COUNT(*) FROM Events e WHERE e.name = s.name) \
                     AS total, COUNT(*) AS c FROM Events s GROUP BY s.id",
                ),
                Err(BindError::UngroupedSubquery)
            ),
            "a scalar correlating off the grouping key has several values per group"
        );
    }

    /// A rejection must name something the author wrote.
    #[test]
    fn a_grouped_correlated_scalar_is_refused_without_naming_an_internal() {
        // Decorrelation turns the subquery into a derived join called
        // __scalar_N with a __scalar_value column. A user was told
        // "column __scalar_2.__scalar_value is neither grouped nor
        // aggregated" and could not act on it: neither name appears in the
        // SQL they submitted.
        let error = bind(
            "SELECT id, (SELECT COUNT(*) FROM Events e WHERE e.name = Events.name) AS total, \
             COUNT(*) AS c FROM Events GROUP BY id",
        )
        .expect_err("a correlated scalar under GROUP BY is still refused");
        let message = error.to_string();
        assert!(
            !message.contains("__scalar"),
            "the rejection leaks a rewrite artefact: {message}"
        );
    }

    /// `GROUP BY 2` names the second SELECT item.
    ///
    /// A query grouping by a CASE expression has no other way to say it
    /// without repeating the whole expression, and `MySQL` reads a bare
    /// unsigned integer here positionally.
    #[test]
    fn group_by_resolves_a_positional_ordinal() {
        let bound = bind(
            "SELECT Name, CASE WHEN active THEN 'on' ELSE 'off' END AS side, COUNT(*) \
             FROM Events GROUP BY Name, 2",
        )
        .expect("positional grouping binds");
        assert_eq!(bound.group_by.len(), 2, "both keys are grouped");
    }

    /// The alias outranks a column of the same name, because `MySQL` says so.
    ///
    /// Measured, not reasoned: on `MySQL` 8.4, `SELECT id, COUNT(*) AS tag
    /// FROM t GROUP BY id HAVING tag > 5` against a table whose `tag` column
    /// holds 10, 20 and 30 returns no rows - it compares the count, not the
    /// column. Preferring the column looks like the safe choice and would
    /// have answered three rows where `MySQL` answers none.
    ///
    /// Asserted on the bound plan rather than on success or failure: an
    /// integer is a valid predicate in `MySQL`, so both readings bind, and
    /// only the shape says which one was taken.
    #[test]
    fn a_having_alias_outranks_a_column_of_the_same_name() {
        let bound =
            bind("SELECT COUNT(*) AS active, Name FROM Events GROUP BY Name HAVING active > 0")
                .expect("binds either way");
        let having = bound.having.as_ref().expect("HAVING is present");
        let BoundExprKind::Binary { left, .. } = &having.kind else {
            panic!("HAVING is a comparison");
        };
        assert!(
            matches!(left.kind, BoundExprKind::Aggregate(_)),
            "HAVING resolved to {:?} - the Boolean column - instead of the aliased count",
            left.kind,
        );
    }

    /// HAVING may name a SELECT alias rather than repeat its expression.
    #[test]
    fn having_resolves_a_select_alias() {
        bind("SELECT Name, COUNT(*) AS n FROM Events GROUP BY Name HAVING n > 2")
            .expect("alias in HAVING binds");
    }

    /// An alias that shares its name with a table in scope still resolves:
    /// the collision is with a relation, not a column, and one of the
    /// production queries aliases a count as `orders` while querying orders.
    #[test]
    fn a_having_alias_may_share_a_name_with_a_table() {
        bind("SELECT Name, COUNT(*) AS users FROM Events GROUP BY Name HAVING users >= 1")
            .expect("alias shadowing a table name binds");
    }

    #[test]
    fn a_single_comparison_cannot_span_two_collations() {
        let error = bind("SELECT l.label FROM legacy l JOIN Events e ON l.label = e.Name")
            .expect_err("a cross-collation comparison must be refused");
        assert!(error.to_string().contains("collations"), "{error}");
    }

    /// A QUERY spanning two collations is answerable, and used to be refused.
    ///
    /// Each comparison here is internally consistent - the filter compares a
    /// `general_ci` column to a literal, the ordering sorts a `0900_ai_ci`
    /// one -
    /// and they are under no obligation to agree. `MySQL` answers this, and a
    /// schema part-way through a collation migration is full of it.
    #[test]
    fn separate_comparisons_may_use_different_collations() {
        for sql in [
            "SELECT e.Name FROM legacy l CROSS JOIN Events e \
             WHERE l.label = 'a' ORDER BY e.Name",
            "SELECT e.Name, COUNT(*) FROM legacy l CROSS JOIN Events e \
             WHERE l.label = 'a' GROUP BY e.Name",
        ] {
            bind(sql).unwrap_or_else(|error| panic!("{sql}: {error}"));
        }
    }

    /// Each ORDER BY key records its own collation, so two text columns sort
    /// by their own rules rather than by whichever the query resolved first.
    #[test]
    fn each_order_key_carries_its_own_collation() {
        // One ORDER BY, two collations: each key keeps its own, which is what
        // lets the sort order each column by its own rules.
        let bound = bind(
            "SELECT l.label, e.Name FROM legacy l CROSS JOIN Events e ORDER BY l.label, e.Name",
        )
        .expect("bind");
        assert_eq!(
            bound
                .order_by
                .iter()
                .map(|key| key.collation)
                .collect::<Vec<_>>(),
            vec![Some("utf8mb4_general_ci"), Some("utf8mb4_0900_ai_ci")],
        );
    }

    /// A query that reads no text still resolves to something, so operators
    /// never carry an Option they cannot act on.
    #[test]
    fn a_query_without_text_takes_the_default() {
        let bound = bind("SELECT 1 FROM legacy").expect("bind");
        assert_eq!(bound.text_collation, crate::DEFAULT_TEXT_COLLATION);
    }

    #[test]
    fn unsupported_source_collations_project_but_never_compare_silently() {
        bind("SELECT name FROM legacy").expect("lossless projection is collation-independent");
        for sql in [
            "SELECT name FROM legacy WHERE name = 'a'",
            "SELECT name, COUNT(*) FROM legacy GROUP BY name",
            "SELECT DISTINCT name FROM legacy",
            "SELECT name FROM legacy ORDER BY name",
            "SELECT MIN(name) FROM legacy",
            "SELECT name LIKE 'a%' FROM legacy",
            "SELECT CONCAT(e.Name, l.name) AS x FROM Events e CROSS JOIN legacy l ORDER BY x",
        ] {
            let error = bind(sql).expect_err("unsupported collation must reject");
            assert!(
                error.to_string().contains("utf8mb4_polish_ci"),
                "{sql}: {error}"
            );
        }
    }

    #[test]
    fn explicit_collate_accepts_only_the_declared_text_profile() {
        bind("SELECT Name COLLATE utf8mb4_0900_ai_ci FROM Events ORDER BY Name")
            .expect("declared collation");
        bind("SELECT 'a' COLLATE utf8mb4_0900_ai_ci = 'A'")
            .expect("literal with declared collation");
        bind("SELECT Name COLLATE utf8mb4_bin FROM Events").expect("bin is a declared profile");
        // Replicated text is stored transcoded to UTF-8, so a supported
        // override applies even over an unsupported source collation.
        bind("SELECT name COLLATE utf8mb4_0900_ai_ci FROM legacy")
            .expect("override over a transcoded profile");

        let sql = "SELECT 1 COLLATE utf8mb4_0900_ai_ci";
        let error = bind(sql).expect_err("unsupported collation boundary");
        assert!(error.to_string().contains("unsupported"), "{sql}: {error}");
    }

    #[test]
    fn decorrelates_exists_with_derived_filter_and_two_equalities() {
        let query = bind(
            "SELECT e.id FROM Events e WHERE NOT EXISTS (\
             SELECT 1 FROM users u WHERE u.id = e.id AND u.id = e.id DIV 10 AND u.email <> 'x')",
        )
        .expect("bind");
        assert_eq!(query.from.len(), 1);
        assert_eq!(query.from[0].joins.len(), 1);
    }

    #[test]
    fn resolves_aliases_columns_types_and_limits() {
        let query = bind(
            "SELECT e.id, e.Name AS label FROM Events AS e \
             WHERE e.active AND e.id >= 10 LIMIT 5, 20",
        )
        .expect("bind");

        assert_eq!(query.tables.len(), 1);
        assert_eq!(query.tables[0].relation_name, "e");
        assert_eq!(query.tables[0].schema_version, 3);
        assert_eq!(query.tables[0].row_count, Some(120));
        assert_eq!(
            query
                .projection
                .iter()
                .map(|item| item.name.as_str())
                .collect::<Vec<_>>(),
            ["id", "label"]
        );
        assert_eq!(
            query.limit,
            Some(crate::BoundLimit {
                offset: 5,
                count: 20
            })
        );
        assert_eq!(
            query.filter.as_ref().expect("filter").data_type,
            Some(DataType::Boolean)
        );
    }

    #[test]
    fn expands_qualified_and_unqualified_wildcards_in_source_order() {
        let query = bind("SELECT e.*, users.email FROM Events e, users").expect("bind");
        assert_eq!(
            query
                .projection
                .iter()
                .map(|item| item.name.as_str())
                .collect::<Vec<_>>(),
            ["id", "Name", "active", "email"]
        );
    }

    #[test]
    fn binds_literals_and_numeric_coercion() {
        let query =
            bind("SELECT 1 + 2.5 AS total, NULL AS absent, 'hi' AS greeting").expect("bind");
        let total = &query.projection[0].expr;
        // INT + DECIMAL unifies to DECIMAL, as MySQL does. This asserted
        // Float64 only because a dotted literal used to be typed Float64.
        assert!(
            matches!(total.data_type, Some(DataType::Decimal { scale: 1, .. })),
            "expected a decimal total, got {:?}",
            total.data_type
        );
        assert!(matches!(
            total.kind,
            BoundExprKind::Binary {
                op: BinaryOp::Add,
                ..
            }
        ));
        assert_eq!(
            query.projection[1].expr.kind,
            BoundExprKind::Literal(Value::Null)
        );
        assert_eq!(
            query.projection[2].expr.kind,
            BoundExprKind::Literal(Value::Utf8("hi".to_owned()))
        );
    }

    #[test]
    fn rejects_unknown_and_ambiguous_names() {
        assert_eq!(
            bind("SELECT missing FROM Events"),
            Err(BindError::UnknownColumn("missing".to_owned()))
        );
        assert_eq!(
            bind("SELECT id FROM Events, users"),
            Err(BindError::AmbiguousColumn("id".to_owned()))
        );
        assert_eq!(
            bind("SELECT * FROM missing"),
            Err(BindError::UnknownTable {
                database: "Analytics".to_owned(),
                table: "missing".to_owned()
            })
        );
    }

    #[test]
    fn binds_explicit_inner_and_left_join_chains() {
        let query = bind(
            "SELECT e.Name, u.email FROM Events e \
             INNER JOIN users u ON e.id = u.id",
        )
        .expect("inner join");
        assert_eq!(query.from.len(), 1);
        assert_eq!(query.from[0].joins.len(), 1);
        assert_eq!(query.from[0].joins[0].kind, BoundJoinKind::Inner);
        assert!(query.from[0].joins[0].condition.is_some());

        let query = bind(
            "SELECT e.Name, u.email FROM Events e \
             LEFT JOIN users u ON e.id = u.id",
        )
        .expect("left join");
        assert_eq!(query.from[0].joins[0].kind, BoundJoinKind::Left);

        let query = bind(
            "SELECT e.Name, u.email FROM \
             (Events e INNER JOIN users u ON e.id = u.id)",
        )
        .expect("parenthesized inner join group");
        assert_eq!(query.from.len(), 1);
        assert_eq!(query.from[0].joins.len(), 1);
        assert_eq!(query.from[0].joins[0].kind, BoundJoinKind::Inner);

        let query = bind("SELECT * FROM (Events e LEFT JOIN users u ON e.id = u.id)")
            .expect("complete parenthesized left join group");
        assert_eq!(query.from[0].joins[0].kind, BoundJoinKind::Left);
        let query = bind(
            "SELECT * FROM (Events e LEFT JOIN users u ON e.id = u.id) \
             JOIN payments p ON p.amount = e.id",
        )
        .expect("root parenthesized left join followed by inner join");
        assert_eq!(query.from[0].joins.len(), 2);
        assert_eq!(query.from[0].joins[0].kind, BoundJoinKind::Left);
        assert_eq!(query.from[0].joins[1].kind, BoundJoinKind::Inner);

        let query = bind(
            "SELECT e.id, u.email, manager.email FROM Events e \
             LEFT JOIN (users u LEFT JOIN users manager ON manager.id = u.id) \
             ON u.id = e.id",
        )
        .expect("bushy right-side outer join group");
        assert_eq!(query.tables.len(), 3);
        assert!(query.from[0].joins[0].table.input.is_some());
        assert!(!query.projection[0].expr.nullable);
        assert!(query.projection[1].expr.nullable);
        assert!(query.projection[2].expr.nullable);
    }

    #[test]
    fn decimal_equality_remains_an_extractable_join_key() {
        let query = bind(
            "SELECT p.amount FROM payments p \
             JOIN payments q ON p.amount = q.amount",
        )
        .expect("decimal equi-join binds");
        let condition = query.from[0].joins[0]
            .condition
            .as_ref()
            .expect("join condition");
        assert!(matches!(
            condition.kind,
            BoundExprKind::Binary {
                op: BinaryOp::Equal,
                ..
            }
        ));
    }
    #[test]
    fn rejects_unsupported_join_directions_and_constraints() {
        // Two-table RIGHT JOIN flips into a LEFT JOIN with swapped inputs.
        let query = bind("SELECT * FROM Events RIGHT JOIN users ON Events.id = users.id")
            .expect("right join flips");
        assert_eq!(query.from[0].joins[0].kind, BoundJoinKind::Left);
        assert_eq!(query.from[0].base.table_name, "users");
        // RIGHT JOIN inside a longer chain rewrites as `right LEFT JOIN
        // (prefix group)`: the preserved table becomes the base relation.
        let query = bind(
            "SELECT COUNT(*) FROM Events e JOIN users u ON e.id = u.id \
             RIGHT JOIN users x ON x.id = e.id",
        )
        .expect("chained right join rewrites");
        assert_eq!(query.from[0].base.relation_name, "x");
        assert_eq!(query.from[0].joins[0].kind, BoundJoinKind::Left);
        // USING desugars to the left-right equality with the join column
        // leading the wildcard once and the right copy shadowed.
        let query = bind("SELECT * FROM Events JOIN users USING (id)").expect("using join binds");
        assert_eq!(query.from[0].joins[0].kind, BoundJoinKind::Inner);
        assert!(query.from[0].joins[0].condition.is_some());
        let names = query
            .projection
            .iter()
            .map(|item| item.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names.iter().filter(|name| **name == "id").count(), 1);
        assert_eq!(names.first(), Some(&"id"));
        // NATURAL resolves the shared column names the same way.
        let query = bind("SELECT id FROM Events NATURAL JOIN users").expect("natural join binds");
        assert!(query.from[0].joins[0].condition.is_some());
    }

    #[test]
    fn binds_char_and_rand() {
        let query = bind("SELECT CHAR(77, 121, NULL), RAND() FROM Events").expect("binds");
        assert_eq!(query.projection.len(), 2);
        // The seeded form binds too, as MySQL's generator.
        assert!(bind("SELECT RAND(3) FROM Events").is_ok());
    }

    #[test]
    fn binds_mysql_time_cast_with_fractional_precision() {
        let query = bind("SELECT CAST('12:34:56.7896' AS TIME(3)) FROM Events").expect("binds");
        assert_eq!(
            query.projection[0].expr.data_type,
            Some(DataType::Time64 { fsp: 3 })
        );
    }

    #[test]
    fn binds_json_cast_as_a_typed_document() {
        let query = bind(r#"SELECT CAST('{"a":1}' AS JSON) FROM Events"#).expect("binds");
        assert_eq!(query.projection[0].expr.data_type, Some(DataType::Json));
    }

    #[test]
    fn a_json_branch_beside_another_type_makes_a_conditional_text() {
        for sql in [
            "SELECT IFNULL(CAST('[1]' AS JSON), 2) FROM Events",
            "SELECT COALESCE(2, CAST('[1]' AS JSON)) FROM Events",
            "SELECT IF(1 = 1, CAST('[1]' AS JSON), 2.50) FROM Events",
            "SELECT CASE WHEN 1 = 1 THEN 2 ELSE CAST('[1]' AS JSON) END FROM Events",
            "SELECT COALESCE(CAST('[1]' AS JSON), DATE '2024-01-01') FROM Events",
        ] {
            let query = bind(sql).expect("binds");
            assert_eq!(
                query.projection[0].expr.data_type,
                Some(DataType::Utf8),
                "{sql}"
            );
        }
        // Documents on every branch stay a document.
        let query = bind("SELECT IFNULL(CAST('[1]' AS JSON), CAST('2' AS JSON)) FROM Events")
            .expect("binds");
        assert_eq!(query.projection[0].expr.data_type, Some(DataType::Json));
    }

    #[test]
    fn convert_using_rejects_charsets_it_cannot_transcode() {
        for charset in [
            "utf8", "utf8mb3", "utf8mb4", "binary", "ucs2", "utf16", "utf16le", "utf32", "latin1",
            "koi8r",
        ] {
            bind(&format!("SELECT CONVERT(Name USING {charset}) FROM Events"))
                .unwrap_or_else(|error| panic!("{charset} should bind: {error:?}"));
        }
        for charset in ["ascii", "koi8u"] {
            assert!(matches!(
                bind(&format!("SELECT CONVERT(Name USING {charset}) FROM Events")),
                Err(BindError::InvalidScalarFunction(_))
            ));
        }
    }

    #[test]
    fn binds_year_cast_as_a_mysql_year_type() {
        let query = bind("SELECT CAST(69 AS YEAR) FROM Events").expect("binds");
        assert_eq!(query.projection[0].expr.data_type, Some(DataType::Year));
    }

    #[test]
    fn binds_the_one_argument_md5_form() {
        let query = bind("SELECT MD5(Name) FROM Events").expect("MD5 binds");
        assert_eq!(query.projection[0].expr.data_type, Some(DataType::Utf8));
        assert!(bind("SELECT MD5(Name, Name) FROM Events").is_err());
    }

    #[test]
    fn binds_json_and_regexp_optional_arguments() {
        let query = bind(
            "SELECT JSON_EXTRACT(Name, '$.a', '$.b'), \
             REGEXP_LIKE(Name, '^x', 'cm') FROM Events",
        )
        .expect("JSON paths and REGEXP match_type bind");
        assert_eq!(query.projection[0].expr.data_type, Some(DataType::Json));
        assert_eq!(query.projection[1].expr.data_type, Some(DataType::Boolean));
        // A binary operand binds: MySQL matches one, and refusing it here
        // rejected ordinary statements on any connection that ran
        // `SET NAMES binary`, where every unprefixed literal is binary.
        // Bytes that are not valid UTF-8 are still refused, at evaluation,
        // where the bytes themselves are in hand rather than only their type.
        for sql in [
            "SELECT REGEXP_LIKE(CAST(Name AS BINARY), 'x') FROM Events",
            "SELECT Name REGEXP CAST('x' AS BINARY) FROM Events",
            "SELECT REGEXP_LIKE(Name, _binary'x') FROM Events",
        ] {
            assert_eq!(
                bind(sql).expect(sql).projection[0].expr.data_type,
                Some(DataType::Boolean),
                "{sql}"
            );
        }
    }

    #[test]
    fn json_operations_follow_the_json_ladder() {
        let json = "JSON_EXTRACT(Name, '$.a')";
        // JSON-to-JSON comparison and key semantics ride MySQL's ladder now.
        for sql in [
            format!("SELECT {json} = {json} FROM Events"),
            format!("SELECT {json} IN ({json}) FROM Events"),
            format!("SELECT {json} BETWEEN {json} AND {json} FROM Events"),
            format!("SELECT {json} FROM Events GROUP BY {json}"),
            format!("SELECT DISTINCT {json} FROM Events"),
            format!("SELECT {json} AS document FROM Events ORDER BY document"),
            format!("SELECT COUNT(DISTINCT {json}) FROM Events"),
            format!("SELECT {json} FROM Events UNION SELECT {json} FROM Events"),
            format!("SELECT {json} FROM Events UNION ALL SELECT {json} FROM Events"),
        ] {
            bind(&sql).unwrap_or_else(|error| panic!("{sql}: {error}"));
        }
        // A JSON comparison binds as a byte comparison of ladder keys.
        let bound = bind(&format!("SELECT {json} = {json} FROM Events")).expect("json equality");
        assert_eq!(bound.projection[0].expr.data_type, Some(DataType::Boolean));
        // Text against JSON, MIN/MAX and a window's partitions and order
        // ride the ladder too.
        for sql in [
            format!("SELECT {json} = 'a' FROM Events"),
            format!("SELECT {json} IN ('a', 'b') FROM Events"),
            format!("SELECT MIN({json}), MAX({json}) FROM Events"),
            format!("SELECT ROW_NUMBER() OVER (PARTITION BY {json}) FROM Events"),
            format!("SELECT ROW_NUMBER() OVER (ORDER BY {json}) FROM Events"),
        ] {
            bind(&sql).unwrap_or_else(|error| panic!("{sql}: {error}"));
        }
        // Sorting by JSON inside GROUP_CONCAT follows a MySQL key that is
        // not the ladder, so that still refuses.
        assert!(
            bind(&format!(
                "SELECT GROUP_CONCAT(Name ORDER BY {json}) FROM Events"
            ))
            .is_err()
        );
    }

    #[test]
    fn decorrelates_canonical_scalar_aggregate_subqueries() {
        let query = bind(
            "SELECT Name, (SELECT COUNT(*) FROM users WHERE users.id = Events.id) FROM Events",
        )
        .expect("scalar subquery decorrelates");
        assert_eq!(query.from[0].joins.len(), 1);
        assert_eq!(query.from[0].joins[0].kind, BoundJoinKind::Left);
        // COUNT folds the missing-group NULL to zero.
        assert!(matches!(
            &query.projection[1].expr.kind,
            BoundExprKind::Scalar {
                function: crate::ScalarFunction::Coalesce,
                ..
            }
        ));
        // SUM keeps NULL for missing groups: a plain derived column.
        let query = bind(
            "SELECT (SELECT SUM(users.id) FROM users WHERE users.id = Events.id) AS total \
             FROM Events",
        )
        .expect("scalar sum decorrelates");
        assert!(matches!(
            &query.projection[0].expr.kind,
            BoundExprKind::Column(_)
        ));
        // Correlation through a non-key column uses a guarded scalar join;
        // the executor, rather than the binder, owns the cardinality check.
        let query =
            bind("SELECT (SELECT id FROM users WHERE users.email = Events.Name) FROM Events")
                .expect("non-unique scalar lookup decorrelates with a runtime guard");
        assert_eq!(query.from[0].joins[0].kind, BoundJoinKind::Scalar);
        // A lookup correlated through the inner table's complete unique key
        // is scalar by construction but uses the same guarded operator, so a
        // stale or incorrect metadata declaration cannot produce a wrong row.
        let query = bind(
            "SELECT (SELECT email FROM users WHERE users.id = Events.id) AS user_name FROM Events",
        )
        .expect("unique-key scalar lookup decorrelates");
        assert_eq!(query.from[0].joins.len(), 1);
        assert_eq!(query.from[0].joins[0].kind, BoundJoinKind::Scalar);
        assert!(matches!(
            &query.projection[0].expr.kind,
            BoundExprKind::Column(_)
        ));
    }

    #[test]
    fn an_aggregate_in_a_from_less_subquery_is_the_outer_querys() {
        // The subquery has no table, so the column - and with it the
        // aggregate - is the outer query's.
        for (written, direct) in [
            (
                "SELECT (SELECT SUM(id)) FROM Events",
                "SELECT SUM(id) FROM Events",
            ),
            (
                "SELECT (SELECT MAX(id) + 1 FROM DUAL) FROM Events",
                "SELECT MAX(id) + 1 FROM Events",
            ),
            (
                "SELECT (SELECT (SELECT SUM(id))) FROM Events",
                "SELECT SUM(id) FROM Events",
            ),
            (
                "SELECT active, (SELECT COUNT(id)) FROM Events GROUP BY active HAVING (SELECT MIN(id)) > 0",
                "SELECT active, COUNT(id) FROM Events GROUP BY active HAVING MIN(id) > 0",
            ),
        ] {
            let (written, direct) = (bind(written).expect(written), bind(direct).expect(direct));
            assert_eq!(written.aggregates, direct.aggregates);
            assert_eq!(written.having, direct.having);
            assert_eq!(
                written
                    .projection
                    .iter()
                    .map(|item| &item.expr)
                    .collect::<Vec<_>>(),
                direct
                    .projection
                    .iter()
                    .map(|item| &item.expr)
                    .collect::<Vec<_>>()
            );
        }
        // An aggregate that reads no column counts the subquery's one row.
        let own = bind("SELECT (SELECT COUNT(*)) FROM Events").expect("own aggregate");
        assert!(own.aggregates.is_empty(), "{:?}", own.aggregates);
        // WHERE cannot aggregate, so there the misuse stays an error.
        let error = bind("SELECT id FROM Events WHERE id = (SELECT MIN(id))").unwrap_err();
        assert!(
            matches!(error, BindError::GroupFunctionMisplaced(_)),
            "{error:?}"
        );
    }

    #[test]
    fn a_group_function_outside_an_aggregate_scope_is_misplaced() {
        // WHERE has no aggregate list; MySQL answers 1111, not a parse error.
        let error = bind("SELECT id FROM Events WHERE SUM(id) > 1").unwrap_err();
        assert!(
            matches!(error, BindError::GroupFunctionMisplaced(_)),
            "{error:?}"
        );
        // Inside another aggregate's arguments is the same misuse.
        let error = bind("SELECT SUM(SUM(id)) FROM Events").unwrap_err();
        assert!(
            matches!(error, BindError::GroupFunctionMisplaced(_)),
            "{error:?}"
        );
    }

    #[test]
    fn binds_datetime_helpers_and_inline_intervals() {
        let query = bind(
            "SELECT TIMESTAMPDIFF(SECOND, Name, Name), CEIL(id), FLOOR(id), \
             Name + INTERVAL 90 DAY, Name - INTERVAL 1 MONTH \
             FROM Events",
        )
        .expect("datetime helpers bind");
        assert_eq!(query.projection[0].expr.data_type, Some(DataType::Int64));
        assert_eq!(query.projection[1].expr.data_type, Some(DataType::UInt64));
        assert_eq!(query.projection[2].expr.data_type, Some(DataType::UInt64));
        assert_eq!(query.projection[3].expr.data_type, Some(DataType::Utf8));
        assert_eq!(query.projection[4].expr.data_type, Some(DataType::Utf8));
        let query = bind(
            "SELECT WEEK(Name, 1), WEEK(Name, 2), WEEK(Name, 4), WEEK(Name, 5), \
             WEEK(Name, 6), WEEK(Name, 7) FROM Events",
        )
        .expect("all literal WEEK modes bind");
        assert!(
            query
                .projection
                .iter()
                .all(|item| item.expr.data_type == Some(DataType::Int64))
        );
        // A week counts whole days and a quarter whole months.
        let query = bind(
            "SELECT TIMESTAMPDIFF(WEEK, Name, Name), TIMESTAMPDIFF(QUARTER, Name, Name) FROM Events",
        )
        .expect("week and quarter differences bind");
        assert!(
            query
                .projection
                .iter()
                .all(|item| item.expr.data_type == Some(DataType::Int64))
        );
        assert!(matches!(
            bind("SELECT TIMESTAMPDIFF(FORTNIGHT, Name, Name) FROM Events"),
            Err(BindError::UnsupportedExpression(_))
        ));
    }

    #[test]
    fn applies_mysql_scalar_coercion_and_rejects_unsupported_syntax_explicitly() {
        let query = bind("SELECT Name + active FROM Events WHERE Name").expect("MySQL coercion");
        assert_eq!(query.projection[0].expr.data_type, Some(DataType::Float64));
        assert!(matches!(
            bind("SELECT * FROM Events FETCH FIRST 1 ROW ONLY"),
            Err(BindError::UnsupportedQueryClause(_))
        ));
        let date =
            bind("SELECT STR_TO_DATE('29th February 2024', '%D %M %Y')").expect("ordinal date");
        assert_eq!(date.projection[0].expr.data_type, Some(DataType::Date32));
    }

    /// A literal declared as bytes spells the same text a character literal
    /// does, and the declared result type has to agree. This matters on every
    /// connection that ran `SET NAMES binary`, where each unprefixed literal
    /// arrives binary - so the same statement text would otherwise take one
    /// result type on one connection and a different one on the next.
    ///
    /// Each pair below is checked as a pair on purpose: a fix that reads the
    /// binary spelling but drifts from the text spelling is still a parity bug.
    #[test]
    fn a_binary_literal_declares_what_the_same_text_literal_declares() {
        for (text, binary) in [
            // The format decides the shape: a date-only format is a DATE, and
            // reading only the character spelling sent the byte spelling to
            // the dynamic branch, which declares DATETIME(6).
            (
                "SELECT STR_TO_DATE('2001-01-01', '%Y-%m-%d')",
                "SELECT STR_TO_DATE(_binary'2001-01-01', _binary'%Y-%m-%d')",
            ),
            // A binary format beside a character value was enough on its own.
            (
                "SELECT STR_TO_DATE('2001-01-01', '%Y-%m-%d')",
                "SELECT STR_TO_DATE('2001-01-01', _binary'%Y-%m-%d')",
            ),
            (
                "SELECT STR_TO_DATE('01:02:03', '%H:%i:%s')",
                "SELECT STR_TO_DATE(_binary'01:02:03', _binary'%H:%i:%s')",
            ),
            // A cast that only restates text is the identity, and the format
            // underneath it is as known as a bare literal.
            (
                "SELECT STR_TO_DATE('2001-01-01', '%Y-%m-%d')",
                "SELECT STR_TO_DATE(CAST('2001-01-01' AS CHAR), CAST('%Y-%m-%d' AS CHAR))",
            ),
            (
                "SELECT STR_TO_DATE('2001-01-01', '%Y-%m-%d')",
                "SELECT STR_TO_DATE(_utf8'2001-01-01', CAST(_utf8'%Y-%m-%d' AS CHAR))",
            ),
            (
                "SELECT TIMEDIFF('2001-01-02 00:00:00.5', '2001-01-01 00:00:00')",
                "SELECT TIMEDIFF(CAST('2001-01-02 00:00:00.5' AS CHAR), '2001-01-01 00:00:00')",
            ),
            (
                "SELECT STR_TO_DATE('2001-01-01 01:02:03', '%Y-%m-%d %H:%i:%s')",
                "SELECT STR_TO_DATE(_binary'2001-01-01 01:02:03', _binary'%Y-%m-%d %H:%i:%s')",
            ),
            // The fraction a datetime's own text carries, not the six-digit
            // default that unknown text takes.
            (
                "SELECT UNIX_TIMESTAMP('2001-01-01 00:00:00')",
                "SELECT UNIX_TIMESTAMP(_binary'2001-01-01 00:00:00')",
            ),
            (
                "SELECT UNIX_TIMESTAMP('2001-01-01 00:00:00.25')",
                "SELECT UNIX_TIMESTAMP(_binary'2001-01-01 00:00:00.25')",
            ),
            (
                "SELECT TIMEDIFF('2001-01-02 00:00:00', '2001-01-01 00:00:00')",
                "SELECT TIMEDIFF(_binary'2001-01-02 00:00:00', _binary'2001-01-01 00:00:00')",
            ),
            (
                "SELECT TIMEDIFF('2001-01-02 00:00:00.5', '2001-01-01 00:00:00')",
                "SELECT TIMEDIFF(_binary'2001-01-02 00:00:00.5', _binary'2001-01-01 00:00:00')",
            ),
        ] {
            let expected = bind(text).expect(text).projection[0].expr.data_type;
            let actual = bind(binary).expect(binary).projection[0].expr.data_type;
            assert_eq!(actual, expected, "{binary} against {text}");
        }
    }

    /// The pairs above prove the two spellings agree; this pins what they
    /// agree ON, so a drift shared by both cannot pass unnoticed.
    #[test]
    fn a_constant_temporal_argument_declares_the_type_its_text_spells() {
        for (sql, expected) in [
            (
                "SELECT STR_TO_DATE(_binary'2001-01-01', _binary'%Y-%m-%d')",
                DataType::Date32,
            ),
            (
                "SELECT UNIX_TIMESTAMP(_binary'2001-01-01 00:00:00')",
                DataType::Int64,
            ),
            (
                "SELECT UNIX_TIMESTAMP(_binary'2001-01-01 00:00:00.25')",
                DataType::Decimal {
                    precision: 20,
                    scale: 2,
                },
            ),
            (
                "SELECT TIMEDIFF(_binary'2001-01-02 00:00:00', _binary'2001-01-01 00:00:00')",
                DataType::Time64 { fsp: 0 },
            ),
            (
                "SELECT TIMEDIFF(_binary'2001-01-02 00:00:00.5', _binary'2001-01-01 00:00:00')",
                DataType::Time64 { fsp: 1 },
            ),
        ] {
            assert_eq!(
                bind(sql).expect(sql).projection[0].expr.data_type,
                Some(expected),
                "{sql}"
            );
        }
        // A width is not the identity - `CAST(x AS CHAR(4))` truncates, so the
        // format it yields is not the one written, and reading through it would
        // declare a type the statement never asked for.
        assert_eq!(
            bind("SELECT STR_TO_DATE('2001-01-01', CAST('%Y-%m-%d' AS CHAR(4)))")
                .expect("truncating cast")
                .projection[0]
                .expr
                .data_type,
            Some(DataType::DateTime64 { fsp: 6 }),
        );
        // Bytes that spell nothing readable are genuinely unknown input and
        // still take the six-digit default - the fix reads a spelling, it
        // does not assume one. `X'FFFE'` is not valid UTF-8, so it spells no
        // datetime; text that is readable but is not a datetime lands in the
        // same place, which is the behaviour that was already correct.
        for sql in [
            "SELECT UNIX_TIMESTAMP(X'FFFE')",
            "SELECT UNIX_TIMESTAMP('not a datetime')",
            "SELECT UNIX_TIMESTAMP(_binary'not a datetime')",
        ] {
            assert_eq!(
                bind(sql).expect(sql).projection[0].expr.data_type,
                Some(DataType::Decimal {
                    precision: 20,
                    scale: 6
                }),
                "{sql}"
            );
        }
    }

    #[test]
    fn resolves_ordering_aliases_ordinals_and_mysql_null_defaults() {
        let query = bind("SELECT Name AS label, id FROM Events ORDER BY label DESC, 2 ASC")
            .expect("ordered query");
        assert_eq!(
            query.order_by,
            [
                crate::BoundOrderKey {
                    value_kind: crate::OrderValueKind::Ordinary,
                    index: 0,
                    ascending: false,
                    nulls_first: false,
                    // A text key now records the collation it orders under,
                    // so ORDER BY on two columns sorts each by its own.
                    collation: Some(crate::DEFAULT_TEXT_COLLATION),
                },
                crate::BoundOrderKey {
                    value_kind: crate::OrderValueKind::Ordinary,
                    index: 1,
                    ascending: true,
                    nulls_first: true,
                    collation: None,
                },
            ]
        );
        // MySQL lets ORDER BY reach unprojected source columns; the binder
        // appends a hidden trailing sort column trimmed after ordering.
        let hidden = bind("SELECT Name AS label FROM Events ORDER BY id").expect("hidden sort");
        assert_eq!(hidden.projection.len(), 2);
        assert_eq!(hidden.hidden_sort_columns, 1);
        assert_eq!(hidden.order_by[0].index, 1);
        let qualified = bind("SELECT e.Name AS label FROM Events e ORDER BY e.id DESC")
            .expect("qualified hidden sort");
        assert_eq!(qualified.hidden_sort_columns, 1);
        assert_eq!(qualified.order_by[0].index, 1);
        // A qualified ref to an already-projected column reuses its slot.
        let projected =
            bind("SELECT e.id AS key_id FROM Events e ORDER BY e.id").expect("projected ref");
        assert_eq!(projected.hidden_sort_columns, 0);
        assert_eq!(projected.order_by[0].index, 0);
        // A qualified ref to another table's column of the same name is
        // that column, not the output sharing its name: it sorts by a
        // hidden column rather than by the selected one.
        let other = bind("SELECT a.id FROM Events a CROSS JOIN Events b ORDER BY b.id DESC, a.id")
            .expect("other table's column");
        assert_eq!(other.hidden_sort_columns, 1);
        assert_eq!(other.order_by[0].index, 1);
        assert_eq!(other.order_by[1].index, 0);
        // A derived table exposes only the visible columns: the hidden sort
        // column is trimmed after ordering and never reaches the outer query.
        let derived = bind("SELECT d.label FROM (SELECT Name AS label FROM Events ORDER BY id) d")
            .expect("derived hidden sort");
        let table = derived
            .tables
            .iter()
            .find(|t| t.input.is_some())
            .expect("derived table");
        assert_eq!(table.columns.len(), 1);
        assert_eq!(table.columns[0].name, "label");
        assert!(matches!(
            bind("SELECT d.id FROM (SELECT Name AS label FROM Events ORDER BY id) d"),
            Err(BindError::UnknownColumn(_))
        ));
        // Aggregated queries keep the strict behavior: no hidden columns.
        assert!(matches!(
            bind("SELECT COUNT(*) AS n FROM Events GROUP BY Name ORDER BY id"),
            Err(BindError::InvalidOrderBy(_))
        ));
    }

    #[test]
    fn union_all_unifies_numeric_branch_types() {
        // Events.id and users.id share a type; widen one side via CAST-free
        // literals instead: UInt vs Int literals unify to Int64.
        let query = bind("SELECT 1 AS v UNION ALL SELECT -2 ORDER BY v").expect("unified union");
        assert_eq!(query.projection[0].expr.data_type, Some(DataType::Int64));
        let text = bind("SELECT Name AS v FROM Events UNION ALL SELECT id FROM users")
            .expect("text absorbs numeric branches");
        assert_eq!(text.projection[0].expr.data_type, Some(DataType::Utf8));
    }

    #[test]
    fn binds_type_compatible_union_all_with_outer_clauses() {
        let query = bind(
            "SELECT id AS item FROM Events \
             UNION ALL SELECT id FROM users ORDER BY item DESC LIMIT 2",
        )
        .expect("union all");
        assert_eq!(query.union_all.len(), 1);
        assert_eq!(query.union_all[0].projection[0].name, "id");
        assert_eq!(query.order_by[0].index, 0);
        assert_eq!(query.limit.expect("limit").count, 2);

        // Plain UNION deduplicates; the flag records it for the planner.
        let distinct = bind(
            "SELECT email FROM users UNION SELECT email FROM users \
             UNION DISTINCT SELECT email FROM users",
        )
        .expect("union distinct");
        assert!(distinct.union_distinct);
        assert_eq!(distinct.union_all.len(), 2);
        let mixed = bind(
            "SELECT email FROM users UNION SELECT email FROM users \
             UNION ALL SELECT email FROM users",
        )
        .expect("a distinct left branch remains scoped before UNION ALL");
        assert_eq!(mixed.union_all.len(), 1);
        assert!(mixed.from[0].base.input.is_some());
        bind(
            "(SELECT id FROM Events ORDER BY id DESC LIMIT 1) \
             UNION ALL SELECT id FROM Events",
        )
        .expect("branch-local order and limit remain scoped");
        bind("SELECT 1 AS n EXCEPT SELECT 1 UNION ALL SELECT 2")
            .expect("set precedence remains representable");
        let text = bind("SELECT id FROM Events UNION ALL SELECT email FROM users")
            .expect("numbers widen to text");
        assert_eq!(text.projection[0].expr.data_type, Some(DataType::Utf8));
        assert!(matches!(
            bind("SELECT id FROM Events UNION ALL SELECT id, email FROM users"),
            Err(BindError::IncompatibleSetOperation(_))
        ));
    }

    #[test]
    fn binds_string_condition_list_range_pattern_case_and_cast_expressions() {
        let query = bind(
            "SELECT CONCAT(LOWER(Name), UPPER('x')) AS text_value, \
             IF(active, id, 0) AS chosen, \
             CASE WHEN id BETWEEN 1 AND 3 THEN 'yes' ELSE 'no' END AS ranged, \
             Name LIKE 'a%' AS matched, id IN (1, 2, NULL) AS listed, \
             CAST(Name AS CHAR) AS cast_name, CONVERT(Name, CHAR) AS converted_name, \
             CONVERT(Name USING utf8mb4) AS transcoded_name FROM Events",
        )
        .expect("scalar functions");
        assert_eq!(query.projection.len(), 8);
        assert_eq!(query.projection[0].expr.data_type, Some(DataType::Utf8));
        // An unsigned id against a non-negative literal stays unsigned.
        assert_eq!(query.projection[1].expr.data_type, Some(DataType::UInt64));
        assert_eq!(query.projection[3].expr.data_type, Some(DataType::Boolean));
        assert_eq!(query.projection[5].expr.data_type, Some(DataType::Utf8));
        assert_eq!(query.projection[6].expr.data_type, Some(DataType::Utf8));
        assert_eq!(query.projection[7].expr.data_type, Some(DataType::Utf8));
    }

    #[test]
    fn lowers_uncorrelated_constant_scalar_and_in_subqueries() {
        let query = bind(
            "SELECT (SELECT 1 + 2) AS scalar_value, \
             id IN (SELECT 1 UNION ALL SELECT 2) AS included FROM Events",
        )
        .expect("constant subqueries");
        assert_eq!(query.projection[0].expr.data_type, Some(DataType::Int64));
        assert_eq!(query.projection[1].expr.data_type, Some(DataType::Boolean));
        assert_eq!(
            bind("SELECT (SELECT 1 UNION ALL SELECT 2)"),
            Err(BindError::InvalidScalarSubqueryRows(2))
        );
    }

    #[test]
    fn binds_table_reading_scalar_and_in_subqueries() {
        let query = bind(
            "SELECT (SELECT MAX(id) FROM users) AS largest_user, \
             id IN (SELECT id FROM users WHERE id >= 2) AS known \
             FROM Events",
        )
        .expect("relational subqueries");

        assert_eq!(query.projection[0].expr.data_type, Some(DataType::UInt64));
        assert_eq!(query.projection[1].expr.data_type, Some(DataType::Boolean));
    }

    #[test]
    fn binds_non_recursive_ctes_as_typed_relations() {
        let query = bind(
            "WITH recent AS (\
               SELECT id, Name AS label FROM Events WHERE id >= 10\
             ) \
             SELECT recent.id, recent.label FROM recent WHERE recent.id < 20",
        )
        .expect("plain CTE");

        assert_eq!(query.tables.len(), 1);
        assert_eq!(query.from[0].base.relation_name, "recent");
        assert_eq!(
            query
                .projection
                .iter()
                .map(|projection| projection.name.as_str())
                .collect::<Vec<_>>(),
            ["id", "label"]
        );
        // A non-recursive CTE under the RECURSIVE keyword binds normally.
        bind("WITH RECURSIVE numbers AS (SELECT 1) SELECT * FROM numbers")
            .expect("non-recursive CTE under RECURSIVE");
    }

    #[test]
    fn binds_recursive_ctes_as_fixpoints() {
        let query = bind(
            "WITH RECURSIVE seq (n) AS (\
               SELECT 1 UNION ALL SELECT n + 1 FROM seq WHERE n < 10\
             ) SELECT n FROM seq ORDER BY n",
        )
        .expect("recursive CTE");
        let input = query.tables[0].input.as_ref().expect("derived input");
        let recursive = input.recursive.as_ref().expect("recursive spec");
        assert!(!recursive.distinct);
        assert_eq!(recursive.member.projection.len(), 1);
        // Aggregates in the recursive member reject (surfaced as the
        // original bind error by the recursive fallback).
        assert!(
            bind(
                "WITH RECURSIVE bad (n) AS (\
                   SELECT 1 UNION ALL SELECT MAX(n) FROM bad\
                 ) SELECT n FROM bad"
            )
            .is_err()
        );
    }

    #[test]
    fn binds_grouping_aggregates_and_having_to_positional_slots() {
        let query = bind(
            "SELECT active, COUNT(*) AS rows, SUM(DISTINCT id) AS total \
             FROM Events GROUP BY active HAVING COUNT(*) > 1",
        )
        .expect("aggregate query");

        assert_eq!(query.group_by.len(), 1);
        assert_eq!(query.aggregates.len(), 2);
        assert_eq!(query.aggregates[0].function, AggregateFunction::Count);
        assert_eq!(query.aggregates[1].function, AggregateFunction::Sum);
        assert!(query.aggregates[1].distinct);
        assert!(matches!(
            query.projection[0].expr.kind,
            BoundExprKind::GroupKey(0)
        ));
        assert!(matches!(
            query.projection[1].expr.kind,
            BoundExprKind::Aggregate(1)
        ));
        assert!(query.having.is_some());
    }

    #[test]
    fn resolves_grouping_aliases_to_projection_expressions() {
        let query = bind(
            "SELECT active AS state, COUNT(*) AS rows \
             FROM Events GROUP BY state ORDER BY rows DESC",
        )
        .expect("grouping alias");

        assert_eq!(query.group_by.len(), 1);
        assert!(matches!(
            query.projection[0].expr.kind,
            BoundExprKind::GroupKey(0)
        ));
    }

    #[test]
    fn resolves_text_collation_through_query_layout_slots() {
        const SOURCE_COLLATION: &str = "fixture_source_ci";

        let mut grouped = bind("SELECT Name FROM Events GROUP BY Name").expect("group bind");
        let BoundExprKind::Column(column) = &mut grouped.group_by[0].kind else {
            panic!("grouping source column");
        };
        column.collation = Some(SOURCE_COLLATION.to_owned());
        assert_eq!(
            grouped.result_collation(&grouped.projection[0].expr),
            Some(SOURCE_COLLATION.to_owned())
        );

        let mut aggregate = bind("SELECT MIN(Name) FROM Events").expect("aggregate bind");
        let BoundExprKind::Column(column) = &mut aggregate.aggregates[0]
            .expr
            .as_mut()
            .expect("aggregate input")
            .kind
        else {
            panic!("aggregate source column");
        };
        column.collation = Some(SOURCE_COLLATION.to_owned());
        assert_eq!(
            aggregate.result_collation(&aggregate.projection[0].expr),
            Some(SOURCE_COLLATION.to_owned())
        );

        let mut window =
            bind("SELECT LAG(Name) OVER (ORDER BY id) FROM Events").expect("window bind");
        let crate::WindowFunction::Offset { expr, .. } = &mut window.windows[0].function else {
            panic!("offset window");
        };
        let BoundExprKind::Column(column) = &mut expr.kind else {
            panic!("window source column");
        };
        column.collation = Some(SOURCE_COLLATION.to_owned());
        assert_eq!(
            window.result_collation(&window.projection[0].expr),
            Some(SOURCE_COLLATION.to_owned())
        );
    }

    #[test]
    fn decimal_aggregates_use_the_numeric_executor_carrier() {
        let query = bind("SELECT SUM(amount), AVG(amount) FROM payments").expect("decimal bind");

        // SUM over DECIMAL stays DECIMAL at the input scale with widened
        // precision; AVG follows MySQL and widens the decimal by four
        // fraction digits (amount is DECIMAL(10,2)).
        assert_eq!(
            query.aggregates[0].data_type,
            Some(DataType::Decimal {
                precision: 22,
                scale: 2
            })
        );
        assert_eq!(
            query.aggregates[1].data_type,
            Some(DataType::Decimal {
                precision: 16,
                scale: 6
            })
        );
    }

    #[test]
    fn decimal_modulo_keeps_mysql_precision_and_scale() {
        let query = bind(
            "SELECT CAST(12.50 AS DECIMAL(4,2)) % CAST(0.70 AS DECIMAL(3,2)), \
             MOD(CAST(9007199254740993 AS DECIMAL(16,0)), 2)",
        )
        .expect("decimal modulo bind");

        assert_eq!(
            query.projection[0].expr.data_type,
            Some(DataType::Decimal {
                precision: 3,
                scale: 2,
            })
        );
        assert_eq!(
            query.projection[1].expr.data_type,
            Some(DataType::Decimal {
                precision: 16,
                scale: 0,
            })
        );
    }

    #[test]
    fn decimal_arithmetic_keeps_mysql_precision_and_scale() {
        let query = bind(
            "SELECT CAST(12.34 AS DECIMAL(5,2)) + CAST(1.234 AS DECIMAL(4,3)), \
             CAST(12.34 AS DECIMAL(5,2)) - CAST(1.234 AS DECIMAL(4,3)), \
             CAST(12.34 AS DECIMAL(5,2)) * CAST(1.234 AS DECIMAL(4,3)), \
             CAST(12.34 AS DECIMAL(5,2)) / CAST(1.234 AS DECIMAL(4,3)), \
             -CAST(12.34 AS DECIMAL(5,2))",
        )
        .expect("decimal arithmetic bind");

        let result_types = query
            .projection
            .iter()
            .map(|projection| projection.expr.data_type)
            .collect::<Vec<_>>();
        assert_eq!(
            result_types,
            vec![
                Some(DataType::Decimal {
                    precision: 7,
                    scale: 3,
                }),
                Some(DataType::Decimal {
                    precision: 7,
                    scale: 3,
                }),
                Some(DataType::Decimal {
                    precision: 9,
                    scale: 5,
                }),
                Some(DataType::Decimal {
                    precision: 12,
                    scale: 6,
                }),
                Some(DataType::Decimal {
                    precision: 5,
                    scale: 2,
                }),
            ]
        );
    }

    #[test]
    fn binary_declaration_width_survives_derived_layouts() {
        for sql in [
            "SELECT CAST(NULL AS BINARY(6)) AS b",
            "SELECT p.b FROM (SELECT CAST(NULL AS BINARY(6)) AS b) p",
            "WITH p AS (SELECT CAST(NULL AS BINARY(6)) AS b) SELECT b FROM p",
            "SELECT p.b FROM (SELECT CAST(NULL AS BINARY(6)) AS b GROUP BY b) p",
            "SELECT IF(id=1, CAST(NULL AS BINARY(6)), CAST(NULL AS BINARY(3))) FROM Events",
        ] {
            let query = bind(sql).expect("bind binary declaration");
            assert_eq!(
                query.result_binary_width(&query.projection[0].expr),
                Some(6),
                "{sql}"
            );
        }
    }

    #[test]
    fn deduplicates_aggregates_and_enforces_full_grouping() {
        let query =
            bind("SELECT COUNT(*) AS first, COUNT(*) + 1 AS second FROM Events").expect("bind");
        assert_eq!(query.aggregates.len(), 1);

        assert!(matches!(
            bind("SELECT Name, COUNT(*) FROM Events"),
            Err(BindError::UngroupedWithoutGroupBy(_))
        ));
        // With a GROUP BY the column is missing from the grouping instead.
        assert!(matches!(
            bind("SELECT Name, COUNT(*) FROM Events GROUP BY active"),
            Err(BindError::UngroupedColumn(_))
        ));
        assert!(matches!(
            bind("SELECT COUNT(DISTINCT *) FROM Events"),
            Err(BindError::UnsupportedAggregate(_))
        ));
    }
}

/// Picks the one collation a plan will compare with.
///
/// Absent any text, the default stands - it is never consulted, and giving it
/// a value keeps every downstream operator free of an Option it cannot act on.
/// The collation an operator falls back to when its own keys carry none - a
/// grouping over integers, say, whose plan still has to name something.
///
/// A query reading SEVERAL collations is fine and is not this function's
/// business. Each comparison resolves its own, and two comparisons in one
/// query have no obligation to agree: a join on `general_ci` columns beside a
/// grouping on `0900_ai_ci` ones asks two questions, each with one answer.
/// Only a single comparison spanning two collations is undecidable, and that
/// is refused where the comparison is bound, not here.
fn resolve_query_collation(collations: &[String]) -> Result<&'static str, BindError> {
    let mut unsupported = collations
        .iter()
        .filter(|collation| crate::bound::comparison_collation(collation).is_none());
    if let Some(collation) = unsupported.next() {
        return Err(BindError::UnsupportedExpression(format!(
            "text collation {collation} is unsupported; supported: {}",
            crate::bound::SUPPORTED_TEXT_COLLATIONS.join(", "),
        )));
    }
    Ok(collations
        .iter()
        .find_map(|collation| crate::bound::comparison_collation(collation))
        .unwrap_or_else(crate::bound::session_default_collation))
}

/// The operands of a left-associative `UNION` chain, in source order, and
/// the quantifier of each link.
fn flatten_union<'a>(
    expression: &'a SetExpr,
    operands: &mut Vec<&'a SetExpr>,
    quantifiers: &mut Vec<SetQuantifier>,
) {
    match expression {
        SetExpr::SetOperation {
            op: SetOperator::Union,
            set_quantifier,
            left,
            right,
        } => {
            flatten_union(left, operands, quantifiers);
            quantifiers.push(*set_quantifier);
            operands.push(right);
        }
        other => operands.push(other),
    }
}

/// Whether a `SELECT` names `relation` in its `FROM`, joins included - how a
/// recursive CTE's member is told from its anchor.
fn set_expr_reads_relation(expression: &SetExpr, relation: &str) -> bool {
    let names = |factor: &sqlparser::ast::TableFactor| {
        matches!(factor, sqlparser::ast::TableFactor::Table { name, .. }
            if name.0.len() == 1
                && name.0[0]
                    .as_ident()
                    .is_some_and(|ident| ident.value.eq_ignore_ascii_case(relation)))
    };
    match expression {
        SetExpr::Select(select) => select.from.iter().any(|source| {
            names(&source.relation) || source.joins.iter().any(|join| names(&join.relation))
        }),
        SetExpr::Query(query) => set_expr_reads_relation(&query.body, relation),
        SetExpr::SetOperation { left, right, .. } => {
            set_expr_reads_relation(left, relation) || set_expr_reads_relation(right, relation)
        }
        _ => false,
    }
}
