//! Row constructors in comparisons: `(a, b) = (1, 2)`, `ROW(a, b) < (x, y)`,
//! `(a, b) IN ((1, 2), (3, 4))`.
//!
//! A row comparison is a fixed combination of its columns' comparisons, so
//! it is rewritten into them before binding and every later stage sees
//! ordinary scalar predicates:
//!
//! - `=` is every pair equal, `<=>` every pair null-safe equal, and `<>` any
//!   pair different. Three-valued logic carries `MySQL`'s NULL answer through:
//!   `(1, NULL) = (1, 2)` is NULL, `(1, NULL) = (2, 2)` is false.
//! - `<`, `<=`, `>`, `>=` compare lexicographically: the first pair decides
//!   unless it is equal, in which case the rest of the row does.
//!   `(a1, a2) < (b1, b2)` is `a1 < b1 OR (a1 = b1 AND a2 < b2)`, which is
//!   NULL exactly where `MySQL` answers NULL - an undecided pair whose
//!   successors cannot settle the comparison.
//! - `IN` is equality with any listed row, and `NOT IN` its negation. Against
//!   a subquery, `IN` asks whether some member row equals, through EXISTS
//!   over a derived table of the subquery that names its columns.
//! - A row compared with a subquery (`(a, b) = (SELECT x, y ...)`) is
//!   compared with the subquery's one row: each of its columns is read as a
//!   scalar subquery, so no row is a row of NULLs and a second row is the
//!   scalar subquery's error, which is what `MySQL` answers for both.
//!
//! Rows nest: a column that is itself a row compares by the same rules when
//! the rewritten pair is bound.

use std::ops::ControlFlow;

use sqlparser::ast::{
    BinaryOperator, CaseWhen, Expr, Function, FunctionArg, FunctionArgExpr, FunctionArgumentList,
    FunctionArguments, Ident, ObjectName, Query, Select, SelectItem, SetExpr, TableAliasColumnDef,
    TableFactor, Visit, Visitor, helpers::attached_token::AttachedToken,
};

use super::BindError;

/// The columns of a row constructor, or `None` for any other expression.
pub(super) fn columns(expr: &Expr) -> Option<Vec<Expr>> {
    match expr {
        Expr::Tuple(items) => Some(items.clone()),
        Expr::Nested(inner) => columns(inner),
        // An element of a row compared as a whole may itself be a row.
        Expr::Named { expr, name } if name.value == super::ROW_MARK => columns(expr),
        Expr::Function(function)
            if function.over.is_none() && function.name.to_string().eq_ignore_ascii_case("ROW") =>
        {
            let FunctionArguments::List(list) = &function.args else {
                return None;
            };
            if list.args.len() < 2 {
                return None;
            }
            list.args
                .iter()
                .map(|argument| match argument {
                    FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)) => Some(expr.clone()),
                    _ => None,
                })
                .collect()
        }
        _ => None,
    }
}

fn arity_error(expected: usize) -> BindError {
    BindError::InvalidScalarFunction(format!("Operand should contain {expected} column(s)"))
}

fn binary(left: Expr, op: BinaryOperator, right: Expr) -> Expr {
    Expr::Nested(Box::new(Expr::BinaryOp {
        left: Box::new(left),
        op,
        right: Box::new(right),
    }))
}

