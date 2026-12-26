//! Bounds on how deep a statement's syntax tree gets.
//!
//! A tree is walked, copied, compared and dropped by functions that call
//! themselves, so its depth is stack. The grammar bounds what nests in the
//! text. A chain of operators does not nest there, `a + b + c + ..` being
//! read in a loop, and still makes a tree as deep as the chain is long.
//!
//! What is bounded is what was built, whatever the text looked like. The
//! tokens only say how much stack reading a statement can take
//! ([`levels`]). [`balance`] turns the long chains of AND and OR, which
//! applications generate from lists and which have no depth of their own,
//! into trees as deep as the logarithm of their length, and [`measure`]
//! refuses what is still too deep. Binding rewrites the tree, so it counts
//! its own levels ([`Descent`]).

use std::cell::Cell;
use std::ops::ControlFlow;

use sqlparser::ast::{BinaryOperator, Expr, Query, SetExpr, Statement, Value};
use sqlparser::parser::ParserError;
use sqlparser::tokenizer::{Token, TokenWithSpan};

/// The most tokens of one statement that can each be a level of its tree:
/// all but literals, commas and parentheses. The stack to read it on is made
/// for them.
const MAX_LEVELS: usize = 1_000_000;

/// The most set operations in one chain. Each is a level of the syntax tree;
/// a chain of UNIONs is bound in a loop.
const MAX_SET_OPERATIONS: usize = 20_000;

/// The most branches of one CASE and those it is nested in. A CASE is
/// evaluated as an IF in the ELSE of the one before it.
pub(crate) const MAX_BRANCHES: usize = 20_000;

/// The most queries and joins inside each other, tables read through a name
/// included.
pub(crate) const MAX_PLAN_DEPTH: usize = 1_024;

/// How many EXCEPT and INTERSECT of one chain take as much stack as a query
/// inside another. Each is a level of the plan and does little on it.
pub(crate) const OPERATIONS_IN_A_LEVEL: usize = 4;

/// Chains of AND or OR up to this long stay as written.
const LONG_CHAIN: usize = 64;

/// How deep the tree of `tokens` can be, or the error where that is more
/// than a stack is made for.
pub(crate) fn levels(tokens: &[TokenWithSpan]) -> Result<usize, ParserError> {
    let levels = tokens
        .iter()
        .filter(|token| {
            !matches!(
                token.token,
                Token::Whitespace(_)
                    | Token::Comma
                    | Token::LParen
                    | Token::RParen
                    | Token::Number(..)
                    | Token::SingleQuotedString(_)
                    | Token::DoubleQuotedString(_)
            )
        })
        .count();
    if levels > MAX_LEVELS {
        return Err(ParserError::ParserError(format!(
            "the statement has {levels} names and operators; the most is {MAX_LEVELS}"
        )));
    }
    Ok(levels)
}

/// The error for a tree deeper than `limit` levels.
fn too_deep(limit: usize) -> ParserError {
    ParserError::ParserError(format!(
        "the statement is nested too deeply; the most is {limit} levels"
    ))
}

/// The deepest syntax tree that is bound.
pub(crate) const MAX_TREE_DEPTH: usize = 4_000;

/// Refuses `statements` where an expression in one is deeper than
/// [`MAX_TREE_DEPTH`], whatever it is made of, or a chain of set operations
/// longer than [`MAX_SET_OPERATIONS`]. A tree that is refused is dropped on
/// a stack made for its depth.
pub(crate) fn measure(statements: Vec<Statement>) -> Result<Vec<Statement>, ParserError> {
    #[derive(Default)]
    struct Measure {
        depth: usize,
        deepest: usize,
        operations: usize,
    }
    impl sqlparser::ast::Visitor for Measure {
        type Break = ();
        fn pre_visit_expr(&mut self, _: &Expr) -> ControlFlow<()> {
            self.depth += 1;
            self.deepest = self.deepest.max(self.depth);
            ControlFlow::Continue(())
        }
        fn post_visit_expr(&mut self, _: &Expr) -> ControlFlow<()> {
            self.depth -= 1;
            ControlFlow::Continue(())
        }
        fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
            let mut operations = 0;
            let mut rest = vec![query.body.as_ref()];
            while let Some(body) = rest.pop() {
                if let SetExpr::SetOperation { left, right, .. } = body {
                    operations += 1;
                    rest.extend([left.as_ref(), right.as_ref()]);
                }
            }
            self.operations = self.operations.max(operations);
            ControlFlow::Continue(())
        }
    }
    let mut measured = Measure::default();
    for statement in &statements {
        // The visitor grows its stack on the heap.
        let _ = sqlparser::ast::Visit::visit(statement, &mut measured);
    }
    let error = if measured.deepest > MAX_TREE_DEPTH {
        too_deep(MAX_TREE_DEPTH)
    } else if measured.operations > MAX_SET_OPERATIONS {
        ParserError::ParserError(format!(
            "the statement has {} set operations (UNION, EXCEPT, INTERSECT) in one chain; the \
             most is {MAX_SET_OPERATIONS}",
            measured.operations
        ))
    } else {
        return Ok(statements);
    };
    with_stack_for(measured.deepest + measured.operations, || drop(statements));
    Err(error)
}

