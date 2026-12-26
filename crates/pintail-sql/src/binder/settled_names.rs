//! Bare names written with the table they are of, so that they keep their
//! meaning when a subquery is rewritten.
//!
//! The set-at-a-time form puts the outer rows into the FROM clause beside
//! the subquery's tables and moves conditions between them. A bare name
//! means what is nearest to where it stands: a column of the subquery's own
//! tables before one of the outer row, in an ON clause only of the tables up
//! to there, and in ORDER BY the select item called so before either. Moved
//! to a join its table is not part of yet, it would come to mean the outer
//! row's column, and still bind. So each is written with its table before
//! anything is moved.

use std::ops::{ControlFlow, Range};

use sqlparser::ast::{
    Expr, FunctionArg, FunctionArgExpr, FunctionArguments, Ident, JoinConstraint, JoinOperator,
    OrderByExpr, Query, Select, SelectItem, TableFactor, TableWithJoins, Visit, VisitMut, Visitor,
    VisitorMut,
};

use super::{Binder, BoundCte};
use crate::bound::BoundColumn;

const UNCERTAIN: &str = "one of its bare names could mean something else in its form";

/// A table by the name it goes by. One that does not bind alone has no
/// columns here.
#[derive(Default)]
struct Table {
    relation: String,
    columns: Vec<BoundColumn>,
}

/// The tables a FROM item reads, in the order they are written.
#[derive(Default)]
struct Tables {
    all: Vec<Table>,
    /// Whether the columns of one are not known here.
    unknown: bool,
    /// The outer rows, with the columns the form carries.
    outer: Vec<Table>,
}

fn holds(table: &Table, name: &Ident) -> bool {
    table
        .columns
        .iter()
        .any(|column| column.name.eq_ignore_ascii_case(&name.value))
}

impl Tables {
    /// Whether a table that is not `seen` has a column of that name.
    fn elsewhere(&self, name: &Ident, seen: &Range<usize>) -> bool {
        self.all
            .iter()
            .enumerate()
            .any(|(at, table)| !seen.contains(&at) && holds(table, name))
    }

    /// `name` as a column of the tables `seen`; `None` leaves it as it is,
    /// since none of them has it, or two do and a join merges it. The merged
    /// column has no table to be written with, so where the outer row has a
    /// column of that name as well there is no form.
    fn column(&self, name: &Ident, seen: &Range<usize>) -> Result<Option<Expr>, &'static str> {
        let mut having = self.all[seen.clone()]
            .iter()
            .filter(|table| holds(table, name));
        let Some(table) = having.next() else {
            // The outer row's, which another of the tables would take for its
            // own once they all stand beside each other.
            return if self.elsewhere(name, seen) {
                Err(UNCERTAIN)
            } else {
                Ok(None)
            };
        };
        if having.next().is_some() {
            return if self.outer.iter().any(|outer| holds(outer, name)) {
                Err(UNCERTAIN)
            } else {
                Ok(None)
            };
        }
        let called = |other: &&Table| other.relation.eq_ignore_ascii_case(&table.relation);
        if self.all.iter().filter(called).count() > 1 {
            return Err(UNCERTAIN);
        }
        Ok(Some(Expr::CompoundIdentifier(vec![
            Ident::with_quote('`', table.relation.clone()),
            Ident::with_quote('`', name.value.clone()),
        ])))
    }

    /// Writes the bare names of `node`, which sees the tables `seen`. A
    /// subquery inside has tables of its own and is not taken apart, so its
    /// names stay; none may be a column of a table `node` does not see.
    fn settle<T: VisitMut>(&self, node: &mut T, seen: Range<usize>) -> Result<(), &'static str> {
        struct Names<'a> {
            tables: &'a Tables,
            seen: Range<usize>,
            subqueries: usize,
            /// The arguments that are keywords, of the calls being visited.
            keywords: Vec<Expr>,
        }
        impl VisitorMut for Names<'_> {
            type Break = &'static str;
            fn pre_visit_query(&mut self, _: &mut Query) -> ControlFlow<Self::Break> {
                self.subqueries += 1;
                ControlFlow::Continue(())
            }
            fn post_visit_query(&mut self, _: &mut Query) -> ControlFlow<Self::Break> {
                self.subqueries -= 1;
                ControlFlow::Continue(())
            }
            fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<Self::Break> {
                if let Some(keyword) = keyword(expr) {
                    let none = Expr::value(sqlparser::ast::Value::Null);
                    self.keywords.push(std::mem::replace(keyword, none));
                }
                ControlFlow::Continue(())
            }
            // After the children: what a name is replaced by is not visited.
            fn post_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<Self::Break> {
                crate::planning::check();
                if let Some(place) = keyword(expr)
                    && let Some(keyword) = self.keywords.pop()
                {
                    *place = keyword;
                }
                let Expr::Identifier(name) = expr else {
                    return ControlFlow::Continue(());
                };
                if self.subqueries > 0 {
                    let near = &self.tables.all[self.seen.clone()];
                    if self.tables.elsewhere(name, &self.seen)
                        && !near.iter().any(|table| holds(table, name))
                    {
                        return ControlFlow::Break(UNCERTAIN);
                    }
                    return ControlFlow::Continue(());
                }
                match self.tables.column(name, &self.seen) {
                    Ok(Some(written)) => *expr = written,
                    Ok(None) => {}
                    Err(reason) => return ControlFlow::Break(reason),
                }
                ControlFlow::Continue(())
            }
        }
        let mut names = Names {
            tables: self,
            seen,
            subqueries: 0,
            keywords: Vec::new(),
        };
        match node.visit(&mut names) {
            ControlFlow::Continue(()) => Ok(()),
            ControlFlow::Break(reason) => Err(reason),
        }
    }

    /// Writes the bare names in the ON clauses of `source`, whose tables
    /// begin at `start`: the position after its last.
    fn settle_joins(
        &self,
        source: &mut TableWithJoins,
        start: usize,
    ) -> Result<usize, &'static str> {
        let mut end = self.settle_factor(&mut source.relation, start)?;
        for join in &mut source.joins {
            end = self.settle_factor(&mut join.relation, end)?;
            if let JoinOperator::Join(JoinConstraint::On(condition))
            | JoinOperator::Inner(JoinConstraint::On(condition))
            | JoinOperator::Left(JoinConstraint::On(condition))
            | JoinOperator::LeftOuter(JoinConstraint::On(condition)) = &mut join.join_operator
            {
                self.settle(condition, start..end)?;
            }
        }
        Ok(end)
    }

    fn settle_factor(&self, factor: &mut TableFactor, start: usize) -> Result<usize, &'static str> {
        match factor {
            // Its joins see its own tables alone.
            TableFactor::NestedJoin {
                table_with_joins, ..
            } => self.settle_joins(table_with_joins, start),
            _ => Ok(start + 1),
        }
    }
}