/// `left op right` over two rows, rewritten into column comparisons; `None`
/// when either side is not a row constructor or `op` is not a comparison.
///
/// # Errors
///
/// A row compared with a row of another width, or with a scalar.
pub(super) fn comparison(
    left: &Expr,
    op: &BinaryOperator,
    right: &Expr,
) -> Result<Option<Expr>, BindError> {
    if !matches!(
        op,
        BinaryOperator::Eq
            | BinaryOperator::NotEq
            | BinaryOperator::Spaceship
            | BinaryOperator::Lt
            | BinaryOperator::LtEq
            | BinaryOperator::Gt
            | BinaryOperator::GtEq
    ) {
        return Ok(None);
    }
    let (left_columns, right_columns) = match (columns(left), columns(right)) {
        (Some(left), Some(right)) => (left, right),
        (None, None) => return Ok(None),
        (Some(row), None) => match subquery(right) {
            Some(query) => {
                let value = subquery_row(query, row.len())?;
                (row, value)
            }
            None => return Err(arity_error(row.len())),
        },
        (None, Some(row)) => match subquery(left) {
            Some(query) => (subquery_row(query, row.len())?, row),
            None => return Err(arity_error(row.len())),
        },
    };
    if left_columns.len() != right_columns.len() {
        return Err(arity_error(left_columns.len()));
    }
    // Measured against MySQL 8.4: a row `=` (or `<=>`) is its elements'
    // equalities, each storing a JSON constant into a column's type as a
    // plain `=` does; any other row comparison compares the rows as wholes,
    // and its elements are marked (see `ROW_MARK`) so none is stored - an
    // element row compared inside it (`((a, b), c) < ...`) included. Only a
    // row that holds a JSON constant is marked: any other binds exactly as
    // it did before the mark existed.
    let marked = super::row_pair(left) || super::row_pair(right);
    let compares_whole = !matches!(op, BinaryOperator::Eq | BinaryOperator::Spaceship);
    let whole = marked
        || (compares_whole
            && left_columns
                .iter()
                .chain(&right_columns)
                .any(holds_json_constant));
    let mark = |expr: Expr| {
        if whole {
            Expr::Named {
                expr: Box::new(expr),
                name: sqlparser::ast::Ident::new(super::ROW_MARK),
            }
        } else {
            expr
        }
    };
    let pairs = left_columns
        .into_iter()
        .zip(right_columns)
        .map(|(left, right)| (mark(left), mark(right)))
        .collect::<Vec<_>>();
    Ok(Some(match op {
        BinaryOperator::Eq | BinaryOperator::Spaceship => all(pairs, op),
        BinaryOperator::NotEq => crate::join_all(
            pairs
                .into_iter()
                .map(|(left, right)| binary(left, BinaryOperator::NotEq, right)),
            &|left, right| binary(left, BinaryOperator::Or, right),
        )
        .ok_or_else(|| arity_error(0))?,
        _ => lexicographic(pairs, op),
    }))
}