/// Runs `work` with stack for dropping a syntax tree of `levels` levels.
pub(crate) fn with_stack_for<T>(levels: usize, work: impl FnOnce() -> T) -> T {
    /// What dropping one level takes at the most, with room to spare.
    const LEVEL: usize = 1024;
    const ORDINARY: usize = 1024;
    if levels <= ORDINARY {
        return work();
    }
    stacker::grow(levels.saturating_mul(LEVEL).max(1 << 20), work)
}

/// Runs `work`, which calls itself, with more stack when little is left.
pub(crate) fn with_more_stack<T>(work: impl FnOnce() -> T) -> T {
    stacker::maybe_grow(64 << 10, 1 << 20, work)
}

thread_local! {
    static DESCENT: Cell<usize> = const { Cell::new(0) };
    static BRANCHES: Cell<usize> = const { Cell::new(0) };
}

/// Levels of binding, which goes down a tree that it also rewrites.
pub(crate) struct Descent {
    counter: &'static std::thread::LocalKey<Cell<usize>>,
    outer: usize,
}

impl Descent {
    /// `None` below [`MAX_TREE_DEPTH`] levels.
    pub(crate) fn enter(levels: usize) -> Option<Self> {
        Self::count(&DESCENT, levels, MAX_TREE_DEPTH)
    }

    /// Enters a CASE of `branches`, `None` where they are too many.
    pub(crate) fn enter_case(branches: usize) -> Option<Self> {
        Self::count(&BRANCHES, branches, MAX_BRANCHES)
    }

    fn count(
        counter: &'static std::thread::LocalKey<Cell<usize>>,
        levels: usize,
        most: usize,
    ) -> Option<Self> {
        let outer = counter.get();
        (outer + levels <= most).then(|| {
            counter.set(outer + levels);
            Self { counter, outer }
        })
    }
}

impl Drop for Descent {
    fn drop(&mut self) {
        self.counter.set(self.outer);
    }
}

/// Balances the long chains of AND and of OR in `statement`.
///
/// The operands keep their order, so they are evaluated as written and the
/// text of the condition is the same.
pub(crate) fn balance(statement: &mut Statement) {
    let flow: ControlFlow<()> = {
        struct Balance;
        impl sqlparser::ast::VisitorMut for Balance {
            type Break = ();
            // Before the children: they are not walked while deep.
            fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
                balance_chain(expr);
                ControlFlow::Continue(())
            }
        }
        sqlparser::ast::VisitMut::visit(statement, &mut Balance)
    };
    debug_assert!(flow.is_continue());
}

/// Reads a statement of `length` bytes that this server did not receive as
/// a query, a schema change from the source, with the stack that takes, and
/// balances it. Nothing is refused: what the source has done has to be
/// followed.
///
/// # Errors
///
/// Whatever `parse` gives.
pub fn read_source_statement<E>(
    length: usize,
    parse: impl FnOnce() -> Result<Vec<Statement>, E>,
) -> Result<Vec<Statement>, E> {
    let mut statements = with_stack_for(length, parse)?;
    statements.iter_mut().for_each(balance);
    Ok(statements)
}

/// What `expr` is, without the parentheses around a chain of `op`: a
/// condition reads the same with them, and a query that groups by one
/// spelling selects by the other.
fn connected<'a>(expr: &'a Expr, op: &BinaryOperator) -> Option<(&'a Expr, &'a Expr)> {
    let mut expr = expr;
    while let Expr::Nested(inner) = expr {
        expr = inner;
    }
    match expr {
        Expr::BinaryOp {
            left,
            op: own,
            right,
        } if own == op => Some((left, right)),
        _ => None,
    }
}