/// Whether a column is written without its table anywhere in `node`.
fn has_bare_names<T: Visit>(node: &T) -> bool {
    struct Bare;
    impl Visitor for Bare {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if matches!(expr, Expr::Identifier(_)) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    node.visit(&mut Bare).is_break()
}

/// The argument of a call that is a keyword, though it is read as a name:
/// the unit of `TIMESTAMPDIFF` and `TIMESTAMPADD` and the type of
/// `GET_FORMAT`.
pub(super) fn keyword(expr: &mut Expr) -> Option<&mut Expr> {
    let Expr::Function(function) = expr else {
        return None;
    };
    let [name] = function.name.0.as_slice() else {
        return None;
    };
    let name = &name.as_ident()?.value;
    if !["TIMESTAMPDIFF", "TIMESTAMPADD", "GET_FORMAT"]
        .iter()
        .any(|known| name.eq_ignore_ascii_case(known))
    {
        return None;
    }
    let FunctionArguments::List(list) = &mut function.args else {
        return None;
    };
    match list.args.first_mut() {
        Some(FunctionArg::Unnamed(FunctionArgExpr::Expr(first))) => Some(first),
        _ => None,
    }
}

/// What a select item is called, and what it stands for.
fn called(item: &SelectItem) -> Option<(&Ident, &Expr)> {
    match item {
        SelectItem::ExprWithAlias { expr, alias } => Some((alias, expr)),
        SelectItem::UnnamedExpr(expr) => match expr {
            Expr::Identifier(name) => Some((name, expr)),
            Expr::CompoundIdentifier(parts) => parts.last().map(|name| (name, expr)),
            _ => None,
        },
        _ => None,
    }
}

impl Binder<'_> {
    /// Writes the bare names of `query`, one SELECT without GROUP BY or
    /// HAVING, with the tables they are of. Its form carries the columns
    /// `outer` of the outer rows.
    pub(super) fn settle_names(
        &self,
        select: &mut Select,
        keys: &mut [OrderByExpr],
        ctes: &[BoundCte],
        outer: &[(String, Vec<BoundColumn>)],
    ) -> Result<(), &'static str> {
        if !has_bare_names(select) && !keys.iter().any(has_bare_names) {
            return Ok(());
        }
        let mut tables = Tables {
            outer: outer
                .iter()
                .map(|(relation, columns)| Table {
                    relation: relation.clone(),
                    columns: columns.clone(),
                })
                .collect(),
            ..Tables::default()
        };
        for source in &select.from {
            self.bind_leaves(source, ctes, &mut tables);
        }
        // Any name could be a column of a table whose columns are not known,
        // alone or merged by a join.
        if tables.unknown {
            return Err(UNCERTAIN);
        }
        let mut end = 0;
        for source in &mut select.from {
            end = tables.settle_joins(source, end)?;
        }
        for item in &mut select.projection {
            if let SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } = item {
                tables.settle(expr, 0..end)?;
            }
        }
        if let Some(selection) = &mut select.selection {
            tables.settle(selection, 0..end)?;
        }
        for key in keys {
            let mut alone = &key.expr;
            while let Expr::Nested(inner) = alone {
                alone = inner;
            }
            // A key that is a name alone is the select item called so.
            let item = match alone {
                Expr::Identifier(name) => select
                    .projection
                    .iter()
                    .filter_map(called)
                    .find(|(called, _)| called.value.eq_ignore_ascii_case(&name.value)),
                _ => None,
            };
            if let Some((_, expr)) = item {
                key.expr = Expr::Nested(Box::new(crate::planning::copy(expr)));
            } else {
                tables.settle(&mut key.expr, 0..end)?;
            }
        }
        Ok(())
    }

    fn bind_leaves(&self, source: &TableWithJoins, ctes: &[BoundCte], tables: &mut Tables) {
        for factor in
            std::iter::once(&source.relation).chain(source.joins.iter().map(|join| &join.relation))
        {
            if let TableFactor::NestedJoin {
                table_with_joins, ..
            } = factor
            {
                self.bind_leaves(table_with_joins, ctes, tables);
                continue;
            }
            // Its place is kept where it does not bind, so that positions
            // stay those of the tables as written.
            let table = self.bind_table(factor, ctes, None).ok();
            tables.unknown |= table.is_none();
            tables
                .all
                .push(table.map_or_else(Table::default, |table| Table {
                    relation: table.relation_name,
                    columns: table.columns,
                }));
        }
    }
}