/// Whether a row element holds anything that makes a JSON value - a cast
/// or `CONVERT` to JSON, a `JSON_*` function, an arrow - at any depth
/// (inside `COALESCE`, `IF`, `CASE`, a subquery). Every JSON constant is
/// written with one of these, so a row without them has no JSON operand of
/// the kind the mark is for, and binds exactly as it did before the mark.
fn holds_json_constant(expr: &Expr) -> bool {
    struct Finder;
    impl Visitor for Finder {
        type Break = ();

        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<Self::Break> {
            let json = match expr {
                Expr::Cast { data_type, .. }
                | Expr::Convert {
                    data_type: Some(data_type),
                    ..
                } => data_type.to_string().eq_ignore_ascii_case("JSON"),
                Expr::Function(function) => function
                    .name
                    .to_string()
                    .to_ascii_uppercase()
                    .starts_with("JSON_"),
                Expr::BinaryOp { op, .. } => {
                    matches!(op, BinaryOperator::Arrow | BinaryOperator::LongArrow)
                }
                _ => false,
            };
            if json {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    expr.visit(&mut Finder).is_break()
}

fn subquery(expr: &Expr) -> Option<&Query> {
    match expr {
        Expr::Subquery(query) => Some(query),
        Expr::Nested(inner) => subquery(inner),
        Expr::Named { expr, name } if name.value == super::ROW_MARK => subquery(expr),
        _ => None,
    }
}

/// The one row `subquery` produces, as a scalar subquery per column.
///
/// A plain `SELECT ... FROM ... WHERE` is read once per column with only
/// that column selected, which keeps a reference to the outer row working.
/// Anything whose rows depend on the select list as a whole - DISTINCT,
/// grouping, a set operation - or that names its columns from elsewhere -
/// ORDER BY - is read through a derived table that names the columns
/// instead, which an uncorrelated subquery allows. An aggregate in the
/// select list makes the query one row whatever it reads; a column read on
/// its own keeps that with a HAVING that holds for every group, so
/// `(SELECT COUNT(*), 7 FROM t)` reads `7` from one row, not one per row.
fn subquery_row(subquery: &Query, width: usize) -> Result<Vec<Expr>, BindError> {
    let whole = members(subquery, width)?;
    let independent = subquery.order_by.is_none()
        && subquery.limit_clause.is_none()
        && matches!(subquery.body.as_ref(), SetExpr::Select(select)
            if select.distinct.is_none()
                && select.having.is_none()
                && select.named_window.is_empty()
                && matches!(&select.group_by,
                    sqlparser::ast::GroupByExpr::Expressions(keys, modifiers)
                        if keys.is_empty() && modifiers.is_empty()));
    // A select with no FROM is one row already, aggregate or not.
    let one_row = if independent
        && matches!(whole.body.as_ref(),
            SetExpr::Select(select) if !select.from.is_empty() && aggregates(select))
    {
        Some(
            crate::parse_expression("COUNT(*) IS NOT NULL")
                .map_err(|error| BindError::UnsupportedSubquery(error.to_string()))?,
        )
    } else {
        None
    };
    (0..width)
        .map(|index| {
            if independent {
                crate::planning::check();
                let mut column = whole.clone();
                let SetExpr::Select(select) = column.body.as_mut() else {
                    unreachable!("an independent subquery is a SELECT");
                };
                select.projection = vec![select.projection.swap_remove(index)];
                if one_row.is_some() {
                    select.having.clone_from(&one_row);
                }
                return Ok(Expr::Subquery(Box::new(column)));
            }
            let template =
                crate::parse_expression(&format!("(SELECT 1 FROM (SELECT 1) AS `{ROW_VALUE}`)"))
                    .map_err(|error| BindError::UnsupportedSubquery(error.to_string()))?;
            let Expr::Subquery(mut value) = template else {
                unreachable!("the template parses as a subquery");
            };
            let SetExpr::Select(select) = value.body.as_mut() else {
                unreachable!("the template's body is a SELECT");
            };
            select.projection = vec![SelectItem::UnnamedExpr(Expr::Identifier(member_column(
                index,
            )))];
            let TableFactor::Derived {
                subquery: from,
                alias: Some(alias),
                ..
            } = &mut select.from[0].relation
            else {
                unreachable!("the template reads a derived table under an alias");
            };
            crate::planning::check();
            **from = whole.clone();
            alias.columns = (0..width)
                .map(|index| TableAliasColumnDef {
                    name: member_column(index),
                    data_type: None,
                })
                .collect();
            Ok(Expr::Subquery(value))
        })
        .collect()
}

/// Whether `select`'s list calls an aggregate of its own rows: one inside a
/// nested subquery aggregates that subquery's rows instead.
fn aggregates(select: &Select) -> bool {
    struct Finder {
        depth: usize,
    }
    impl Visitor for Finder {
        type Break = ();

        fn pre_visit_query(&mut self, _query: &Query) -> ControlFlow<Self::Break> {
            self.depth += 1;
            ControlFlow::Continue(())
        }

        fn post_visit_query(&mut self, _query: &Query) -> ControlFlow<Self::Break> {
            self.depth -= 1;
            ControlFlow::Continue(())
        }

        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<Self::Break> {
            if self.depth == 0 && super::rollup::is_aggregate(expr) {
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        }
    }
    select
        .projection
        .iter()
        .any(|item| item.visit(&mut Finder { depth: 0 }).is_break())
}

/// The derived table a row-valued subquery is read through.
const ROW_VALUE: &str = "<row-value>";

/// `VALUES ROW(...), ROW(...)` as the queries it is: one `SELECT` of each
/// row's expressions, to be joined by `UNION ALL`, the columns named `column_0`,
/// `column_1` and so on as `MySQL` names them. The set operation gives the
/// rows their common column types.
///
/// # Errors
///
/// Rows of different widths, or no rows.
pub(super) fn values_rows(values: &sqlparser::ast::Values) -> Result<Vec<SetExpr>, BindError> {
    let unsupported = || BindError::UnsupportedQueryBody(values.to_string());
    let Ok(sqlparser::ast::Statement::Query(template)) = crate::parse_statement("SELECT 1") else {
        unreachable!("the template parses as a query");
    };
    let SetExpr::Select(template) = *template.body else {
        unreachable!("the template's body is a SELECT");
    };
    let width = values.rows.first().map_or(0, |row| row.content.len());
    let mut rows = Vec::with_capacity(values.rows.len());
    for row in &values.rows {
        if row.content.is_empty() || row.content.len() != width {
            return Err(unsupported());
        }
        let mut select = template.clone();
        select.projection = row
            .content
            .iter()
            .enumerate()
            .map(|(index, expr)| SelectItem::ExprWithAlias {
                expr: expr.clone(),
                alias: Ident::new(format!("column_{index}")),
            })
            .collect();
        rows.push(SetExpr::Select(select));
    }
    if rows.is_empty() {
        return Err(unsupported());
    }
    Ok(rows)
}

fn all(pairs: Vec<(Expr, Expr)>, op: &BinaryOperator) -> Expr {
    let equal = pairs
        .into_iter()
        .map(|(left, right)| binary(left, op.clone(), right));
    crate::join_all(equal, &|left, right| {
        binary(left, BinaryOperator::And, right)
    })
    .unwrap_or_else(|| Expr::value(sqlparser::ast::Value::Boolean(true)))
}

/// `(a1, ..., an) op (b1, ..., bn)` for an ordering `op`.
fn lexicographic(mut pairs: Vec<(Expr, Expr)>, op: &BinaryOperator) -> Expr {
    let strict = match op {
        BinaryOperator::LtEq => BinaryOperator::Lt,
        BinaryOperator::GtEq => BinaryOperator::Gt,
        other => other.clone(),
    };
    // The last pair uses `op` itself, so `<=` admits equal rows; every
    // earlier pair either decides strictly or is equal and defers.
    let Some((left, right)) = pairs.pop() else {
        return Expr::value(sqlparser::ast::Value::Boolean(false));
    };
    let last = binary(left, op.clone(), right);
    let columns = pairs
        .into_iter()
        .map(|(left, right)| {
            (
                binary(left.clone(), strict.clone(), right.clone()),
                binary(left, BinaryOperator::Eq, right),
            )
        })
        .collect();
    decided_in_order(columns, last)
}

/// The order of two rows, decided by their first columns that differ: each
/// of `columns` says whether it decides and whether it is equal, and `last`
/// is what holds where all of them are equal.
///
/// Few columns are each inside the one before. Many would be as deep as the
/// row is long, so they stand beside each other: `COALESCE` takes the first
/// answer there is, 0 or 1, or 2 for NULL. A column that decides answers 1,
/// one whose order is unknown NULL, though a row inside it may be known to
/// differ, one that is not equal 0, and one that is equal leaves the answer
/// to the next. No comparison is written
/// more than once, as it may warn, assign to a variable or read a subquery,
/// and a column that decides is not compared for equality, as in the form
/// for few.
pub(super) fn decided_in_order(columns: Vec<(Expr, Expr)>, last: Expr) -> Expr {
    if columns.len() <= crate::depth::LONG_CHAIN {
        return columns.into_iter().rfold(last, |rest, (decides, equal)| {
            binary(
                decides,
                BinaryOperator::Or,
                binary(equal, BinaryOperator::And, rest),
            )
        });
    }
    let number = |digit: &str| Expr::value(sqlparser::ast::Value::Number(digit.to_owned(), false));
    let answered = |answer: Expr| call("IFNULL", vec![answer, number("2")]);
    let mut first = columns
        .into_iter()
        .flat_map(|(decides, equal)| {
            [
                call("NULLIF", vec![answered(decides), number("0")]),
                call("NULLIF", vec![answered(equal), number("1")]),
            ]
        })
        .collect::<Vec<_>>();
    first.push(answered(last));
    binary(
        call("NULLIF", vec![call("COALESCE", first), number("2")]),
        BinaryOperator::Eq,
        number("1"),
    )
}

fn call(name: &str, arguments: Vec<Expr>) -> Expr {
    crate::planning::check();
    Expr::Function(Function {
        name: ObjectName::from(vec![Ident::new(name)]),
        uses_odbc_syntax: false,
        parameters: FunctionArguments::None,
        args: FunctionArguments::List(FunctionArgumentList {
            duplicate_treatment: None,
            args: arguments
                .into_iter()
                .map(|argument| FunctionArg::Unnamed(FunctionArgExpr::Expr(argument)))
                .collect(),
            clauses: Vec::new(),
        }),
        filter: None,
        null_treatment: None,
        over: None,
        within_group: Vec::new(),
    })
}

/// `row [NOT] IN (row, ...)`, rewritten into row equalities; `None` when
/// `expr` is not a row constructor.
///
/// # Errors
///
/// A listed item that is not a row of the same width.
pub(super) fn in_list(
    expr: &Expr,
    list: &[Expr],
    negated: bool,
) -> Result<Option<Expr>, BindError> {
    let Some(width) = columns(expr).map(|columns| columns.len()) else {
        return Ok(None);
    };
    let mut any = Vec::with_capacity(list.len());
    for item in list {
        crate::planning::check();
        if columns(item).is_none_or(|columns| columns.len() != width) {
            return Err(arity_error(width));
        }
        any.push(binary(expr.clone(), BinaryOperator::Eq, item.clone()));
    }
    let either = |left, right| binary(left, BinaryOperator::Or, right);
    let Some(any) = crate::join_all(any, &either) else {
        return Err(arity_error(width));
    };
    Ok(Some(if negated {
        Expr::UnaryOp {
            op: sqlparser::ast::UnaryOperator::Not,
            expr: Box::new(Expr::Nested(Box::new(any))),
        }
    } else {
        any
    }))
}

/// The name the rewrite gives a subquery's `index`th column.
fn member_column(index: usize) -> Ident {
    Ident::with_quote('`', format!("<row-member-{index}>"))
}

const MEMBERS: &str = crate::bound::ROW_MEMBERS_RELATION;

/// `EXISTS (SELECT 1 FROM (members) AS <row-members> (columns) WHERE
/// condition)`, the derived table naming the subquery's `width` columns for
/// the rewrite.
fn exists_member(members: &Query, width: usize, condition: Expr) -> Result<Expr, BindError> {
    let template = crate::parse_expression(&format!(
        "EXISTS (SELECT 1 FROM (SELECT 1) AS `{MEMBERS}` WHERE TRUE)"
    ))
    .map_err(|error| BindError::UnsupportedSubquery(error.to_string()))?;
    let Expr::Exists {
        mut subquery,
        negated,
    } = template
    else {
        unreachable!("the template parses as EXISTS");
    };
    let SetExpr::Select(select) = subquery.body.as_mut() else {
        unreachable!("the template's body is a SELECT");
    };
    select.selection = Some(condition);
    let TableFactor::Derived {
        subquery: from,
        alias: Some(alias),
        ..
    } = &mut select.from[0].relation
    else {
        unreachable!("the template reads a derived table under an alias");
    };
    **from = members.clone();
    alias.columns = (0..width)
        .map(|index| TableAliasColumnDef {
            name: member_column(index),
            data_type: None,
        })
        .collect();
    Ok(Expr::Exists { subquery, negated })
}

/// The leftmost SELECT of a query body: the one that names a set
/// operation's columns.
fn naming_select(body: &mut SetExpr) -> Option<&mut Select> {
    match body {
        SetExpr::Select(select) => Some(select),
        SetExpr::Query(query) => naming_select(query.body.as_mut()),
        SetExpr::SetOperation { left, .. } => naming_select(left),
        _ => None,
    }
}

/// `subquery` as the rewrite reads it, checked against the row's width.
///
/// The subquery is left as written and the derived table over it names its
/// columns. Renaming its select list instead took away the aliases its own
/// GROUP BY, HAVING and ORDER BY name: `(a, b) IN (SELECT x AS a, y AS b
/// FROM t GROUP BY a, b)` then grouped by the outer row's `a` and `b`, one
/// group for the whole subquery, and under any other alias it did not bind.
fn members(subquery: &Query, width: usize) -> Result<Query, BindError> {
    // A table value constructor is its rows: nothing in it needs a name.
    if let SetExpr::Values(values) = subquery.body.as_ref() {
        if !values.explicit_row {
            return Err(BindError::UnsupportedSubquery(subquery.to_string()));
        }
        if values.rows.iter().any(|row| row.content.len() != width) {
            return Err(arity_error(width));
        }
        return Ok(subquery.clone());
    }
    let mut members = subquery.clone();
    let select = naming_select(members.body.as_mut())
        .ok_or_else(|| BindError::UnsupportedSubquery(subquery.to_string()))?;
    // A star's width is the table's, which is not known here.
    if !select.projection.iter().all(|item| {
        matches!(
            item,
            SelectItem::UnnamedExpr(_) | SelectItem::ExprWithAlias { .. }
        )
    }) {
        return Err(BindError::UnsupportedSubquery(subquery.to_string()));
    }
    if select.projection.len() != width {
        return Err(arity_error(width));
    }
    Ok(members)
}

/// Every column of `row` equal to the member's column in its place.
fn equal_to_member(row: &[Expr]) -> Expr {
    let pairs = row
        .iter()
        .enumerate()
        .map(|(index, column)| {
            (
                column.clone(),
                Expr::CompoundIdentifier(vec![
                    Ident::with_quote('`', MEMBERS),
                    member_column(index),
                ]),
            )
        })
        .collect();
    all(pairs, &BinaryOperator::Eq)
}

/// `row [NOT] IN (subquery)`, rewritten into membership tests over the
/// subquery's rows; `None` when `expr` is not a row constructor.
///
/// Membership is three-valued, as for a single column: true when some row
/// equals, else NULL when some row's equality is undecided, else false.
/// `filter` is set where the test is a WHERE conjunct as written - there a
/// NULL answer rejects the row just as false does, so the undecided case
/// needs no test of its own and the whole membership is one EXISTS.
///
/// # Errors
///
/// A subquery of another width than the row.
pub(super) fn in_subquery(
    expr: &Expr,
    subquery: &Query,
    negated: bool,
    filter: bool,
) -> Result<Option<Expr>, BindError> {
    let Some(row) = columns(expr) else {
        return Ok(None);
    };
    let members = members(subquery, row.len())?;
    let equal = equal_to_member(&row);
    let found = exists_member(&members, row.len(), equal.clone())?;
    if filter && !negated {
        return Ok(Some(found));
    }
    let undecided = exists_member(
        &members,
        row.len(),
        Expr::IsNull(Box::new(Expr::Nested(Box::new(equal)))),
    )?;
    let boolean = |value| Expr::value(sqlparser::ast::Value::Boolean(value));
    let membership = Expr::Case {
        case_token: AttachedToken::empty(),
        end_token: AttachedToken::empty(),
        operand: None,
        conditions: vec![
            CaseWhen {
                condition: found,
                result: boolean(true),
            },
            CaseWhen {
                condition: undecided,
                result: Expr::value(sqlparser::ast::Value::Null),
            },
        ],
        else_result: Some(Box::new(boolean(false))),
    };
    Ok(Some(if negated {
        Expr::UnaryOp {
            op: sqlparser::ast::UnaryOperator::Not,
            expr: Box::new(Expr::Nested(Box::new(membership))),
        }
    } else {
        membership
    }))
}

/// A conjunction of equalities between non-NULL plain integer or text
/// values cannot be undecided. In particular the second EXISTS of row IN
/// need not search for an unknown equality when neither row has NULLs.
/// Keep conversions and computed expressions: their declared nullability
/// alone does not prove that evaluating them cannot fail or yield NULL.
pub(super) fn non_null_equality(expr: &crate::BoundExpr) -> bool {
    use crate::{BinaryOp, BoundExprKind};
    use pintail_types::DataType;
    let BoundExprKind::Binary { op, left, right } = &expr.kind else {
        return false;
    };
    if *op == BinaryOp::And {
        return non_null_equality(left) && non_null_equality(right);
    }
    let plain = |side: &crate::BoundExpr| {
        !side.nullable
            && matches!(
                side.kind,
                BoundExprKind::Column(_) | BoundExprKind::Literal(_)
            )
    };
    let integer = |kind: Option<DataType>| {
        matches!(
            kind,
            Some(
                DataType::Int8
                    | DataType::Int16
                    | DataType::Int32
                    | DataType::Int64
                    | DataType::UInt8
                    | DataType::UInt16
                    | DataType::UInt32
                    | DataType::UInt64
            )
        )
    };
    *op == BinaryOp::Equal
        && plain(left)
        && plain(right)
        && ((integer(left.data_type) && integer(right.data_type))
            || (left.data_type == Some(DataType::Utf8) && right.data_type == Some(DataType::Utf8)))
}