fn balance_chain(expr: &mut Expr) {
    let op = match expr {
        Expr::BinaryOp {
            op: op @ (BinaryOperator::And | BinaryOperator::Or),
            ..
        } => op.clone(),
        _ => return,
    };
    let mut length = 0_usize;
    let mut rest = vec![&*expr];
    while let Some(part) = rest.pop() {
        match connected(part, &op) {
            Some((left, right)) => rest.extend([left, right]),
            None => length += 1,
        }
    }
    if length <= LONG_CHAIN {
        return;
    }
    let mut operands = Vec::with_capacity(length);
    let mut rest = vec![std::mem::replace(expr, Expr::value(Value::Null))];
    while let Some(part) = rest.pop() {
        if connected(&part, &op).is_none() {
            operands.push(part);
            continue;
        }
        let mut part = part;
        while let Expr::Nested(inner) = part {
            part = *inner;
        }
        if let Expr::BinaryOp { left, right, .. } = part {
            rest.extend([*right, *left]);
        }
    }
    if let Some(balanced) = join_all(operands, &|left, right| Expr::BinaryOp {
        left: Box::new(left),
        op: op.clone(),
        right: Box::new(right),
    }) {
        *expr = balanced;
    }
}

/// `parts` joined by an operation that may be grouped at will, in their
/// order: left to right when they are few, and as a balanced tree when they
/// are many, so that the depth does not grow with their number.
pub fn join_all<T>(parts: impl IntoIterator<Item = T>, join: &impl Fn(T, T) -> T) -> Option<T> {
    let mut parts = parts.into_iter().collect::<Vec<_>>();
    if parts.len() <= LONG_CHAIN {
        return parts.into_iter().reduce(join);
    }
    while parts.len() > 1 {
        let mut joined = Vec::with_capacity(parts.len().div_ceil(2));
        let mut rest = parts.into_iter();
        while let Some(left) = rest.next() {
            joined.push(match rest.next() {
                Some(right) => join(left, right),
                None => left,
            });
        }
        parts = joined;
    }
    parts.pop()
}

/// The order of two rows, decided by their first columns that differ: each
/// column of `columns` says whether it decides and whether it is equal, and
/// `last` is what holds where all of them are equal.
///
/// Few columns are each inside the one before. Many are halved: the first
/// half decides, or it is equal and the second half does. That is the same
/// for every value, NULL included, since AND and OR distribute over one
/// another in three-valued logic as well.
pub(crate) fn decided_in_order<T: Clone>(
    mut columns: Vec<(T, T)>,
    last: T,
    and: &impl Fn(T, T) -> T,
    or: &impl Fn(T, T) -> T,
) -> T {
    if columns.len() <= LONG_CHAIN {
        return columns
            .into_iter()
            .rfold(last, |rest, (decides, equal)| or(decides, and(equal, rest)));
    }
    while columns.len() > 1 {
        let mut halved = Vec::with_capacity(columns.len().div_ceil(2));
        let mut rest = columns.into_iter();
        while let Some((decides, equal)) = rest.next() {
            crate::planning::check();
            halved.push(match rest.next() {
                Some((next, next_equal)) => (
                    or(decides, and(equal.clone(), next)),
                    and(equal, next_equal),
                ),
                None => (decides, equal),
            });
        }
        columns = halved;
    }
    match columns.pop() {
        Some((decides, equal)) => or(decides, and(equal, last)),
        None => last,
    }
}

#[cfg(test)]
mod tests {
    use super::{LONG_CHAIN, MAX_TREE_DEPTH, decided_in_order, join_all};
    use crate::parse_statement;
    use sqlparser::ast::{Expr, SetExpr, Statement};

    fn filter(sql: &str) -> Expr {
        let Ok(Statement::Query(query)) = parse_statement(sql) else {
            panic!("no query: {sql}");
        };
        let SetExpr::Select(select) = *query.body else {
            panic!("no select: {sql}");
        };
        select.selection.expect("a condition")
    }

    fn depth(expr: &Expr) -> usize {
        match expr {
            Expr::BinaryOp { left, right, .. } => 1 + depth(left).max(depth(right)),
            _ => 0,
        }
    }

    fn list(count: usize, operator: &str) -> String {
        (0..count)
            .map(|id| format!("a = {id}"))
            .collect::<Vec<_>>()
            .join(operator)
    }

    #[test]
    fn long_chains_are_balanced_and_short_ones_stay_as_written() {
        for operator in [" OR ", " AND "] {
            let short = list(LONG_CHAIN, operator);
            assert_eq!(
                depth(&filter(&format!("SELECT 1 FROM t WHERE {short}"))),
                LONG_CHAIN
            );
            let long = list(1_000, operator);
            let balanced = filter(&format!("SELECT 1 FROM t WHERE {long}"));
            assert_eq!(depth(&balanced), 11);
            // The operands are in their order.
            assert_eq!(balanced.to_string(), long);
        }
        // Inside another operand as well.
        let nested = format!("SELECT 1 FROM t WHERE b = 1 AND ({})", list(1_000, " OR "));
        assert!(filter(&nested).to_string().ends_with("a = 999)"));
    }

    #[test]
    fn parentheses_inside_a_long_chain_make_no_difference() {
        let long = list(100, " OR ");
        let (first, rest) = long.split_once(" OR a = 40").expect("a middle");
        let nested = format!("({first}) OR ((a = 40{rest}))");
        let condition = |text: &str| filter(&format!("SELECT 1 FROM t WHERE {text}"));
        assert_eq!(condition(&nested).to_string(), long);
        assert_eq!(depth(&condition(&nested)), depth(&condition(&long)));
        // Those of another operator stay.
        let mixed = format!("({}) AND b = 1", list(100, " OR "));
        assert_eq!(condition(&mixed).to_string(), mixed);
    }

    #[test]
    fn operators_are_refused_by_depth_and_not_by_number() {
        let refused = |sql: &str| {
            parse_statement(sql).is_err_and(|error| error.to_string().contains("too deeply"))
        };
        let plus = |count: usize| vec!["1"; count].join(" + ");
        assert!(!refused(&format!("SELECT {}", plus(500))));
        assert!(refused(&format!("SELECT {}", plus(MAX_TREE_DEPTH + 2))));
        // Beside each other they are no deeper.
        let items = vec![plus(50); 200].join(", ");
        assert!(!refused(&format!("SELECT {items}")));
        // Whatever the operands are called or hold.
        let half = plus(MAX_TREE_DEPTH * 3 / 4);
        assert!(refused(&format!(
            "SELECT {half} + CASE WHEN 1 THEN 1 END + {half}"
        )));
        assert!(refused(&format!("SELECT (({half})) + {half}")));
        let names = vec!["t.on"; MAX_TREE_DEPTH + 2].join(" + ");
        assert!(refused(&format!("SELECT {names} FROM t")));
    }

    /// Halved or not, the first column that differs decides, and one that is
    /// NULL leaves it open: against the plain definition, over columns that
    /// are less, equal, greater or unknown.
    #[test]
    fn many_columns_decide_as_few_do() {
        let and = |left: Option<bool>, right: Option<bool>| match (left, right) {
            (Some(false), _) | (_, Some(false)) => Some(false),
            (Some(true), Some(true)) => Some(true),
            _ => None,
        };
        let or = |left: Option<bool>, right: Option<bool>| match (left, right) {
            (Some(true), _) | (_, Some(true)) => Some(true),
            (Some(false), Some(false)) => Some(false),
            _ => None,
        };
        let kinds = [
            (Some(false), Some(true)),
            (Some(true), Some(false)),
            (Some(false), Some(false)),
            (None, None),
        ];
        let mut state = 7_u64;
        for round in 0..4_000 {
            let count = LONG_CHAIN - 2 + round % 40;
            let columns = (0..count)
                .map(|_| {
                    state = state
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1);
                    // Mostly equal, so that later columns matter.
                    let drawn = usize::try_from(state >> 58).expect("small");
                    kinds[drawn.saturating_sub(60)]
                })
                .collect::<Vec<_>>();
            for last in [Some(false), Some(true), None] {
                let expected = columns.iter().rfold(last, |rest, (decides, equal)| {
                    or(*decides, and(*equal, rest))
                });
                assert_eq!(
                    decided_in_order(columns.clone(), last, &and, &or),
                    expected,
                    "{columns:?}"
                );
            }
        }
    }

    #[test]
    fn joined_parts_keep_their_order() {
        for count in [0, 1, 2, LONG_CHAIN, LONG_CHAIN + 1, 999] {
            let parts = (0..count).map(|part| part.to_string());
            let joined = join_all(parts.clone(), &|left, right| format!("{left} {right}"));
            assert_eq!(
                joined.unwrap_or_default(),
                parts.collect::<Vec<_>>().join(" ")
            );
        }
    }
}
